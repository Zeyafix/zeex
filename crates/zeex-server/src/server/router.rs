use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Extension, State};
use axum::response::Response;
use axum::routing::{get, post};
use http::{HeaderMap, StatusCode};
use tokio::sync::RwLock;
use zeex_core::{ContractVersion, CoreCommand, CoreRuntime, SessionId, ZeexError};

use crate::api::{HealthSnapshot, dispatch_runtime_command};
use crate::auth::{AuthPolicy, PcSessionSummary};
use crate::server::PcAccessCoordinator;
use crate::server::budget::{ResponseBudgetPermit, ResponseMemoryBudget};
use crate::server::guard::{
    ConnectionContext, budgeted_json_envelope_response, current_unix_secs, extract_bearer_token,
    json_error_response, memory_budget_exhausted_response,
};

const PREVIEW_ENVELOPE_OVERHEAD_BYTES: usize = 1024;

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) coordinator: Arc<RwLock<PcAccessCoordinator>>,
    pub(crate) runtime: Arc<RwLock<CoreRuntime>>,
    pub(crate) response_budget: ResponseMemoryBudget,
}

pub(crate) fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/api/health", get(handle_health))
        .route("/api/session/status", get(handle_session_status))
        .route("/api/commands", post(handle_commands))
        .fallback(handle_not_found)
        .with_state(state)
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

fn session_mismatch_response() -> Response {
    json_error_response(
        StatusCode::FORBIDDEN,
        "session_mismatch",
        String::from("command sessionId does not match the authenticated PC session"),
    )
}

fn verify_command_session_ownership(
    command: &CoreCommand,
    authenticated_session_id: &SessionId,
) -> Result<(), Box<Response>> {
    if let Some(command_session_id) = command.session_id()
        && command_session_id != authenticated_session_id
    {
        return Err(Box::new(session_mismatch_response()));
    }
    Ok(())
}

async fn authenticate_request(
    state: &AppState,
    headers: &HeaderMap,
    context: ConnectionContext,
) -> Result<(String, PcSessionSummary), Box<Response>> {
    let Some(token) = extract_bearer_token(headers) else {
        return Err(Box::new(unauthorized_response(String::from(
            "missing or malformed Bearer authorization header",
        ))));
    };
    let now = current_unix_secs();
    let coordinator = state.coordinator.read().await;
    let summary = coordinator
        .authenticate_for_transport(token, context.transport_mode, now)
        .map_err(|error| Box::new(unauthorized_response(error.to_string())))?;
    Ok((token.to_owned(), summary))
}

async fn handle_session_status(
    State(state): State<AppState>,
    Extension(context): Extension<ConnectionContext>,
    headers: HeaderMap,
) -> Response {
    match authenticate_request(&state, &headers, context).await {
        Ok((_, summary)) => {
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

async fn handle_commands(
    State(state): State<AppState>,
    Extension(context): Extension<ConnectionContext>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (token, authenticated) = match authenticate_request(&state, &headers, context).await {
        Ok(pair) => pair,
        Err(response) => return *response,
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

    if let Err(response) = verify_command_session_ownership(&command, &authenticated.session_id) {
        return *response;
    }

    let (result, reserved_permit) = {
        let coordinator = state.coordinator.read().await;
        let verified = match coordinator.authenticate_for_transport(
            &token,
            context.transport_mode,
            current_unix_secs(),
        ) {
            Ok(summary) => summary,
            Err(error) => return unauthorized_response(error.to_string()),
        };
        if let Err(response) = verify_command_session_ownership(&command, &verified.session_id) {
            return *response;
        }

        let mut runtime = state.runtime.write().await;
        let reserved_permit: Option<ResponseBudgetPermit> =
            if let CoreCommand::LoadImagePreview { path, request, .. } = &command {
                match runtime.image_engine().estimate_preview_rgba_bytes(
                    runtime.root(),
                    path,
                    *request,
                ) {
                    Ok(rgba_bytes) => {
                        let estimated_json =
                            estimate_preview_response_bytes(rgba_bytes, path, &verified.session_id);
                        let Some(permit) = state.response_budget.try_acquire_bytes(estimated_json)
                        else {
                            return memory_budget_exhausted_response();
                        };
                        Some(permit)
                    }
                    Err(error) => {
                        let status = status_for_zeex_error(&error);
                        return budgeted_json_envelope_response(
                            &state.response_budget,
                            None,
                            status,
                            error,
                        );
                    }
                }
            } else {
                None
            };

        let dispatch_result = dispatch_runtime_command(&mut runtime, command);
        (dispatch_result, reserved_permit)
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

const fn status_for_zeex_error(error: &ZeexError) -> StatusCode {
    match error {
        ZeexError::InvalidIdentifier { .. }
        | ZeexError::InvalidPath { .. }
        | ZeexError::UnsupportedAction { .. } => StatusCode::BAD_REQUEST,
        ZeexError::UnsupportedImageFormat { .. } | ZeexError::InvalidImageData { .. } => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        ZeexError::ImageMemoryLimitExceeded { .. } => StatusCode::PAYLOAD_TOO_LARGE,
        ZeexError::NotFound { .. } => StatusCode::NOT_FOUND,
        ZeexError::AlreadyExists { .. } | ZeexError::Conflict { .. } => StatusCode::CONFLICT,
        ZeexError::PermissionDenied { .. } | ZeexError::TransportSecurityViolation { .. } => {
            StatusCode::FORBIDDEN
        }
        ZeexError::Internal { .. } => StatusCode::INTERNAL_SERVER_ERROR,
    }
}
