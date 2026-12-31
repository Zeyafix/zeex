use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Extension, State};
use axum::response::Response;
use axum::routing::{get, post};
use http::header::RETRY_AFTER;
use http::{HeaderMap, HeaderValue, StatusCode};
use tokio::sync::{OwnedSemaphorePermit, RwLock, Semaphore};
use zeex_core::{
    ActiveTransferRegistry, ContractVersion, CoreCommand, CoreEvent, CoreRuntime, SessionId,
    TransferJobOutcome, TransferSource, ZeexError,
};
use zeex_core::{
    DirectoryReadResult, EmptyTrashCompletion, EntryInspectionResult, MAX_THUMBNAIL_DIMENSION,
    MAX_THUMBNAIL_RGBA_BYTES, MIN_THUMBNAIL_DIMENSION,
};
use zeex_protocol::{
    CancelPairingChallengeRequest, ClaimPairingChallengeRequest, CreatePairingChallengeRequest,
    IssueDownloadTokenRequest, MAX_COMMANDS_BODY_BYTES, PAIRING_CANCEL_PATH,
    PAIRING_CHALLENGE_PATH, PAIRING_CLAIM_PATH, PAIRING_REVEAL_PATH, PairingCancelOutcome,
    RevealPairingChallengeRequest,
};

use crate::api::{HealthSnapshot, dispatch_runtime_command};
use crate::auth::{AuthError, AuthPolicy, PairingClaimOutcome, PcSessionSummary};
use crate::server::PcAccessCoordinator;
use crate::server::budget::{ResponseBudgetPermit, ResponseMemoryBudget};
use crate::server::guard::{
    ConnectionContext, budgeted_json_envelope_response, current_unix_secs, extract_bearer_token,
    extract_ws_binding_token, json_envelope_response, json_error_response,
    memory_budget_exhausted_response,
};
use crate::server::persist::DeferredPersist;
use crate::server::ws::{WsCloseReason, WsSessionHub, handle_ws_upgrade};

const DEFAULT_PC_CLIENT_LABEL: &str = "ZeEx PC";

const PREVIEW_ENVELOPE_OVERHEAD_BYTES: usize = 1024;

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) coordinator: Arc<RwLock<PcAccessCoordinator>>,
    pub(crate) runtime: Arc<RwLock<CoreRuntime>>,
    pub(crate) active_transfers: Arc<ActiveTransferRegistry>,
    pub(crate) ws_hub: Arc<WsSessionHub>,
    pub(crate) response_budget: ResponseMemoryBudget,
    pub(crate) listing_slot: Arc<Semaphore>,
    pub(crate) thumbnail_slots: Arc<Semaphore>,
    pub(crate) preview_slots: Arc<Semaphore>,
    pub(crate) deferred_persist: Arc<DeferredPersist>,
}

pub(crate) fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/api/health", get(handle_health))
        .route(zeex_protocol::FILE_UPLOAD_PATH, post(super::upload::file))
        .route(
            zeex_protocol::FOLDER_UPLOAD_PATH,
            post(super::upload::folder),
        )
        .route(
            zeex_protocol::FILE_DOWNLOAD_PATH,
            get(super::download::entry),
        )
        .route(
            zeex_protocol::FOLDER_DOWNLOAD_PATH,
            get(super::download::entry),
        )
        .route(PAIRING_CHALLENGE_PATH, post(handle_pairing_challenge))
        .route(PAIRING_REVEAL_PATH, post(handle_pairing_reveal))
        .route(PAIRING_CLAIM_PATH, post(handle_pairing_claim))
        .route(PAIRING_CANCEL_PATH, post(handle_pairing_cancel))
        .route(
            "/api/auth/download-token",
            post(handle_issue_download_token),
        )
        .route("/api/ws", get(handle_ws_upgrade))
        .route("/api/session/status", get(handle_session_status))
        .route(
            "/api/commands",
            post(handle_commands).layer(DefaultBodyLimit::max(MAX_COMMANDS_BODY_BYTES)),
        )
        .fallback(handle_not_found)
        .with_state(state)
}

