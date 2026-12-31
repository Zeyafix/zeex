use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use zeex_core::{
    ClientKind, ConflictActualState, CoreCommand, CoreEvent, CoreRuntime, MAX_DIRECTORY_ROWS,
    MountedVolumeSpec, OpenedTextDocument, PcAccessTransportSettings, SessionId, SessionSnapshot,
    TransportSecurityMode, VolumeId, ZeexError,
};
use zeex_server::auth::{AuthError, PairingChallengeStatus, QrPairingPayload};
use zeex_server::server::{
    DiscoveryConfig, PcAccessCoordinator, PcAccessServer, server_error_to_zeex_error,
};
use zeex_server::transport::NetworkIdentity;
use zeex_ui::{
    AcceptOutcome, DEFAULT_FONT_SCALE_PCT, FocusKey, FolderToolbar, LayoutConfig, PendingRequest,
    RecoveryAction, RowFocusPart, StorageVolumeView, TextEditorMetaView, TrashEntryView,
    VirtualFolder, WorkspaceUiState, entry_name, file_viewer_kind, format_byte_size,
    get_text_document_command, inspect_entries_command, is_audio_file_name,
    is_inspectable_image_name, is_video_file_name, load_entry_thumbnail_command, open_text_command,
    read_text_window_command, rename_selection_range, stable_node_id, virtual_node_id,
};

use crate::phone_media::ImagePrefetchController;
use crate::qr_decode::{GrayscaleFrame, decode_grayscale};

pub(crate) struct FolderQuery {
    pub(crate) first: u32,
    pub(crate) visible: u32,
    pub(crate) revision: Option<String>,
    pub(crate) width: Option<u32>,
    pub(crate) height: Option<u32>,
    pub(crate) font_scale_pct: Option<u16>,
    pub(crate) reduced_motion: Option<bool>,
    pub(crate) force_reload: bool,
    pub(crate) tz_offset_secs: i32,
}

impl FolderQuery {
    #[cfg(test)]
    pub(crate) fn simple(first: u32, visible: u32) -> Self {
        Self {
            first,
            visible,
            revision: None,
            width: None,
            height: None,
            font_scale_pct: None,
            reduced_motion: None,
            force_reload: false,
            tz_offset_secs: 0,
        }
    }
}

pub(crate) struct Phone {
    pub(crate) server: PcAccessServer,
    pub(crate) session: SessionId,
    state_dir: PathBuf,
    network: Option<NetworkIdentity>,
    folder: VirtualFolder,
    pending_qr: Option<QrPairingPayload>,
    pub(crate) image_prefetch: ImagePrefetchController,
    pub(crate) orphan_sweep_notify: Arc<Notify>,
    pub(crate) orphan_sweep_task: Option<AbortHandle>,
}

pub(crate) fn internal(error: &str) -> ZeexError {
    ZeexError::Internal {
        detail: error.to_owned(),
    }
}

#[derive(Clone, Copy)]
struct FolderResponseMeta {
    metrics: zeex_ui::RowMetrics,
    geometry: zeex_ui::RowGeometry,
    scroll_to: Option<u32>,
    rename_selection: Option<(usize, usize)>,
}

fn serialize_toolbar_with_rename(
    toolbar: &FolderToolbar,
    rename_selection: Option<(usize, usize)>,
) -> Result<Value, ZeexError> {
    let mut value = serde_json::to_value(toolbar).map_err(|e| internal(&e.to_string()))?;
    if let (Some((start, end)), Some(map)) = (rename_selection, value.as_object_mut()) {
        map.insert(
            "renameSelection".into(),
            json!({ "start": start, "end": end }),
        );
    }
    Ok(value)
}

impl Phone {
    #[cfg(test)]
    pub(crate) fn open(state: &Path, storage: &Path) -> Result<Self, ZeexError> {
        Self::open_with_cache_dir(state, state.join("row_thumbs"), storage)
    }

    pub(crate) fn open_with_cache_dir(
        state: &Path,
        cache_dir: PathBuf,
        storage: &Path,
    ) -> Result<Self, ZeexError> {
        Self::open_volumes_with_cache_dir(
            state,
            cache_dir,
            vec![MountedVolumeSpec::primary(storage)],
        )
    }

