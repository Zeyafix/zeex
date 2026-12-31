use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use jni::objects::{JByteArray, JObject};
use jni::sys::{jbyteArray, jint};
use jni::{EnvUnowned, Outcome};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::runtime::{Builder, Runtime};
use zeex_core::{
    ActiveTransferRegistry, CoreCommand, CoreEvent, ImageNavigationDirection, MountedVolumeSpec,
    RotationDirection, SessionId, VolumeCapacity, VolumeId, ZeexError,
};
use zeex_ui::{
    FocusKey, RowFocusPart, TransferProgressView, image_error_message, operation_error_message,
    text_error_message,
};

use crate::phone::{FolderQuery, Phone, internal};

const VERSION: i32 = 4;
const BINARY_FRAME_MAGIC: u8 = 0;
static PROCESS: Mutex<Option<Process>> = Mutex::new(None);
static ACTIVE_TRANSFERS: Mutex<Option<(SessionId, Arc<ActiveTransferRegistry>)>> = Mutex::new(None);

const fn default_thumbnail_size() -> u32 {
    zeex_core::DEFAULT_THUMBNAIL_MAX_DIMENSION
}

const fn default_step_count() -> u32 {
    1
}

enum BridgePayload {
    Json(Value),
    Binary { header: Value, bytes: Vec<u8> },
}

fn error_payload(error: &ZeexError) -> Value {
    match operation_error_message(error)
        .or_else(|| text_error_message(error))
        .or_else(|| image_error_message(error))
    {
        Some(message) => json!({ "error": error, "message": message }),
        None => json!({ "error": error }),
    }
}

fn encode_payload(payload: BridgePayload) -> Option<Vec<u8>> {
    match payload {
        BridgePayload::Json(value) => serde_json::to_vec(&value).ok(),
        BridgePayload::Binary { header, bytes } => {
            let meta = serde_json::to_vec(&header).ok()?;
            let meta_len = u32::try_from(meta.len()).ok()?;
            let mut out = Vec::with_capacity(
                1_usize
                    .saturating_add(4)
                    .saturating_add(meta.len())
                    .saturating_add(bytes.len()),
            );
            out.push(BINARY_FRAME_MAGIC);
            out.extend_from_slice(&meta_len.to_be_bytes());
            out.extend_from_slice(&meta);
            out.extend_from_slice(&bytes);
            Some(out)
        }
    }
}

struct Process {
    phone: Phone,
    runtime: Runtime,
}