pub(crate) async fn sweep_and_cleanup_expired(
    state: &AppState,
    now_unix_secs: u64,
) -> Vec<SessionId> {
    let expired = {
        let mut coordinator = state.coordinator.write().await;
        coordinator.auth_mut().sweep_expired(now_unix_secs)
    };
    if !expired.is_empty() {
        state
            .ws_hub
            .close_sessions(&expired, WsCloseReason::Expired)
            .await;
        let mut runtime = state.runtime.write().await;
        let _ = runtime.destroy_sessions(&expired);
    }
    expired
}

async fn handle_health(State(state): State<AppState>) -> Response {
    let transport = {
        let coordinator = state.coordinator.read().await;
        coordinator.controller().settings().clone()
    };
    let snapshot = HealthSnapshot {
        status: String::from("ok"),
        contract_version: ContractVersion::current(),
        transport,
        auth: AuthPolicy::secure_default(),
    };
    budgeted_json_envelope_response(&state.response_budget, None, StatusCode::OK, snapshot)
}

fn unauthorized_response(message: String) -> Response {
    json_error_response(StatusCode::UNAUTHORIZED, "unauthorized_session", message)
}

async fn handle_pairing_challenge(
    State(state): State<AppState>,
    Extension(context): Extension<ConnectionContext>,
    body: Bytes,
) -> Response {
    let request: CreatePairingChallengeRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_payload",
                error.to_string(),
            );
        }
    };
    let label = request
        .client_label
        .as_deref()
        .unwrap_or(DEFAULT_PC_CLIENT_LABEL);
    let client_key = context.peer_addr.ip().to_string();
    let now = current_unix_secs();

    let created = {
        let mut coordinator = state.coordinator.write().await;
        coordinator.create_pairing_challenge(
            &client_key,
            request.kind,
            label,
            context.transport_mode,
            request.client_commit.as_deref(),
            now,
        )
    };

    match created {
        Ok(challenge) => json_envelope_response(StatusCode::OK, challenge),
        Err(error) => auth_error_response(&error),
    }
}

async fn handle_pairing_reveal(
    State(state): State<AppState>,
    Extension(context): Extension<ConnectionContext>,
    body: Bytes,
) -> Response {
    let request: RevealPairingChallengeRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_payload",
                error.to_string(),
            );
        }
    };
    let client_key = context.peer_addr.ip().to_string();
    let now = current_unix_secs();

    let revealed = {
        let mut coordinator = state.coordinator.write().await;
        coordinator.reveal_manual_pairing(
            &client_key,
            &request.challenge_id,
            &request.claim_secret,
            &request.client_nonce,
            now,
        )
    };

    match revealed {
        Ok(outcome) => json_envelope_response(StatusCode::OK, outcome),
        Err(error) => auth_error_response(&error),
    }
}

async fn register_pc_runtime_session(
    state: &AppState,
    session_id: &SessionId,
) -> Result<(), Box<Response>> {
    let registered = {
        let mut runtime = state.runtime.write().await;
        runtime.register_pc_session(session_id.clone())
    };
    if let Err(error) = registered {
        let mut coordinator = state.coordinator.write().await;
        let _ = coordinator.auth_mut().revoke_session(session_id);
        return Err(Box::new(json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "session_registration_failed",
            error.to_string(),
        )));
    }
    let still_active = {
        let coordinator = state.coordinator.read().await;
        coordinator.auth().has_session_id(session_id)
    };
    if !still_active {
        let mut runtime = state.runtime.write().await;
        let _ = runtime.destroy_session(session_id);
        return Err(Box::new(auth_error_response(
            &AuthError::UnauthorizedSession,
        )));
    }
    Ok(())
}

async fn handle_pairing_claim(
    State(state): State<AppState>,
    Extension(context): Extension<ConnectionContext>,
    body: Bytes,
) -> Response {
    let request: ClaimPairingChallengeRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_payload",
                error.to_string(),
            );
        }
    };
    let client_key = context.peer_addr.ip().to_string();
    let now = current_unix_secs();
    let _ = sweep_and_cleanup_expired(&state, now).await;

    let claim_result = {
        let mut coordinator = state.coordinator.write().await;
        coordinator.auth_mut().claim_pairing_challenge(
            &client_key,
            &request.challenge_id,
            &request.claim_secret,
            now,
        )
    };

    match claim_result {
        Ok(PairingClaimOutcome::Approved(issued)) => {
            if issued.summary.transport_mode != context.transport_mode {
                let mut coordinator = state.coordinator.write().await;
                let _ = coordinator
                    .auth_mut()
                    .revoke_session(&issued.summary.session_id);
                return json_error_response(
                    StatusCode::FORBIDDEN,
                    "transport_mode_mismatch",
                    String::from(
                        "pairing challenge transport mode does not match current transport",
                    ),
                );
            }
            if let Err(response) =
                register_pc_runtime_session(&state, &issued.summary.session_id).await
            {
                return *response;
            }
            json_envelope_response(StatusCode::OK, PairingClaimOutcome::Approved(issued))
        }
        Ok(other) => json_envelope_response(StatusCode::OK, other),
        Err(error) => auth_error_response(&error),
    }
}