    #[cfg(test)]
    pub(crate) fn open_volumes(
        state: &Path,
        specs: Vec<MountedVolumeSpec>,
    ) -> Result<Self, ZeexError> {
        Self::open_volumes_with_cache_dir(state, state.join("row_thumbs"), specs)
    }

    pub(crate) fn open_volumes_with_cache_dir(
        state: &Path,
        cache_dir: PathBuf,
        specs: Vec<MountedVolumeSpec>,
    ) -> Result<Self, ZeexError> {
        let mut runtime = CoreRuntime::open_volumes_with_state_dir(specs, state)?;
        let _ = runtime.set_video_thumbnail_provider(crate::jni_video::current_provider());
        let _ =
            runtime.set_thumbnail_encoder_provider(crate::jni_video::current_thumbnail_encoder());
        let _ = runtime.load_persisted_state_or_recover()?;
        let _ = runtime.configure_thumbnail_disk_cache(cache_dir);
        let session = SessionId::new("android-main")?;
        if runtime.sessions().session_snapshot(&session).is_err() {
            runtime
                .sessions_mut()
                .create_session(session.clone(), ClientKind::Android)?;
        }
        let _ = runtime.persist_if_configured();
        let coordinator = PcAccessCoordinator::with_state_dir(state)
            .map_err(|e| server_error_to_zeex_error(e.into()))?;
        Ok(Self {
            server: PcAccessServer::new(coordinator, runtime),
            session,
            state_dir: state.to_path_buf(),
            network: None,
            folder: VirtualFolder::new(),
            pending_qr: None,
            image_prefetch: ImagePrefetchController::new(),
            orphan_sweep_notify: Arc::new(Notify::new()),
            orphan_sweep_task: None,
        })
    }

    pub(crate) async fn persist_state(&self) -> Result<Value, ZeexError> {
        self.server.persist_runtime_state().await?;
        Ok(json!({ "ok": true }))
    }

    pub(crate) fn load_ui_state(&self) -> Result<Value, ZeexError> {
        let path = self.state_dir.join("workspace-ui-state.txt");
        let state = std::fs::read(&path).map_or_else(
            |_| WorkspaceUiState::default(),
            |bytes| WorkspaceUiState::decode(&bytes),
        );
        serde_json::to_value(state).map_err(|e| internal(&e.to_string()))
    }

    pub(crate) fn save_ui_state(&self, state: &WorkspaceUiState) -> Result<Value, ZeexError> {
        let encoded = state.encode().map_err(|e| internal(&e))?;
        let _ = std::fs::create_dir_all(&self.state_dir);
        let final_path = self.state_dir.join("workspace-ui-state.txt");
        let tmp_path = self.state_dir.join("workspace-ui-state.tmp");
        std::fs::write(&tmp_path, encoded).map_err(|e| internal(&e.to_string()))?;
        if let Err(err) = std::fs::rename(&tmp_path, &final_path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(internal(&err.to_string()));
        }
        Ok(json!({ "ok": true }))
    }

    pub(crate) async fn sync_volumes(
        &self,
        specs: Vec<MountedVolumeSpec>,
    ) -> Result<Value, ZeexError> {
        self.image_prefetch.cancel();
        let diff = self.server.sync_volumes(specs).await?;
        if diff.changed {
            self.trigger_orphan_sweep();
        }
        let (volumes, active_volume_id) = self.volume_views().await?;
        Ok(json!({
            "volumes": volumes,
            "activeVolumeId": active_volume_id,
            "removedIds": diff.removed_ids,
            "changed": diff.changed,
        }))
    }

    pub(crate) async fn volumes(&self) -> Result<Value, ZeexError> {
        let (volumes, active_volume_id) = self.volume_views().await?;
        Ok(json!({
            "volumes": volumes,
            "activeVolumeId": active_volume_id,
        }))
    }

    async fn volume_views(&self) -> Result<(Vec<StorageVolumeView>, VolumeId), ZeexError> {
        let event = self
            .execute(CoreCommand::ListVolumes {
                session_id: self.session.clone(),
            })
            .await?;
        let CoreEvent::VolumesListed {
            volumes,
            active_volume_id,
            ..
        } = event
        else {
            return Err(internal("unexpected volumes listing response"));
        };
        Ok((
            StorageVolumeView::from_list(&volumes, &active_volume_id),
            active_volume_id,
        ))
    }

