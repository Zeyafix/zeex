use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Extension, State};
use axum::response::Response;
use axum::routing::{get, post};
use http::{HeaderMap, StatusCode};
use tokio::sync::RwLock;
use zeex_core::{ContractVersion, CoreCommand, CoreRuntime, ZeexError};

use crate::api::{HealthSnapshot, dispatch_runtime_command};
use crate::auth::{AuthPolicy, PcSessionSummary};
use crate::server::PcAccessCoordinator;
use crate::server::guard::{
    ConnectionContext, current_unix_secs, extract_bearer_token, json_envelope_response,
    json_error_response,
};

pub const MAX_COMMANDS_BODY_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) coordinator: Arc<RwLock<PcAccessCoordinator>>,
    pub(crate) runtime: Arc<RwLock<CoreRuntime>>,
}

pub(crate) fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/api/health", get(handle_health))
        .route("/api/session/status", get(handle_session_status))
        .route(
            "/api/commands",
            post(handle_commands).layer(DefaultBodyLimit::max(MAX_COMMANDS_BODY_BYTES)),
        )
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
    json_envelope_response(StatusCode::OK, snapshot)
}

async fn authenticate_request(
    state: &AppState,
    headers: &HeaderMap,
    context: ConnectionContext,
) -> Result<PcSessionSummary, Box<Response>> {
    let Some(token) = extract_bearer_token(headers) else {
        return Err(Box::new(json_error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized_session",
            String::from("missing or malformed Bearer authorization header"),
        )));
    };
    let now = current_unix_secs();
    let coordinator = state.coordinator.read().await;
    coordinator
        .authenticate_for_transport(token, context.transport_mode, now)
        .map_err(|error| {
            Box::new(json_error_response(
                StatusCode::UNAUTHORIZED,
                "unauthorized_session",
                error.to_string(),
            ))
        })
}

async fn handle_session_status(
    State(state): State<AppState>,
    Extension(context): Extension<ConnectionContext>,
    headers: HeaderMap,
) -> Response {
    match authenticate_request(&state, &headers, context).await {
        Ok(summary) => json_envelope_response(StatusCode::OK, summary),
        Err(response) => *response,
    }
}

async fn handle_commands(
    State(state): State<AppState>,
    Extension(context): Extension<ConnectionContext>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(token) = extract_bearer_token(&headers) else {
        return json_error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized_session",
            String::from("missing or malformed Bearer authorization header"),
        );
    };

    let session = match authenticate_request(&state, &headers, context).await {
        Ok(session) => session,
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

    if let Some(command_session_id) = command.session_id()
        && *command_session_id != session.session_id
    {
        return json_envelope_response(
            StatusCode::FORBIDDEN,
            ZeexError::PermissionDenied {
                path: command_session_id.as_str().to_owned(),
            },
        );
    }

    let result = {
        let coordinator = state.coordinator.read().await;
        let verified = match coordinator.authenticate_for_transport(
            token,
            context.transport_mode,
            current_unix_secs(),
        ) {
            Ok(verified) => verified,
            Err(error) => {
                return json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "unauthorized_session",
                    error.to_string(),
                );
            }
        };
        if let Some(command_session_id) = command.session_id()
            && *command_session_id != verified.session_id
        {
            return json_envelope_response(
                StatusCode::FORBIDDEN,
                ZeexError::PermissionDenied {
                    path: command_session_id.as_str().to_owned(),
                },
            );
        }
        let mut runtime = state.runtime.write().await;
        dispatch_runtime_command(&mut runtime, command)
    };

    match result {
        Ok(event) => json_envelope_response(StatusCode::OK, event),
        Err(error) => {
            let status = status_for_zeex_error(&error);
            json_envelope_response(status, error)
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
        | ZeexError::UnsupportedAction { .. }
        | ZeexError::InvalidTextWindow { .. } => StatusCode::BAD_REQUEST,
        ZeexError::UnsupportedTextExtension { .. }
        | ZeexError::BinaryTextFile { .. }
        | ZeexError::InvalidTextEncoding { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        ZeexError::ResourceLimitExceeded { .. } => StatusCode::PAYLOAD_TOO_LARGE,
        ZeexError::NotFound { .. } => StatusCode::NOT_FOUND,
        ZeexError::AlreadyExists { .. } | ZeexError::Conflict { .. } => StatusCode::CONFLICT,
        ZeexError::PermissionDenied { .. } | ZeexError::TransportSecurityViolation { .. } => {
            StatusCode::FORBIDDEN
        }
        ZeexError::Internal { .. } => StatusCode::INTERNAL_SERVER_ERROR,
    }
}