impl Drop for Process {
    fn drop(&mut self) {
        self.phone.stop_background_orphan_sweeper();
        self.runtime.block_on(self.phone.disable());
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BridgeVolumeSpec {
    volume_id: String,
    label: String,
    path: PathBuf,
    #[serde(default)]
    is_primary: bool,
    #[serde(default)]
    removable: bool,
    #[serde(default)]
    total_bytes: Option<u64>,
    #[serde(default)]
    free_bytes: Option<u64>,
}

impl BridgeVolumeSpec {
    fn into_mounted(self) -> Result<MountedVolumeSpec, ZeexError> {
        let volume_id = VolumeId::new(self.volume_id)?;
        let capacity = match (self.total_bytes, self.free_bytes) {
            (Some(total), Some(free)) => Some(VolumeCapacity::new(total, free)),
            _ => None,
        };
        Ok(MountedVolumeSpec {
            volume_id,
            label: self.label,
            root_path: self.path,
            is_primary: self.is_primary,
            removable: self.removable,
            capacity,
        })
    }
}

fn parse_bridge_volumes(items: Vec<BridgeVolumeSpec>) -> Result<Vec<MountedVolumeSpec>, ZeexError> {
    items
        .into_iter()
        .map(BridgeVolumeSpec::into_mounted)
        .collect()
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Open {
        state: PathBuf,
        storage: PathBuf,
        #[serde(default, rename = "cacheDir")]
        cache_dir: Option<PathBuf>,
        #[serde(default)]
        volumes: Option<Vec<BridgeVolumeSpec>>,
    },
    TriggerThumbnailOrphanCheck,
    SyncVolumes {
        volumes: Vec<BridgeVolumeSpec>,
    },
    Volumes,
    Close,
    Command {
        command: Box<CoreCommand>,
    },
    Navigate {
        action: zeex_ui::NavigationAction,
        first: u32,
        #[serde(default)]
        top: i32,
    },
    Style,
    EvaluateUpdateRelease {
        #[serde(rename = "currentVersion")]
        current_version: String,
        #[serde(rename = "releaseJson")]
        release_json: String,
        #[serde(default, rename = "allowLocalHttp")]
        allow_local_http: bool,
    },
    VerifyUpdateChecksum {
        #[serde(rename = "sha256Text")]
        sha256_text: String,
        #[serde(rename = "expectedFilename")]
        expected_filename: String,
        #[serde(rename = "actualSha256")]
        actual_sha256: String,
    },
    Trash,
    PersistState,
    LoadUiState,
    SaveUiState {
        state: zeex_ui::WorkspaceUiState,
    },
    OpenText {
        path: String,
    },
    GetText {
        #[serde(rename = "documentId")]
        document_id: String,
    },
    TextWindow {
        path: String,
        #[serde(rename = "offsetBytes")]
        offset_bytes: u64,
        #[serde(default, rename = "maxBytes")]
        max_bytes: Option<u64>,
    },
    SearchText {
        content: String,
        query: String,
        #[serde(default, rename = "caretUtf16")]
        caret_utf16: u32,
        #[serde(default, rename = "windowScoped")]
        window_scoped: bool,
    },
    ImagePreview {
        path: String,
        #[serde(rename = "maxWidth")]
        max_width: u32,
        #[serde(rename = "maxHeight")]
        max_height: u32,
        #[serde(default, rename = "reducedMotion")]
        reduced_motion: bool,
    },
    StepImage {
        path: String,
        direction: ImageNavigationDirection,
        #[serde(default = "default_step_count")]
        steps: u32,
        #[serde(rename = "maxWidth")]
        max_width: u32,
        #[serde(rename = "maxHeight")]
        max_height: u32,
        #[serde(default, rename = "reducedMotion")]
        reduced_motion: bool,
    },
    CancelImagePrefetch,
    RotateImage {
        path: String,
        direction: RotationDirection,
        #[serde(rename = "maxWidth")]
        max_width: u32,
        #[serde(rename = "maxHeight")]
        max_height: u32,
    },
    Folder {
        first: u32,
        visible: u32,
        revision: Option<String>,
        #[serde(default)]
        width: Option<u32>,
        #[serde(default)]
        height: Option<u32>,
        #[serde(default, rename = "fontScalePct")]
        font_scale_pct: Option<u16>,
        #[serde(default, rename = "reducedMotion")]
        reduced_motion: Option<bool>,
        #[serde(default, rename = "forceReload")]
        force_reload: bool,
        #[serde(default, rename = "tzOffsetSecs")]
        tz_offset_secs: i32,
    },
    InspectEntries {
        paths: Vec<String>,
        #[serde(default, rename = "tzOffsetSecs")]
        tz_offset_secs: i32,
    },
    EntryThumbnail {
        path: String,
        #[serde(default = "default_thumbnail_size", rename = "maxSize")]
        max_size: u32,
    },
    Focus {
        #[serde(default)]
        key: Option<FocusKey>,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        part: Option<RowFocusPart>,
    },
    Changed,
    Network {
        key: String,
        ips: Vec<IpAddr>,
        #[serde(default, rename = "deviceName")]
        device_name: Option<String>,
    },
    Disable,
    Status,
    ConfirmQrPairing {
        #[serde(rename = "challengeId")]
        challenge_id: String,
        approve: bool,
    },
    TransferProgress {
        #[serde(default, rename = "transferId")]
        transfer_id: Option<String>,
    },
    CancelTransfer {
        #[serde(default, rename = "transferId")]
        transfer_id: Option<String>,
    },
}

#[derive(Clone, Copy, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum BinaryRequest {
    ScanQrFrame {
        width: usize,
        height: usize,
        #[serde(rename = "rowStride")]
        row_stride: usize,
    },
}

impl Process {
    fn dispatch(slot: &mut Option<Self>, request: Request) -> Result<BridgePayload, ZeexError> {
        match request {
            Request::Open {
                state,
                storage,
                cache_dir,
                volumes,
            } => {
                if slot.is_none() {
                    let runtime = Builder::new_multi_thread()
                        .worker_threads(2)
                        .enable_all()
                        .build()
                        .map_err(|e| internal(&e.to_string()))?;
                    let resolved_cache = cache_dir.unwrap_or_else(|| state.join("row_thumbs"));
                    let mut phone = match volumes {
                        Some(raw) if !raw.is_empty() => Phone::open_volumes_with_cache_dir(
                            &state,
                            resolved_cache,
                            parse_bridge_volumes(raw)?,
                        )?,
                        _ => Phone::open_with_cache_dir(&state, resolved_cache, &storage)?,
                    };
                    phone.start_background_orphan_sweeper(runtime.handle());
                    let session = phone.session.clone();
                    let transfers = phone.server.active_transfers();
                    *slot = Some(Self { phone, runtime });
                    if let Ok(mut guard) = ACTIVE_TRANSFERS.lock() {
                        *guard = Some((session, transfers));
                    }
                }
                Ok(BridgePayload::Json(json!({"version": VERSION})))
            }
            Request::Close => {
                if let Ok(mut guard) = ACTIVE_TRANSFERS.lock() {
                    *guard = None;
                }
                *slot = None;
                Ok(BridgePayload::Json(json!({})))
            }
            Request::Style => Self::dispatch_style(),
            Request::SearchText {
                content,
                query,
                caret_utf16,
                window_scoped,
            } => Ok(Self::dispatch_search_text(
                &content,
                &query,
                caret_utf16,
                window_scoped,
            )),
            Request::EvaluateUpdateRelease {
                current_version,
                release_json,
                allow_local_http,
            } => crate::update_bridge::evaluate_update_release(
                &current_version,
                &release_json,
                allow_local_http,
            )
            .map(BridgePayload::Json),
            Request::VerifyUpdateChecksum {
                sha256_text,
                expected_filename,
                actual_sha256,
            } => crate::update_bridge::verify_update_checksum(
                &sha256_text,
                &expected_filename,
                &actual_sha256,
            )
            .map(BridgePayload::Json),
            operation => {
                let process = slot.as_mut().ok_or_else(|| internal("phone is closed"))?;
                process
                    .runtime
                    .block_on(Self::run(&mut process.phone, operation))
            }
        }
    }