    pub(crate) async fn execute(&self, command: CoreCommand) -> Result<CoreEvent, ZeexError> {
        if command.is_state_mutating() {
            self.image_prefetch.cancel();
        }
        if command.session_id().is_some_and(|id| id != &self.session) {
            return Err(ZeexError::PermissionDenied {
                path: "session".into(),
            });
        }
        if matches!(command, CoreCommand::ApprovePcPairing { .. })
            && !self.server.is_enabled().await
        {
            return Err(ZeexError::PermissionDenied {
                path: "pc_access".into(),
            });
        }
        if let CoreCommand::ResetPcAccessTransport { session_id } = command {
            if self.network.is_some() {
                let current = self.server.settings().await;
                let mut restored = PcAccessTransportSettings::secure_default();
                restored.bind_host = current.bind_host;
                restored.port = current.port;
                return self
                    .server
                    .execute_phone_command(CoreCommand::UpdatePcAccessTransport {
                        session_id,
                        settings: restored,
                    })
                    .await;
            }
            return self
                .server
                .execute_phone_command(CoreCommand::ResetPcAccessTransport { session_id })
                .await;
        }
        self.server.execute_phone_command(command).await
    }

    async fn drive_folder(
        &mut self,
        snapshot: &SessionSnapshot,
        initial: PendingRequest,
    ) -> Result<Option<u32>, ZeexError> {
        let mut pending = Some(initial);
        let mut final_scroll = None;
        while let Some(request) = pending.take() {
            match self.execute(request.command.clone()).await {
                Ok(response) => match self.folder.accept_page(
                    request.generation,
                    &request.command,
                    snapshot,
                    &response,
                ) {
                    AcceptOutcome::Accepted {
                        scroll_to,
                        follow_up,
                        ..
                    } => {
                        if scroll_to.is_some() {
                            final_scroll = scroll_to;
                        }
                        pending = follow_up;
                    }
                    AcceptOutcome::IgnoredStale => {
                        return Err(internal("ignored stale folder page"));
                    }
                },
                Err(error) => match self
                    .folder
                    .handle_error(request.generation, snapshot, &error)
                {
                    Some(RecoveryAction::Retry(next)) => pending = Some(next),
                    Some(RecoveryAction::Failed) | None => return Err(error),
                },
            }
        }
        Ok(final_scroll)
    }

    pub(crate) async fn navigate(
        &mut self,
        action: zeex_ui::NavigationAction,
        first: u32,
        top_px: i32,
    ) -> Result<Value, ZeexError> {
        self.image_prefetch.cancel();
        self.folder.remember_scroll(first, top_px);
        let event = self.execute(action.command(&self.session)).await?;
        let navigation = self.navigation_snapshot().await?;
        let mut payload = json!({ "navigation": navigation });
        if let CoreEvent::BackHandled { outcome, .. } = event
            && let Some(map) = payload.as_object_mut()
        {
            map.insert("outcome".into(), json!(outcome));
        }
        Ok(payload)
    }

    pub(crate) async fn navigation_snapshot(&self) -> Result<zeex_ui::Navigation, ZeexError> {
        let snapshot = self
            .server
            .with_runtime(|core| core.sessions().session_snapshot(&self.session))
            .await?;
        zeex_ui::Navigation::from_session(&snapshot).ok_or_else(|| internal("missing active tab"))
    }