async fn handle_pairing_cancel(
    State(state): State<AppState>,
    Extension(context): Extension<ConnectionContext>,
    body: Bytes,
) -> Response {
    let request: CancelPairingChallengeRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_payload",
                error.to_string(),
            );
        }
    };
    let client_key = context.peer_addr.ip().to_string();
    let now = current_unix_secs();

    let cancelled = {
        let mut coordinator = state.coordinator.write().await;
        coordinator.auth_mut().cancel_pairing_challenge(
            &client_key,
            &request.challenge_id,
            &request.claim_secret,
            now,
        )
    };

    match cancelled {
        Ok(cancelled) => json_envelope_response(StatusCode::OK, PairingCancelOutcome { cancelled }),
        Err(error) => auth_error_response(&error),
    }
}

async fn handle_issue_download_token(
    State(state): State<AppState>,
    Extension(context): Extension<ConnectionContext>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let summary = match authenticate_request(&state, &headers, context).await {
        Ok(summary) => summary,
        Err(response) => return *response,
    };
    let Some(token) = extract_bearer_token(&headers) else {
        return auth_error_response(&AuthError::UnauthorizedSession);
    };
    let Some(ws_binding_token) = extract_ws_binding_token(&headers) else {
        return auth_error_response(&AuthError::InvalidWsBinding);
    };

    let request: IssueDownloadTokenRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_payload",
                error.to_string(),
            );
        }
    };

    let active_volume_id = {
        let runtime = state.runtime.read().await;
        runtime
            .sessions()
            .active_volume_id(&summary.session_id)
            .ok()
    };

    let now = current_unix_secs();
    let issued = {
        let mut coordinator = state.coordinator.write().await;
        match coordinator.authenticate_bound_session_for_transport(
            token,
            Some(ws_binding_token),
            context.transport_mode,
            now,
        ) {
            Ok(_) => coordinator.auth_mut().issue_download_token_for_volume(
                token,
                ws_binding_token,
                active_volume_id,
                &request.relative_path,
                request.is_directory,
                now,
            ),
            Err(error) => Err(error),
        }
    };

    match issued {
        Ok(download_token) => json_envelope_response(StatusCode::OK, download_token),
        Err(error) => {
            if matches!(error, AuthError::UnauthorizedSession) {
                let _ = sweep_and_cleanup_expired(&state, now).await;
            }
            auth_error_response(&error)
        }
    }
}

pub(super) async fn authenticate_request(
    state: &AppState,
    headers: &HeaderMap,
    context: ConnectionContext,
) -> Result<PcSessionSummary, Box<Response>> {
    let Some(token) = extract_bearer_token(headers) else {
        return Err(Box::new(unauthorized_response(String::from(
            "missing or malformed Bearer authorization header",
        ))));
    };
    let ws_binding_token = extract_ws_binding_token(headers);
    let now = current_unix_secs();
    let result = {
        let coordinator = state.coordinator.read().await;
        coordinator.authenticate_bound_session_for_transport(
            token,
            ws_binding_token,
            context.transport_mode,
            now,
        )
    };
    match result {
        Ok(summary) => Ok(summary),
        Err(error) => {
            if matches!(error, AuthError::UnauthorizedSession) {
                let _ = sweep_and_cleanup_expired(state, now).await;
            }
            Err(Box::new(auth_error_response(&error)))
        }
    }
}