    fn dispatch_style() -> Result<BridgePayload, ZeexError> {
        let mut value =
            serde_json::to_value(&zeex_ui::ROW_STYLE).map_err(|e| internal(&e.to_string()))?;
        if let Some(map) = value.as_object_mut() {
            map.insert("actionIcons".into(), json!(zeex_ui::ACTION_ICONS));
            map.insert(
                "edgeFeedback".into(),
                json!(zeex_ui::IMAGE_EDGE_FEEDBACK_STYLE),
            );
            map.insert("editorSearch".into(), json!(zeex_ui::EDITOR_SEARCH_STYLE));
            map.insert(
                "undoBannerTimeoutMs".into(),
                json!(zeex_ui::UNDO_BANNER_TIMEOUT_MS),
            );
        }
        Ok(BridgePayload::Json(value))
    }

    fn dispatch_search_text(
        content: &str,
        query: &str,
        caret_utf16: u32,
        window_scoped: bool,
    ) -> BridgePayload {
        let found = zeex_core::search_text_case_insensitive(
            content,
            query,
            zeex_core::DEFAULT_MAX_TEXT_SEARCH_MATCHES,
        );
        let active_index = zeex_ui::choose_initial_match_index(&found.matches, caret_utf16);
        let counter_label = zeex_ui::format_match_counter_with_scope(
            query,
            found.matches.len(),
            active_index,
            found.truncated,
            window_scoped,
        );
        let accessible_status = zeex_ui::format_match_accessible_status(
            query,
            found.matches.len(),
            active_index,
            found.truncated,
            window_scoped,
        );
        let no_match = !query.is_empty() && found.matches.is_empty();
        BridgePayload::Json(json!({
            "query": query,
            "matches": found.matches,
            "truncated": found.truncated,
            "activeIndex": active_index,
            "counterLabel": counter_label,
            "accessibleStatus": accessible_status,
            "noMatch": no_match,
        }))
    }