    fn serialize_folder_response(
        &self,
        snapshot: &SessionSnapshot,
        navigation: &zeex_ui::Navigation,
        volumes: &[StorageVolumeView],
        meta: FolderResponseMeta,
    ) -> Result<Value, ZeexError> {
        let window = self
            .folder
            .window()
            .ok_or_else(|| internal("missing folder window"))?;
        let toolbar = FolderToolbar::from_session(snapshot, window.total)
            .ok_or_else(|| internal("missing active tab"))?;
        let toolbar_json = serialize_toolbar_with_rename(&toolbar, meta.rename_selection)?;
        let focus = self.folder.focus();
        let rows = window
            .rows
            .iter()
            .enumerate()
            .map(|(idx, row)| {
                let row_index = window
                    .offset
                    .saturating_add(u32::try_from(idx).unwrap_or(0));
                let row_order = row_index.saturating_mul(2);
                json!({
                    "entry": row,
                    "viewer": (!row.folder).then(|| file_viewer_kind(&row.name)).flatten(),
                    "inspectableImage": !row.folder && is_inspectable_image_name(&row.name),
                    "inspectableVideo": !row.folder && is_video_file_name(&row.name),
                    "inspectableAudio": !row.folder && is_audio_file_name(&row.name),
                    "actions": row.semantics(),
                    "rowId": {
                        "stableId": stable_node_id(&row.path, RowFocusPart::Row),
                        "virtualId": virtual_node_id(&row.path, RowFocusPart::Row),
                        "focusOrder": row_order,
                    },
                    "toggleId": {
                        "stableId": stable_node_id(&row.path, RowFocusPart::Toggle),
                        "virtualId": virtual_node_id(&row.path, RowFocusPart::Toggle),
                        "focusOrder": row_order.saturating_add(1),
                    },
                })
            })
            .collect::<Vec<_>>();
        Ok(json!({
            "navigation": navigation,
            "volumes": volumes,
            "activeVolumeId": navigation.volume_id,
            "toolbar": toolbar_json,
            "first": self.folder.first_visible(),
            "topPx": self.folder.top_px(),
            "restoredScroll": self.folder.restored_scroll(),
            "path": window.path,
            "readonly": window.readonly,
            "revision": window.revision,
            "total": window.total,
            "offset": window.offset,
            "selected": window.selected,
            "actions": window.actions,
            "metrics": meta.metrics,
            "geometry": meta.geometry,
            "focus": focus,
            "scrollTo": meta.scroll_to,
            "rows": rows,
        }))
    }

    pub(crate) async fn trash(&self) -> Result<Value, ZeexError> {
        let event = self
            .execute(CoreCommand::ListTrash {
                session_id: self.session.clone(),
            })
            .await?;
        let CoreEvent::TrashListed { items, .. } = event else {
            return Err(internal("unexpected trash listing response"));
        };
        let views: Vec<TrashEntryView> = self
            .server
            .with_runtime(|core| {
                items
                    .iter()
                    .map(|item| {
                        let label = core.volumes().label_for(&item.volume_id);
                        TrashEntryView::from_metadata_with_volume_label(item, Some(&label))
                    })
                    .collect()
            })
            .await;
        Ok(json!({ "items": views }))
    }

    pub(crate) async fn open_text(&self, path: String) -> Result<Value, ZeexError> {
        let event = self
            .execute(open_text_command(&self.session, &path, None, None))
            .await?;
        let CoreEvent::TextDocumentOpened { outcome, .. } = event else {
            return Err(internal("unexpected open text response"));
        };
        let navigation = self.navigation_snapshot().await?;
        match outcome {
            OpenedTextDocument::Editable {
                document_id,
                snapshot,
            } => {
                let meta = TextEditorMetaView::from_editable(&snapshot);
                Ok(json!({
                    "mode": "editable",
                    "documentId": document_id,
                    "snapshot": snapshot,
                    "meta": meta,
                    "navigation": navigation,
                }))
            }
            OpenedTextDocument::ReadOnlyTooLarge {
                document,
                initial_window,
            } => {
                let meta = TextEditorMetaView::from_read_only(&document, &initial_window);
                Ok(json!({
                    "mode": "read_only_too_large",
                    "document": document,
                    "window": initial_window,
                    "meta": meta,
                    "navigation": navigation,
                }))
            }
            OpenedTextDocument::ReadOnlyProtected {
                document,
                initial_window,
            } => {
                let meta = TextEditorMetaView::from_read_only_protected(&document, &initial_window);
                Ok(json!({
                    "mode": "read_only_protected",
                    "document": document,
                    "window": initial_window,
                    "meta": meta,
                    "navigation": navigation,
                }))
            }
        }
    }