async fn handle_session_status(
    State(state): State<AppState>,
    Extension(context): Extension<ConnectionContext>,
    headers: HeaderMap,
) -> Response {
    match authenticate_request(&state, &headers, context).await {
        Ok(summary) => {
            budgeted_json_envelope_response(&state.response_budget, None, StatusCode::OK, summary)
        }
        Err(response) => *response,
    }
}

fn estimate_preview_response_bytes(rgba_bytes: usize, path: &str, session_id: &SessionId) -> usize {
    let base64_bytes = rgba_bytes.div_ceil(3).saturating_mul(4);
    base64_bytes
        .saturating_add(path.len())
        .saturating_add(session_id.as_str().len())
        .saturating_add(PREVIEW_ENVELOPE_OVERHEAD_BYTES)
}

fn reserve_command_response_budget(
    state: &AppState,
    runtime: &CoreRuntime,
    command: &CoreCommand,
    session_id: &SessionId,
) -> Result<Option<ResponseBudgetPermit>, Box<Response>> {
    let volume_id = runtime
        .sessions()
        .active_volume_id(session_id)
        .unwrap_or_else(|_| runtime.volumes().primary_id().clone());
    let root = runtime
        .sessions()
        .root_for_volume(&volume_id)
        .unwrap_or_else(|_| runtime.root());
    let (path, estimate) = match command {
        CoreCommand::LoadImagePreview { path, request, .. } => (
            path.as_str(),
            runtime
                .image_engine()
                .estimate_preview_rgba_bytes_for_volume(&volume_id, root, path, *request),
        ),
        CoreCommand::LoadImageAnimation {
            path,
            request,
            reduced_motion,
            ..
        } => (
            path.as_str(),
            runtime
                .image_engine()
                .estimate_animation_rgba_bytes_for_volume(
                    &volume_id,
                    root,
                    path,
                    *request,
                    *reduced_motion,
                ),
        ),
        CoreCommand::LoadEntryThumbnail { path, max_size, .. } => {
            let clamped = (*max_size).clamp(MIN_THUMBNAIL_DIMENSION, MAX_THUMBNAIL_DIMENSION);
            let estimated = usize::try_from(clamped)
                .unwrap_or(MAX_THUMBNAIL_DIMENSION as usize)
                .saturating_mul(
                    usize::try_from(clamped).unwrap_or(MAX_THUMBNAIL_DIMENSION as usize),
                )
                .saturating_mul(4)
                .min(MAX_THUMBNAIL_RGBA_BYTES);
            (path.as_str(), Ok(estimated))
        }
        _ => return Ok(None),
    };
    match estimate {
        Ok(rgba_bytes) => {
            let estimated_json = estimate_preview_response_bytes(rgba_bytes, path, session_id);
            let Some(permit) = state.response_budget.try_acquire_bytes(estimated_json) else {
                return Err(Box::new(memory_budget_exhausted_response()));
            };
            Ok(Some(permit))
        }
        Err(error) => {
            let status = status_for_zeex_error(&error);
            Err(Box::new(budgeted_json_envelope_response(
                &state.response_budget,
                None,
                status,
                error,
            )))
        }
    }
}

fn validate_pc_command_policy(
    state: &AppState,
    command: &CoreCommand,
    authenticated_session_id: &SessionId,
) -> Result<(), Box<Response>> {
    if command.is_phone_pc_management()
        || matches!(
            command,
            CoreCommand::UpdatePcAccessTransport { .. }
                | CoreCommand::ResetPcAccessTransport { .. }
        )
    {
        return Err(Box::new(budgeted_json_envelope_response(
            &state.response_budget,
            None,
            StatusCode::FORBIDDEN,
            ZeexError::PermissionDenied {
                path: String::from("pc_access"),
            },
        )));
    }

    if let Some(command_session_id) = command.session_id()
        && *command_session_id != *authenticated_session_id
    {
        return Err(Box::new(budgeted_json_envelope_response(
            &state.response_budget,
            None,
            StatusCode::FORBIDDEN,
            ZeexError::PermissionDenied {
                path: command_session_id.as_str().to_owned(),
            },
        )));
    }
    Ok(())
}