    fn dispatch_binary(
        slot: &mut Option<Self>,
        request: BinaryRequest,
        payload: &[u8],
    ) -> Result<BridgePayload, ZeexError> {
        let process = slot.as_mut().ok_or_else(|| internal("phone is closed"))?;
        match request {
            BinaryRequest::ScanQrFrame {
                width,
                height,
                row_stride,
            } => {
                let value = process.runtime.block_on(
                    process
                        .phone
                        .scan_qr_frame(width, height, row_stride, payload),
                );
                Ok(BridgePayload::Json(value))
            }
        }
    }

    async fn run(phone: &mut Phone, operation: Request) -> Result<BridgePayload, ZeexError> {
        match operation {
            Request::Command { command } => serde_json::to_value(phone.execute(*command).await?)
                .map(BridgePayload::Json)
                .map_err(|e| internal(&e.to_string())),
            Request::Folder {
                first,
                visible,
                revision,
                width,
                height,
                font_scale_pct,
                reduced_motion,
                force_reload,
                tz_offset_secs,
            } => phone
                .folder(FolderQuery {
                    first,
                    visible,
                    revision,
                    width,
                    height,
                    font_scale_pct,
                    reduced_motion,
                    force_reload,
                    tz_offset_secs,
                })
                .await
                .map(BridgePayload::Json),
            Request::InspectEntries {
                paths,
                tz_offset_secs,
            } => phone
                .inspect_entries(paths, tz_offset_secs)
                .await
                .map(BridgePayload::Json),
            Request::EntryThumbnail { path, max_size } => {
                let (header, bytes) = phone.entry_thumbnail(path, max_size).await?;
                Ok(BridgePayload::Binary { header, bytes })
            }
            Request::Focus { key, path, part } => {
                Ok(BridgePayload::Json(phone.focus(key, path.as_deref(), part)))
            }
            Request::Navigate { action, first, top } => phone
                .navigate(action, first, top)
                .await
                .map(BridgePayload::Json),
            Request::SyncVolumes { volumes } => phone
                .sync_volumes(parse_bridge_volumes(volumes)?)
                .await
                .map(BridgePayload::Json),
            Request::Volumes => phone.volumes().await.map(BridgePayload::Json),
            Request::Trash => phone.trash().await.map(BridgePayload::Json),
            Request::PersistState => phone.persist_state().await.map(BridgePayload::Json),
            Request::LoadUiState => phone.load_ui_state().map(BridgePayload::Json),
            Request::SaveUiState { state } => phone.save_ui_state(&state).map(BridgePayload::Json),
            Request::OpenText { path } => phone.open_text(path).await.map(BridgePayload::Json),
            Request::GetText { document_id } => {
                phone.get_text(document_id).await.map(BridgePayload::Json)
            }
            Request::TextWindow {
                path,
                offset_bytes,
                max_bytes,
            } => phone
                .text_window(path, offset_bytes, max_bytes)
                .await
                .map(BridgePayload::Json),
            other => Self::run_media_or_pc(phone, other).await,
        }
    }