    pub(crate) async fn get_text(&self, document_id: String) -> Result<Value, ZeexError> {
        let event = self
            .execute(get_text_document_command(&self.session, &document_id))
            .await?;
        let CoreEvent::TextDocumentUpdated {
            document_id,
            snapshot,
            external_conflict,
            ..
        } = event
        else {
            return Err(internal("unexpected get text response"));
        };
        let meta = TextEditorMetaView::from_editable(&snapshot);
        let navigation = self.navigation_snapshot().await?;
        let conflict_json = external_conflict.map(|actual| {
            json!({
                "deleted": matches!(actual, ConflictActualState::Deleted),
            })
        });
        Ok(json!({
            "mode": "editable",
            "documentId": document_id,
            "snapshot": snapshot,
            "meta": meta,
            "navigation": navigation,
            "externalConflict": conflict_json,
        }))
    }

    pub(crate) async fn text_window(
        &self,
        path: String,
        offset_bytes: u64,
        max_bytes: Option<u64>,
    ) -> Result<Value, ZeexError> {
        let event = self
            .execute(read_text_window_command(
                &self.session,
                &path,
                offset_bytes,
                max_bytes,
            ))
            .await?;
        let CoreEvent::TextWindowRead { window, .. } = event else {
            return Err(internal("unexpected text window response"));
        };
        let window_label = format!(
            "Showing {}–{} of {}",
            format_byte_size(window.byte_offset),
            format_byte_size(window.next_byte_offset),
            format_byte_size(window.total_bytes),
        );
        Ok(json!({
            "window": window,
            "windowLabel": window_label,
        }))
    }

    pub(crate) async fn inspect_entries(
        &mut self,
        paths: Vec<String>,
        tz_offset_secs: i32,
    ) -> Result<Value, ZeexError> {
        self.folder.set_tz_offset_secs(tz_offset_secs);
        let tab_id = if let Some(tab) = self.folder.active_tab().cloned() {
            tab
        } else {
            self.server
                .with_runtime(|core| {
                    core.sessions()
                        .session_snapshot(&self.session)
                        .map(|snap| snap.active_tab_id)
                })
                .await?
        };
        if paths.is_empty() {
            let revision = self
                .folder
                .window()
                .map(|window| window.revision.clone())
                .unwrap_or_default();
            return Ok(json!({ "revision": revision, "entries": [] }));
        }
        let event = self
            .execute(inspect_entries_command(&self.session, &tab_id, paths))
            .await?;
        let CoreEvent::DirectoryEntriesInspected { entries, .. } = event else {
            return Err(internal("unexpected entry inspection response"));
        };
        let _ = self.folder.apply_entry_details(&entries);
        let revision = self
            .folder
            .window()
            .map(|window| window.revision.clone())
            .unwrap_or_default();
        let rows: Vec<Value> = entries
            .into_iter()
            .map(|detail| {
                let row = self
                    .folder
                    .window()
                    .and_then(|window| window.rows.iter().find(|r| r.path == detail.relative_path));
                json!({
                    "path": detail.relative_path,
                    "imageWidth": detail.image_dimensions.map(|d| d.width),
                    "imageHeight": detail.image_dimensions.map(|d| d.height),
                    "videoWidth": detail.video_details.and_then(|v| v.dimensions).map(|d| d.width),
                    "videoHeight": detail.video_details.and_then(|v| v.dimensions).map(|d| d.height),
                    "videoDurationMs": detail.video_details.and_then(|v| v.duration_ms),
                    "audioBitrateKbps": detail.audio_details.and_then(|a| a.bitrate_kbps),
                    "sizeMeta": row.and_then(|r| r.size_meta.clone()),
                    "modifiedMeta": row.and_then(|r| r.modified_meta.clone()),
                    "trailingTopMeta": row.and_then(|r| r.trailing_top_meta.clone()),
                    "trailingBottomMeta": row.and_then(|r| r.trailing_bottom_meta.clone()),
                    "folderCount": detail.folder_counts.map(|c| c.folder_count),
                    "fileCount": detail.folder_counts.map(|c| c.file_count),
                    "subtitle": row.and_then(|r| r.subtitle.clone()),
                    "label": row.map(zeex_ui::Row::label),
                })
            })
            .collect();
        Ok(json!({ "revision": revision, "entries": rows }))
    }