enum OffloadedCommandResult {
    Listing(Result<(DirectoryReadResult, OwnedSemaphorePermit), ZeexError>),
    Inspection(Result<(EntryInspectionResult, OwnedSemaphorePermit), ZeexError>),
    Thumbnail(Result<(CoreEvent, OwnedSemaphorePermit), ZeexError>),
    ThumbnailDiskCache(Result<CoreEvent, ZeexError>),
    EmptyTrash(Result<EmptyTrashCompletion, ZeexError>),
    Transfer(Result<TransferJobOutcome, ZeexError>),
    Immediate(Result<CoreEvent, ZeexError>),
    ImagePreview(
        Result<(CoreEvent, OwnedSemaphorePermit), ZeexError>,
        Option<ResponseBudgetPermit>,
    ),
}

async fn run_immediate_transfer_command(
    state: &AppState,
    command: &CoreCommand,
) -> Option<OffloadedCommandResult> {
    match command {
        CoreCommand::StartTransfer {
            session_id,
            source,
            destination_dir,
            conflict_resolution,
        } => Some(OffloadedCommandResult::Immediate(
            state
                .start_background_transfer(
                    session_id.clone(),
                    source.clone(),
                    destination_dir.clone(),
                    *conflict_resolution,
                )
                .await,
        )),
        CoreCommand::GetTransferProgress {
            session_id,
            transfer_id,
        } => Some(OffloadedCommandResult::Immediate(
            state.get_transfer_progress(session_id.clone(), transfer_id.as_deref()),
        )),
        CoreCommand::CancelTransfer {
            session_id,
            transfer_id,
        } => Some(OffloadedCommandResult::Immediate(
            state.cancel_transfer(session_id.clone(), transfer_id.as_deref()),
        )),
        _ => None,
    }
}

async fn run_offloaded_transfer_command(
    state: &AppState,
    command: &CoreCommand,
) -> Option<OffloadedCommandResult> {
    if let Some(immediate) = run_immediate_transfer_command(state, command).await {
        return Some(immediate);
    }
    let (session_id, source, destination_dir, conflict_resolution) = match command {
        CoreCommand::CopyEntries {
            session_id,
            sources,
            destination_dir,
            conflict_resolution,
        } => (
            session_id.clone(),
            TransferSource::CopyEntries {
                sources: sources.clone(),
            },
            destination_dir.clone(),
            *conflict_resolution,
        ),
        CoreCommand::MoveEntries {
            session_id,
            sources,
            destination_dir,
            conflict_resolution,
        } => (
            session_id.clone(),
            TransferSource::MoveEntries {
                sources: sources.clone(),
            },
            destination_dir.clone(),
            *conflict_resolution,
        ),
        CoreCommand::PasteClipboard {
            session_id,
            destination_dir,
            conflict_resolution,
        } => (
            session_id.clone(),
            TransferSource::Clipboard,
            destination_dir.clone(),
            *conflict_resolution,
        ),
        CoreCommand::ResolveConflict {
            session_id,
            conflict_id,
            resolution,
        } => {
            if !state
                .runtime
                .read()
                .await
                .is_transfer_conflict(session_id, conflict_id)
            {
                return None;
            }
            (
                session_id.clone(),
                TransferSource::ResumeConflict {
                    conflict_id: conflict_id.clone(),
                    resolution: *resolution,
                },
                String::new(),
                None,
            )
        }
        _ => return None,
    };
    Some(OffloadedCommandResult::Transfer(
        state
            .run_blocking_transfer(session_id, source, destination_dir, conflict_resolution)
            .await,
    ))
}