    async fn run_media_or_pc(
        phone: &mut Phone,
        operation: Request,
    ) -> Result<BridgePayload, ZeexError> {
        match operation {
            Request::ImagePreview {
                path,
                max_width,
                max_height,
                reduced_motion,
            } => {
                let (header, bytes) = phone
                    .image_preview(path, max_width, max_height, reduced_motion)
                    .await?;
                Ok(BridgePayload::Binary { header, bytes })
            }
            Request::StepImage {
                path,
                direction,
                steps,
                max_width,
                max_height,
                reduced_motion,
            } => {
                let (header, bytes) = phone
                    .step_image(
                        path,
                        direction,
                        steps,
                        max_width,
                        max_height,
                        reduced_motion,
                    )
                    .await?;
                Ok(BridgePayload::Binary { header, bytes })
            }
            Request::CancelImagePrefetch => {
                phone.cancel_image_prefetch();
                Ok(BridgePayload::Json(json!({ "ok": true })))
            }
            Request::RotateImage {
                path,
                direction,
                max_width,
                max_height,
            } => {
                let (header, bytes) = phone
                    .rotate_image(path, direction, max_width, max_height)
                    .await?;
                Ok(BridgePayload::Binary { header, bytes })
            }
            Request::Changed => Ok(BridgePayload::Json(
                json!({"changed": phone.changed().await?}),
            )),
            Request::Network {
                key,
                ips,
                device_name,
            } => {
                phone.network(key, ips, device_name).await?;
                Ok(BridgePayload::Json(phone.status().await))
            }
            Request::Disable => {
                phone.disable().await;
                Ok(BridgePayload::Json(phone.status().await))
            }
            Request::Status => Ok(BridgePayload::Json(phone.status().await)),
            Request::TriggerThumbnailOrphanCheck => {
                phone.trigger_orphan_sweep();
                Ok(BridgePayload::Json(json!({ "ok": true })))
            }
            Request::ConfirmQrPairing {
                challenge_id,
                approve,
            } => phone
                .confirm_qr_pairing(challenge_id, approve)
                .await
                .map(BridgePayload::Json),
            _ => Err(internal("unexpected lifecycle operation")),
        }
    }
}

fn try_dispatch_lock_free(request: &Request) -> Option<Result<BridgePayload, ZeexError>> {
    match request {
        Request::TransferProgress { transfer_id } => {
            Some(dispatch_transfer_progress(transfer_id.as_deref()))
        }
        Request::CancelTransfer { transfer_id } => {
            Some(dispatch_cancel_transfer(transfer_id.as_deref()))
        }
        Request::Command { command } => match command.as_ref() {
            CoreCommand::GetTransferProgress {
                session_id,
                transfer_id,
            } => Some(dispatch_transfer_command_get(
                session_id,
                transfer_id.as_deref(),
            )),
            CoreCommand::CancelTransfer {
                session_id,
                transfer_id,
            } => Some(dispatch_transfer_command_cancel(
                session_id,
                transfer_id.as_deref(),
            )),
            _ => None,
        },
        _ => None,
    }
}

fn current_active_transfers() -> Result<(SessionId, Arc<ActiveTransferRegistry>), ZeexError> {
    let guard = ACTIVE_TRANSFERS
        .lock()
        .map_err(|_| internal("transfer registry lock poisoned"))?;
    guard.clone().ok_or_else(|| internal("phone is closed"))
}

fn dispatch_transfer_progress(transfer_id: Option<&str>) -> Result<BridgePayload, ZeexError> {
    let (session_id, registry) = current_active_transfers()?;
    let (progress, result) = registry.query(&session_id, transfer_id)?;
    let view = progress.as_ref().map(TransferProgressView::from_progress);
    Ok(BridgePayload::Json(json!({
        "progress": view,
        "result": result,
    })))
}

fn dispatch_cancel_transfer(transfer_id: Option<&str>) -> Result<BridgePayload, ZeexError> {
    let (session_id, registry) = current_active_transfers()?;
    let (resolved_id, cancelled) = registry.request_cancel(&session_id, transfer_id)?;
    Ok(BridgePayload::Json(json!({
        "transferId": resolved_id,
        "cancelled": cancelled,
    })))
}

fn dispatch_transfer_command_get(
    session_id: &SessionId,
    transfer_id: Option<&str>,
) -> Result<BridgePayload, ZeexError> {
    let (phone_session, registry) = current_active_transfers()?;
    if *session_id != phone_session {
        return Err(ZeexError::PermissionDenied {
            path: String::from("session"),
        });
    }
    let (progress, result) = registry.query(session_id, transfer_id)?;
    serde_json::to_value(CoreEvent::TransferProgressReported {
        session_id: session_id.clone(),
        progress,
        result: result.map(Box::new),
    })
    .map(BridgePayload::Json)
    .map_err(|e| internal(&e.to_string()))
}

fn dispatch_transfer_command_cancel(
    session_id: &SessionId,
    transfer_id: Option<&str>,
) -> Result<BridgePayload, ZeexError> {
    let (phone_session, registry) = current_active_transfers()?;
    if *session_id != phone_session {
        return Err(ZeexError::PermissionDenied {
            path: String::from("session"),
        });
    }
    let (resolved_id, cancelled) = registry.request_cancel(session_id, transfer_id)?;
    serde_json::to_value(CoreEvent::TransferCancelRequested {
        session_id: session_id.clone(),
        transfer_id: resolved_id,
        cancelled,
    })
    .map(BridgePayload::Json)
    .map_err(|e| internal(&e.to_string()))
}

fn dispatch_payload(version: i32, input: &[u8]) -> Result<BridgePayload, ZeexError> {
    if version != VERSION {
        return Err(internal("incompatible Android binding"));
    }
    if input.first() == Some(&BINARY_FRAME_MAGIC) {
        let len_bytes: [u8; 4] = input
            .get(1..5)
            .ok_or_else(|| internal("truncated binary request header"))?
            .try_into()
            .map_err(|_| internal("invalid binary request header length"))?;
        let meta_len = usize::try_from(u32::from_be_bytes(len_bytes))
            .map_err(|_| internal("binary request header too large"))?;
        let meta_end = 5_usize
            .checked_add(meta_len)
            .ok_or_else(|| internal("binary request header overflow"))?;
        let meta_bytes = input
            .get(5..meta_end)
            .ok_or_else(|| internal("truncated binary request metadata"))?;
        let payload = input
            .get(meta_end..)
            .ok_or_else(|| internal("missing binary request payload"))?;
        let request: BinaryRequest =
            serde_json::from_slice(meta_bytes).map_err(|e| internal(&e.to_string()))?;
        let mut slot = PROCESS
            .lock()
            .map_err(|_| internal("phone lock poisoned"))?;
        return Process::dispatch_binary(&mut slot, request, payload);
    }
    let request: Request = serde_json::from_slice(input).map_err(|e| internal(&e.to_string()))?;
    if let Some(result) = try_dispatch_lock_free(&request) {
        return result;
    }
    let mut slot = PROCESS
        .lock()
        .map_err(|_| internal("phone lock poisoned"))?;
    Process::dispatch(&mut slot, request)
}

#[cfg(test)]
fn dispatch(version: i32, input: &[u8]) -> Result<Value, ZeexError> {
    match dispatch_payload(version, input)? {
        BridgePayload::Json(value) => Ok(value),
        BridgePayload::Binary { .. } => Err(internal("unexpected binary payload")),
    }
}

#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_zeex_app_NativeBridge_exchange__I_3B<'local>(
    mut env: EnvUnowned<'local>,
    _object: JObject<'local>,
    version: jint,
    bytes: JByteArray<'local>,
) -> jbyteArray {
    let outcome = env
        .with_env(|env| -> jni::errors::Result<jbyteArray> {
            crate::jni_video::register_from_env(env);
            let input = env.convert_byte_array(&bytes)?;
            let payload = dispatch_payload(version, &input)
                .unwrap_or_else(|error| BridgePayload::Json(error_payload(&error)));
            let Some(output) = encode_payload(payload) else {
                return Ok(std::ptr::null_mut());
            };
            Ok(env.byte_array_from_slice(&output)?.into_raw())
        })
        .into_outcome();
    match outcome {
        Outcome::Ok(raw) => raw,
        Outcome::Err(_) | Outcome::Panic(_) => std::ptr::null_mut(),
    }
}

#[cfg(test)]
#[path = "bridge_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod transfer_tests;