    pub(crate) async fn entry_thumbnail(
        &self,
        path: String,
        max_size: u32,
    ) -> Result<(Value, Vec<u8>), ZeexError> {
        let tab_id = if let Some(tab) = self.folder.active_tab().cloned() {
            tab
        } else {
            self.server
                .with_runtime(|core| {
                    core.sessions()
                        .session_snapshot(&self.session)
                        .map(|snap| snap.active_tab_id)
                })
                .await?
        };
        let event = self
            .execute(load_entry_thumbnail_command(
                &self.session,
                &tab_id,
                path,
                max_size,
            ))
            .await?;
        let CoreEvent::EntryThumbnailLoaded {
            thumbnail,
            cache_hit,
            ..
        } = event
        else {
            return Err(internal("unexpected entry thumbnail response"));
        };
        let header = json!({
            "path": thumbnail.relative_path,
            "mediaKind": thumbnail.media_kind,
            "width": thumbnail.width,
            "height": thumbnail.height,
            "revision": thumbnail.revision,
            "cacheHit": cache_hit,
        });
        Ok((header, thumbnail.rgba_bytes))
    }

    pub(crate) async fn folder(&mut self, query: FolderQuery) -> Result<Value, ZeexError> {
        self.image_prefetch.cancel();
        self.folder.set_tz_offset_secs(query.tz_offset_secs);
        let (snapshot, volumes, active_volume_id, rename_selection) = self
            .server
            .with_runtime(|core| {
                let snap = core.sessions().session_snapshot(&self.session)?;
                let active_vol = core.sessions().active_volume_id(&self.session)?;
                let vols = StorageVolumeView::from_list(&core.volumes().list_infos(), &active_vol);
                let rename_sel = snap
                    .active_tab()
                    .filter(|tab| tab.selection.len() == 1)
                    .and_then(|tab| tab.selection.selected_paths.first())
                    .and_then(|path| {
                        let root = core.volumes().require_root(&active_vol).ok()?;
                        let entry = root.entry_metadata(path).ok()?;
                        Some(rename_selection_range(entry_name(path), entry.kind))
                    });
                Ok::<_, ZeexError>((snap, vols, active_vol, rename_sel))
            })
            .await?;
        let navigation = zeex_ui::Navigation::from_session(&snapshot)
            .ok_or_else(|| internal("missing active tab"))?;
        let config = LayoutConfig::new(
            query.width.unwrap_or(360),
            query.height.unwrap_or(640),
            query.font_scale_pct.unwrap_or(DEFAULT_FONT_SCALE_PCT),
            query.reduced_motion.unwrap_or(false),
        );
        let metrics = config.metrics();
        let geometry = config.row_geometry(0);
        let effective_visible = if query.height.is_some() {
            metrics.visible_rows
        } else {
            query.visible.clamp(1, MAX_DIRECTORY_ROWS)
        };
        let pending = self.plan_folder_request(&snapshot, &query, effective_visible);
        let scroll_to = if let Some(request) = pending {
            match self.drive_folder(&snapshot, request).await {
                Ok(scroll_to) => scroll_to,
                Err(error) => {
                    let Some(tab) = snapshot.active_tab() else {
                        return Err(error);
                    };
                    return Ok(json!({
                        "error": error,
                        "navigation": navigation,
                        "volumes": volumes,
                        "activeVolumeId": active_volume_id,
                        "toolbar": FolderToolbar::from_session(&snapshot, 0),
                        "path": tab.current_path,
                        "selected": tab.selection.len(),
                    }));
                }
            }
        } else {
            None
        };
        self.serialize_folder_response(
            &snapshot,
            &navigation,
            &volumes,
            FolderResponseMeta {
                metrics,
                geometry,
                scroll_to,
                rename_selection,
            },
        )
    }