async fn run_offloaded_command(
    state: &AppState,
    command: &CoreCommand,
    session_id: &SessionId,
) -> Result<Option<OffloadedCommandResult>, Box<Response>> {
    if let Some(transfer) = run_offloaded_transfer_command(state, command).await {
        return Ok(Some(transfer));
    }
    match command {
        CoreCommand::ListDirectoryRange {
            session_id,
            tab_id,
            path,
            range,
        } => Ok(Some(OffloadedCommandResult::Listing(
            state
                .run_listing(
                    session_id.clone(),
                    tab_id.clone(),
                    path.clone(),
                    range.clone(),
                )
                .await,
        ))),
        CoreCommand::InspectDirectoryEntries {
            session_id,
            tab_id,
            paths,
        } => Ok(Some(OffloadedCommandResult::Inspection(
            state
                .run_entry_inspection(session_id.clone(), tab_id.clone(), paths.clone())
                .await,
        ))),
        CoreCommand::LoadEntryThumbnail {
            session_id,
            tab_id,
            path,
            max_size,
        } => Ok(Some(OffloadedCommandResult::Thumbnail(
            state
                .run_entry_thumbnail(session_id.clone(), tab_id.clone(), path.clone(), *max_size)
                .await,
        ))),
        CoreCommand::GetThumbnailDiskCacheStatus { session_id } => {
            Ok(Some(OffloadedCommandResult::ThumbnailDiskCache(
                state
                    .run_thumbnail_disk_cache_status(session_id.clone())
                    .await,
            )))
        }
        CoreCommand::UpdateThumbnailDiskCacheSettings {
            session_id,
            settings,
        } => Ok(Some(OffloadedCommandResult::ThumbnailDiskCache(
            state
                .run_thumbnail_disk_cache_update(session_id.clone(), *settings)
                .await,
        ))),
        CoreCommand::ClearThumbnailDiskCache { session_id } => {
            Ok(Some(OffloadedCommandResult::ThumbnailDiskCache(
                state
                    .run_thumbnail_disk_cache_clear(session_id.clone())
                    .await,
            )))
        }
        CoreCommand::EmptyTrash { session_id } => Ok(Some(OffloadedCommandResult::EmptyTrash(
            state.run_empty_trash(session_id.clone()).await,
        ))),
        CoreCommand::LoadImagePreview {
            session_id: cmd_session,
            path,
            request,
        } => {
            let permit = {
                let runtime = state.runtime.read().await;
                reserve_command_response_budget(state, &runtime, command, session_id)?
            };
            let result = state
                .run_image_preview(cmd_session.clone(), path.clone(), *request)
                .await;
            Ok(Some(OffloadedCommandResult::ImagePreview(result, permit)))
        }
        CoreCommand::LoadImageAnimation {
            session_id: cmd_session,
            path,
            request,
            reduced_motion,
        } => {
            let permit = {
                let runtime = state.runtime.read().await;
                reserve_command_response_budget(state, &runtime, command, session_id)?
            };
            let result = state
                .run_image_animation(cmd_session.clone(), path.clone(), *request, *reduced_motion)
                .await;
            Ok(Some(OffloadedCommandResult::ImagePreview(result, permit)))
        }
        _ => Ok(None),
    }
}

struct DispatchedCommand {
    result: Result<CoreEvent, ZeexError>,
    permit: Option<ResponseBudgetPermit>,
}

fn finish_command_dispatch(
    state: &AppState,
    runtime: &mut CoreRuntime,
    verified_session_id: &SessionId,
    command: CoreCommand,
    offloaded: Option<OffloadedCommandResult>,
) -> Result<DispatchedCommand, Box<Response>> {
    match offloaded {
        Some(OffloadedCommandResult::ImagePreview(result, permit)) => Ok(DispatchedCommand {
            result: result.map(|(event, _permit)| event),
            permit,
        }),
        other_offloaded => {
            let permit =
                reserve_command_response_budget(state, runtime, &command, verified_session_id)?;
            let result = match other_offloaded {
                Some(OffloadedCommandResult::Listing(result)) => result
                    .and_then(|(page, _permit)| runtime.sessions_mut().finish_directory_read(page)),
                Some(OffloadedCommandResult::Inspection(result)) => {
                    result.and_then(|(details, _permit)| runtime.finish_entry_inspection(details))
                }
                Some(OffloadedCommandResult::Thumbnail(result)) => {
                    result.map(|(event, _permit)| event)
                }
                Some(
                    OffloadedCommandResult::ThumbnailDiskCache(result)
                    | OffloadedCommandResult::Immediate(result),
                ) => result,
                Some(OffloadedCommandResult::EmptyTrash(result)) => {
                    let event =
                        result.and_then(|completion| runtime.finish_empty_trash(completion));
                    if event.is_ok() && runtime.has_state_dir() {
                        state.deferred_persist.schedule();
                    }
                    state.ws_hub.runtime_changed();
                    event
                }
                Some(OffloadedCommandResult::Transfer(result)) => {
                    let event = result.and_then(|outcome| runtime.finish_transfer_job(outcome));
                    if event.is_ok() && runtime.has_state_dir() {
                        state.deferred_persist.schedule();
                    }
                    state.ws_hub.runtime_changed();
                    event
                }
                Some(OffloadedCommandResult::ImagePreview(..)) => Err(ZeexError::Internal {
                    detail: String::from("unexpected offloaded preview state"),
                }),
                None => match command {
                    CoreCommand::StepImageSibling {
                        session_id,
                        current_path,
                        direction,
                    } => {
                        let step_res = runtime.step_image_sibling_deferred_persist(
                            &session_id,
                            &current_path,
                            direction,
                            1,
                        );
                        state.ws_hub.runtime_changed();
                        step_res.map(|(target_path, siblings, needs_persist)| {
                            if needs_persist {
                                state.deferred_persist.schedule();
                            }
                            CoreEvent::ImageSiblingStepped {
                                session_id,
                                target_path,
                                siblings,
                            }
                        })
                    }
                    other => {
                        let result = dispatch_runtime_command(runtime, other);
                        state.ws_hub.runtime_changed();
                        result
                    }
                },
            };
            Ok(DispatchedCommand { result, permit })
        }
    }
}