    fn plan_folder_request(
        &mut self,
        snapshot: &SessionSnapshot,
        query: &FolderQuery,
        effective_visible: u32,
    ) -> Option<PendingRequest> {
        let same_location = self.folder.active_tab() == Some(&snapshot.active_tab_id)
            && self.folder.window().is_some_and(|window| {
                snapshot.active_tab().is_some_and(|tab| {
                    tab.current_path == window.path
                        && self.folder.active_volume() == Some(&tab.volume_id)
                })
            });
        let revision_matches = query
            .revision
            .as_deref()
            .zip(self.folder.window())
            .is_some_and(|(rev, window)| rev == window.revision);

        if !same_location || query.force_reload {
            if same_location {
                let _ = self
                    .folder
                    .scroll_to(snapshot, query.first, effective_visible);
            }
            self.folder
                .sync_session(snapshot, effective_visible, query.force_reload)
        } else if revision_matches {
            if self.folder.window().is_some_and(|window| {
                query.first != self.folder.first_visible()
                    && !window.covers(query.first, effective_visible)
            }) {
                self.folder
                    .scroll_to(snapshot, query.first, effective_visible)
            } else {
                let _ = self
                    .folder
                    .scroll_to(snapshot, query.first, effective_visible);
                self.folder.sync_session(snapshot, effective_visible, false)
            }
        } else if query.revision.is_some() {
            self.folder
                .scroll_to(snapshot, query.first, effective_visible)
                .or_else(|| self.folder.sync_session(snapshot, effective_visible, true))
        } else {
            let _ = self
                .folder
                .scroll_to(snapshot, query.first, effective_visible);
            self.folder.sync_session(snapshot, effective_visible, true)
        }
    }

    pub(crate) fn focus(
        &mut self,
        key: Option<FocusKey>,
        path: Option<&str>,
        part: Option<RowFocusPart>,
    ) -> Value {
        let scroll_to = if let Some(direction) = key {
            self.folder.move_focus(direction)
        } else if let Some(target_path) = path {
            let _ = self
                .folder
                .set_focus_by_path(target_path, part.unwrap_or(RowFocusPart::Row));
            None
        } else {
            None
        };
        let focus = self.folder.focus();
        let focused_viewer = focus
            .as_ref()
            .filter(|target| target.part == RowFocusPart::Row)
            .and_then(|target| {
                let window = self.folder.window()?;
                let index = window.index_of_path(&target.path)?;
                let row = window.row_at(index)?;
                (!row.folder).then(|| file_viewer_kind(&row.name)).flatten()
            });
        json!({
            "focus": focus,
            "scrollTo": scroll_to,
            "focusedViewer": focused_viewer,
            "activateAction": self.folder.focused_activate_action(),
            "toggleAction": self.folder.focused_toggle_action(),
        })
    }

    pub(crate) async fn changed(&self) -> Result<bool, ZeexError> {
        self.server
            .with_runtime_mut(|core| {
                Ok(!core.sessions_mut().drain_events(&self.session)?.is_empty())
            })
            .await
    }

    pub(crate) async fn status(&self) -> Value {
        let settings = self.server.settings().await;
        let tls = settings.security_mode == TransportSecurityMode::Tls;
        let scheme = if tls { "https" } else { "http" };
        let url = self
            .server
            .local_addr()
            .await
            .map(|addr| format!("{scheme}://{addr}"));
        let (count, pending_pairings) = self
            .server
            .with_auth(|auth| {
                let now = PcAccessServer::now_unix_secs();
                (
                    auth.list_active_sessions(now).len(),
                    auth.list_pending_manual_pairings(now),
                )
            })
            .await;
        json!({
            "enabled": self.server.is_enabled().await,
            "url": url,
            "sessions": count,
            "pendingPairings": pending_pairings,
            "discoveryInstanceId": self.server.discovery_instance_id(),
            "settings": settings,
            "fingerprint": if tls { self.server.leaf_sha256_fingerprint().await } else { None },
        })
    }