async fn handle_commands(
    State(state): State<AppState>,
    Extension(context): Extension<ConnectionContext>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let summary = match authenticate_request(&state, &headers, context).await {
        Ok(summary) => summary,
        Err(response) => return *response,
    };
    let Some(token) = extract_bearer_token(&headers) else {
        return auth_error_response(&AuthError::UnauthorizedSession);
    };
    let Some(ws_binding_token) = extract_ws_binding_token(&headers) else {
        return auth_error_response(&AuthError::InvalidWsBinding);
    };

    let command: CoreCommand = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_command_payload",
                error.to_string(),
            );
        }
    };

    if let Err(response) = validate_pc_command_policy(&state, &command, &summary.session_id) {
        return *response;
    }

    let offloaded = match run_offloaded_command(&state, &command, &summary.session_id).await {
        Ok(value) => value,
        Err(response) => return *response,
    };

    if let Some(OffloadedCommandResult::Immediate(result)) = offloaded {
        let coordinator = state.coordinator.read().await;
        if let Err(error) = coordinator.authenticate_bound_session_for_transport(
            token,
            Some(ws_binding_token),
            context.transport_mode,
            current_unix_secs(),
        ) {
            return auth_error_response(&error);
        }
        return match result {
            Ok(event) => {
                budgeted_json_envelope_response(&state.response_budget, None, StatusCode::OK, event)
            }
            Err(error) => {
                let status = status_for_zeex_error(&error);
                budgeted_json_envelope_response(&state.response_budget, None, status, error)
            }
        };
    }

    let (result, reserved_permit) = {
        let coordinator = state.coordinator.read().await;
        let verified = match coordinator.authenticate_bound_session_for_transport(
            token,
            Some(ws_binding_token),
            context.transport_mode,
            current_unix_secs(),
        ) {
            Ok(verified) => verified,
            Err(error) => return auth_error_response(&error),
        };
        if let Err(response) = validate_pc_command_policy(&state, &command, &verified.session_id) {
            return *response;
        }
        let mut runtime = state.runtime.write().await;
        if command.session_id().is_some()
            && runtime
                .sessions()
                .client_kind(&verified.session_id)
                .is_err()
        {
            return json_error_response(
                StatusCode::UNAUTHORIZED,
                "unauthorized_session",
                AuthError::UnauthorizedSession.to_string(),
            );
        }
        match finish_command_dispatch(
            &state,
            &mut runtime,
            &verified.session_id,
            command,
            offloaded,
        ) {
            Ok(dispatched) => (dispatched.result, dispatched.permit),
            Err(response) => return *response,
        }
    };

    match result {
        Ok(event) => budgeted_json_envelope_response(
            &state.response_budget,
            reserved_permit,
            StatusCode::OK,
            event,
        ),
        Err(error) => {
            drop(reserved_permit);
            let status = status_for_zeex_error(&error);
            budgeted_json_envelope_response(&state.response_budget, None, status, error)
        }
    }
}

async fn handle_not_found() -> Response {
    json_error_response(
        StatusCode::NOT_FOUND,
        "not_found",
        String::from("endpoint not found"),
    )
}