    pub(crate) async fn scan_qr_frame(
        &mut self,
        width: usize,
        height: usize,
        row_stride: usize,
        pixels: &[u8],
    ) -> Value {
        if !self.server.is_enabled().await {
            self.pending_qr = None;
            return json!({ "status": "pc_access_disabled" });
        }
        let Some(raw) = decode_grayscale(GrayscaleFrame {
            width,
            height,
            row_stride,
            pixels,
        }) else {
            return json!({ "status": "no_qr" });
        };
        let Ok(payload) = QrPairingPayload::parse(&raw) else {
            return json!({ "status": "invalid_qr" });
        };
        let now = PcAccessServer::now_unix_secs();
        let active_leaf = self.server.leaf_sha256_bytes().await;
        let inspected = self
            .server
            .with_auth(|auth| {
                auth.inspect_qr_challenge(
                    &payload.challenge_id,
                    &payload.verification_nonce,
                    payload.cert_sha256.as_deref(),
                    active_leaf,
                    now,
                )
            })
            .await;
        match inspected {
            Ok(details) => {
                if details.status != PairingChallengeStatus::PendingApproval {
                    return json!({ "status": "challenge_already_finalized" });
                }
                self.pending_qr = Some(payload);
                json!({
                    "status": "pending_challenge",
                    "challengeId": details.challenge_id,
                    "clientLabel": details.client_label,
                    "transportMode": details.transport_mode,
                    "expiresAtUnixSecs": details.expires_at_unix_secs,
                })
            }
            Err(AuthError::CertificateMismatch) => {
                self.pending_qr = None;
                json!({ "status": "certificate_mismatch" })
            }
            Err(AuthError::ChallengeExpired) => json!({ "status": "challenge_expired" }),
            Err(AuthError::ChallengeNotFound) => json!({ "status": "challenge_not_found" }),
            Err(AuthError::ChallengeAlreadyFinalized) => {
                json!({ "status": "challenge_already_finalized" })
            }
            Err(_) => json!({ "status": "challenge_invalid" }),
        }
    }

    pub(crate) async fn confirm_qr_pairing(
        &mut self,
        challenge_id: String,
        approve: bool,
    ) -> Result<Value, ZeexError> {
        let pending = self.pending_qr.take();
        let command = if approve {
            let Some(payload) = pending.filter(|item| item.challenge_id == challenge_id) else {
                return Err(ZeexError::NotFound { path: challenge_id });
            };
            CoreCommand::ApprovePcPairing {
                session_id: self.session.clone(),
                challenge_id: payload.challenge_id,
                verification_nonce: Some(payload.verification_nonce),
                observed_cert_sha256: payload.cert_sha256,
                client_label: None,
            }
        } else {
            CoreCommand::RejectPcPairing {
                session_id: self.session.clone(),
                challenge_id,
            }
        };
        let event = self.execute(command).await?;
        serde_json::to_value(event).map_err(|e| internal(&e.to_string()))
    }

    pub(crate) async fn disable(&mut self) {
        self.image_prefetch.cancel();
        self.pending_qr = None;
        self.network = None;
        self.server.disable().await;
    }

    pub(crate) async fn network(
        &mut self,
        key: String,
        mut ips: Vec<IpAddr>,
        device_name: Option<String>,
    ) -> Result<(), ZeexError> {
        if let Some(name) = device_name {
            self.server.set_device_name(name).await;
        }
        ips.sort_unstable();
        ips.dedup();
        let result = self.apply_network(key, ips).await;
        if result.is_err() {
            self.disable().await;
        }
        result
    }

    async fn apply_network(&mut self, key: String, ips: Vec<IpAddr>) -> Result<(), ZeexError> {
        let network =
            NetworkIdentity::new(key, ips).map_err(|e| server_error_to_zeex_error(e.into()))?;
        if self.network.as_ref() == Some(&network) {
            return Ok(());
        }
        let ip = network
            .local_ips
            .first()
            .ok_or_else(|| internal("missing LAN address"))?;
        let bind_host = ip.to_string();
        if self.network.is_some() {
            self.server
                .on_network_changed(network.clone())
                .await
                .map_err(server_error_to_zeex_error)?;
        }
        let mut settings = self.server.settings().await;
        if settings.bind_host != bind_host {
            settings.bind_host = bind_host;
            self.server
                .update_settings(settings)
                .await
                .map_err(server_error_to_zeex_error)?;
        }
        if self.network.is_none() {
            if cfg!(target_os = "android") {
                self.server
                    .set_discovery_config(DiscoveryConfig::LanDefault)
                    .await;
            }
            self.server
                .enable(network.clone())
                .await
                .map_err(server_error_to_zeex_error)?;
        }
        self.network = Some(network);
        Ok(())
    }
}