pub(super) fn auth_error_response(error: &AuthError) -> Response {
    let (status, code) = match error {
        AuthError::InvalidConfig { .. } => (StatusCode::BAD_REQUEST, "invalid_config"),
        AuthError::InvalidInput { .. } => (StatusCode::BAD_REQUEST, "invalid_input"),
        AuthError::EntropyUnavailable { .. } => {
            (StatusCode::INTERNAL_SERVER_ERROR, "entropy_unavailable")
        }
        AuthError::TooManyPendingChallenges { .. } => {
            (StatusCode::TOO_MANY_REQUESTS, "too_many_pending_challenges")
        }
        AuthError::TooManyActiveSessions { .. } => {
            (StatusCode::TOO_MANY_REQUESTS, "too_many_active_sessions")
        }
        AuthError::TooManyDownloadTokens { .. } => {
            (StatusCode::TOO_MANY_REQUESTS, "too_many_download_tokens")
        }
        AuthError::ChallengeNotFound => (StatusCode::NOT_FOUND, "challenge_not_found"),
        AuthError::ChallengeExpired => (StatusCode::CONFLICT, "challenge_expired"),
        AuthError::ChallengeVerificationFailed => {
            (StatusCode::FORBIDDEN, "challenge_verification_failed")
        }
        AuthError::ChallengeAlreadyFinalized => {
            (StatusCode::CONFLICT, "challenge_already_finalized")
        }
        AuthError::InvalidClaimSecret => (StatusCode::FORBIDDEN, "invalid_claim_secret"),
        AuthError::CertificateMismatch => (StatusCode::FORBIDDEN, "certificate_mismatch"),
        AuthError::CertificateCommitmentMismatch => {
            (StatusCode::FORBIDDEN, "certificate_commitment_mismatch")
        }
        AuthError::RateLimited { .. } => (StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
        AuthError::UnauthorizedSession => (StatusCode::UNAUTHORIZED, "unauthorized_session"),
        AuthError::SessionAlreadyBound => (StatusCode::CONFLICT, "session_already_bound"),
        AuthError::SessionWsNotBound => (StatusCode::FORBIDDEN, "session_ws_not_bound"),
        AuthError::InvalidWsBinding => (StatusCode::FORBIDDEN, "invalid_ws_binding"),
        AuthError::WsConnectionMismatch => (StatusCode::FORBIDDEN, "ws_connection_mismatch"),
        AuthError::InvalidDownloadToken => (StatusCode::UNAUTHORIZED, "invalid_download_token"),
        AuthError::DownloadTargetMismatch => (StatusCode::FORBIDDEN, "download_target_mismatch"),
    };
    let mut response = json_error_response(status, code, error.to_string());
    if let AuthError::RateLimited { retry_after_secs } = error
        && let Ok(value) = HeaderValue::from_str(&retry_after_secs.to_string())
    {
        response.headers_mut().insert(RETRY_AFTER, value);
    }
    response
}

pub(super) const fn status_for_zeex_error(error: &ZeexError) -> StatusCode {
    match error {
        ZeexError::InvalidDirectoryRange { .. }
        | ZeexError::InvalidIdentifier { .. }
        | ZeexError::InvalidPath { .. }
        | ZeexError::UnsupportedAction { .. }
        | ZeexError::InvalidTextWindow { .. } => StatusCode::BAD_REQUEST,
        ZeexError::UnsupportedImageFormat { .. }
        | ZeexError::InvalidImageData { .. }
        | ZeexError::UnsupportedTextExtension { .. }
        | ZeexError::BinaryTextFile { .. }
        | ZeexError::InvalidTextEncoding { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        ZeexError::ImageMemoryLimitExceeded { .. } | ZeexError::ResourceLimitExceeded { .. } => {
            StatusCode::PAYLOAD_TOO_LARGE
        }
        ZeexError::NotFound { .. } => StatusCode::NOT_FOUND,
        ZeexError::StaleDirectory { .. }
        | ZeexError::AlreadyExists { .. }
        | ZeexError::Conflict { .. } => StatusCode::CONFLICT,
        ZeexError::PermissionDenied { .. }
        | ZeexError::ReadOnlyPath { .. }
        | ZeexError::TransportSecurityViolation { .. } => StatusCode::FORBIDDEN,
        ZeexError::Internal { .. } => StatusCode::INTERNAL_SERVER_ERROR,
    }
}
