use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use axum::extract::{Extension, Query, State, WebSocketUpgrade};
use axum::response::Response;
use http::header::AUTHORIZATION;
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock, watch};
use zeex_core::{CoreRuntime, SessionId};

use crate::auth::{AuthError, WsConnectionId};
use crate::server::PcAccessCoordinator;
use crate::server::guard::{
    ConnectionContext, current_unix_secs, extract_bearer_token, json_error_response,
};
use crate::server::router::{AppState, sweep_and_cleanup_expired};

const CLOSE_SEND_TIMEOUT: Duration = Duration::from_millis(150);
const INITIAL_HANDSHAKE_SEND_TIMEOUT: Duration = Duration::from_secs(2);
const WS_CLOSE_CODE_REVOKED: u16 = 4000;
const WS_CLOSE_CODE_EXPIRED: u16 = 4001;
const WS_CLOSE_CODE_SERVER_STOPPED: u16 = 1001;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WsCloseReason {
    Revoked,
    Expired,
    ServerStopped,
}

impl WsCloseReason {
    fn close_frame(self) -> CloseFrame {
        match self {
            Self::Revoked => CloseFrame {
                code: WS_CLOSE_CODE_REVOKED,
                reason: "session revoked".into(),
            },
            Self::Expired => CloseFrame {
                code: WS_CLOSE_CODE_EXPIRED,
                reason: "session expired".into(),
            },
            Self::ServerStopped => CloseFrame {
                code: WS_CLOSE_CODE_SERVER_STOPPED,
                reason: "server stopped".into(),
            },
        }
    }
}

#[derive(Debug)]
struct ActiveWsEntry {
    connection_id: WsConnectionId,
    close_tx: watch::Sender<Option<WsCloseReason>>,
}

#[derive(Debug, Default)]
pub(crate) struct WsSessionHub {
    connections: Mutex<HashMap<SessionId, ActiveWsEntry>>,
}

impl WsSessionHub {
    pub(crate) async fn register(
        &self,
        session_id: SessionId,
        connection_id: WsConnectionId,
    ) -> watch::Receiver<Option<WsCloseReason>> {
        let (close_tx, close_rx) = watch::channel(None);
        let mut guard = self.connections.lock().await;
        if let Some(previous) = guard.insert(
            session_id,
            ActiveWsEntry {
                connection_id,
                close_tx,
            },
        ) {
            let _ = previous.close_tx.send(Some(WsCloseReason::Revoked));
        }
        close_rx
    }

    pub(crate) async fn unregister(&self, session_id: &SessionId, connection_id: &WsConnectionId) {
        let mut guard = self.connections.lock().await;
        let matches = guard
            .get(session_id)
            .is_some_and(|entry| entry.connection_id == *connection_id);
        if matches {
            guard.remove(session_id);
        }
    }

    pub(crate) async fn close_sessions(&self, session_ids: &[SessionId], reason: WsCloseReason) {
        if session_ids.is_empty() {
            return;
        }
        let entries: Vec<ActiveWsEntry> = {
            let mut guard = self.connections.lock().await;
            session_ids
                .iter()
                .filter_map(|session_id| guard.remove(session_id))
                .collect()
        };
        for entry in entries {
            let _ = entry.close_tx.send(Some(reason));
        }
    }

    pub(crate) async fn close_all(&self, reason: WsCloseReason) {
        let entries: Vec<ActiveWsEntry> = {
            let mut guard = self.connections.lock().await;
            guard.drain().map(|(_, entry)| entry).collect()
        };
        for entry in entries {
            let _ = entry.close_tx.send(Some(reason));
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WsAuthQuery {
    token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsClientMessage {
    Ping,
    Heartbeat,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsServerMessage {
    #[serde(rename_all = "camelCase")]
    SessionBound {
        session_id: SessionId,
        connection_id: WsConnectionId,
        ws_binding_token: String,
        heartbeat_timeout_secs: u64,
    },
    #[serde(rename_all = "camelCase")]
    Pong {
        session_id: SessionId,
        server_unix_secs: u64,
    },
}

impl fmt::Debug for WsServerMessage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SessionBound {
                session_id,
                connection_id,
                ws_binding_token: _,
                heartbeat_timeout_secs,
            } => formatter
                .debug_struct("SessionBound")
                .field("session_id", session_id)
                .field("connection_id", connection_id)
                .field("ws_binding_token", &"[REDACTED]")
                .field("heartbeat_timeout_secs", heartbeat_timeout_secs)
                .finish(),
            Self::Pong {
                session_id,
                server_unix_secs,
            } => formatter
                .debug_struct("Pong")
                .field("session_id", session_id)
                .field("server_unix_secs", server_unix_secs)
                .finish(),
        }
    }
}

struct WsSessionSettings {
    ws_binding_token: String,
    heartbeat_timeout_secs: u64,
    ping_interval: Duration,
    tick_interval: Duration,
}

struct WsSessionCleanupGuard {
    session_id: SessionId,
    connection_id: WsConnectionId,
    coordinator: Arc<RwLock<PcAccessCoordinator>>,
    runtime: Arc<RwLock<CoreRuntime>>,
    ws_hub: Arc<WsSessionHub>,
    cleaned_up: bool,
}

impl WsSessionCleanupGuard {
    async fn finish(&mut self) {
        if self.cleaned_up {
            return;
        }
        self.cleaned_up = true;
        cleanup_ws_session(
            &self.session_id,
            &self.connection_id,
            &self.coordinator,
            &self.runtime,
            &self.ws_hub,
        )
        .await;
    }
}

impl Drop for WsSessionCleanupGuard {
    fn drop(&mut self) {
        if self.cleaned_up {
            return;
        }
        self.cleaned_up = true;
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let session_id = self.session_id.clone();
            let connection_id = self.connection_id.clone();
            let coordinator = Arc::clone(&self.coordinator);
            let runtime = Arc::clone(&self.runtime);
            let ws_hub = Arc::clone(&self.ws_hub);
            handle.spawn(async move {
                cleanup_ws_session(&session_id, &connection_id, &coordinator, &runtime, &ws_hub)
                    .await;
            });
        }
    }
}

async fn cleanup_ws_session(
    session_id: &SessionId,
    connection_id: &WsConnectionId,
    coordinator: &Arc<RwLock<PcAccessCoordinator>>,
    runtime: &Arc<RwLock<CoreRuntime>>,
    ws_hub: &Arc<WsSessionHub>,
) {
    ws_hub.unregister(session_id, connection_id).await;
    let should_destroy_runtime = {
        let mut coord = coordinator.write().await;
        match coord.auth_mut().disconnect_ws(session_id, connection_id) {
            Ok(removed) => removed || !coord.auth().has_session_id(session_id),
            Err(AuthError::WsConnectionMismatch) => false,
            Err(_) => !coord.auth().has_session_id(session_id),
        }
    };
    if should_destroy_runtime {
        let mut core_runtime = runtime.write().await;
        let _ = core_runtime.destroy_session(session_id);
    }
}

fn resolve_ws_bearer_token<'a>(headers: &'a HeaderMap, query: &'a WsAuthQuery) -> Option<&'a str> {
    let header_token = extract_bearer_token(headers);
    if headers.contains_key(AUTHORIZATION) && header_token.is_none() {
        return None;
    }
    let query_token = query
        .token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    match (header_token, query_token) {
        (Some(header), Some(param)) => {
            if header == param {
                Some(header)
            } else {
                None
            }
        }
        (Some(header), None) => Some(header),
        (None, Some(param)) => Some(param),
        (None, None) => None,
    }
}

pub(crate) async fn handle_ws_upgrade(
    State(state): State<AppState>,
    Extension(context): Extension<ConnectionContext>,
    Query(query): Query<WsAuthQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(token) = resolve_ws_bearer_token(&headers, &query) else {
        return json_error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized_session",
            String::from("missing or invalid session token for WebSocket upgrade"),
        );
    };

    let now = current_unix_secs();
    sweep_and_cleanup_expired(&state, now).await;

    let (bound, heartbeat_timeout_secs) = {
        let mut coordinator = state.coordinator.write().await;
        let heartbeat_timeout_secs = coordinator.auth().config().heartbeat_timeout_secs;
        let result =
            coordinator.bind_ws_connection_for_transport(token, context.transport_mode, now);
        match result {
            Ok(bound) => (bound, heartbeat_timeout_secs),
            Err(AuthError::SessionAlreadyBound) => {
                return json_error_response(
                    StatusCode::CONFLICT,
                    "session_already_bound",
                    AuthError::SessionAlreadyBound.to_string(),
                );
            }
            Err(error) => {
                return json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "unauthorized_session",
                    error.to_string(),
                );
            }
        }
    };

    let session_id = bound.summary.session_id.clone();
    let connection_id = bound.connection_id.clone();
    let ws_binding_token = bound.ws_binding_token;
    let close_rx = state
        .ws_hub
        .register(session_id.clone(), connection_id.clone())
        .await;

    let still_alive = {
        let coordinator = state.coordinator.read().await;
        coordinator
            .auth()
            .is_ws_connection_alive(&session_id, &connection_id, now)
    };
    if !still_alive {
        state.ws_hub.unregister(&session_id, &connection_id).await;
        return json_error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized_session",
            AuthError::UnauthorizedSession.to_string(),
        );
    }

    let settings = WsSessionSettings {
        ws_binding_token,
        heartbeat_timeout_secs,
        ping_interval: Duration::from_secs((heartbeat_timeout_secs / 3).clamp(1, 15)),
        tick_interval: Duration::from_millis(250),
    };
    let cleanup_guard = WsSessionCleanupGuard {
        session_id,
        connection_id,
        coordinator: Arc::clone(&state.coordinator),
        runtime: Arc::clone(&state.runtime),
        ws_hub: Arc::clone(&state.ws_hub),
        cleaned_up: false,
    };

    ws.on_upgrade(move |socket| run_ws_session(socket, close_rx, cleanup_guard, settings))
}

async fn wait_for_close_reason(rx: &mut watch::Receiver<Option<WsCloseReason>>) -> WsCloseReason {
    if let Some(reason) = *rx.borrow() {
        return reason;
    }
    while rx.changed().await.is_ok() {
        if let Some(reason) = *rx.borrow() {
            return reason;
        }
    }
    WsCloseReason::ServerStopped
}

async fn send_close_frame(socket: &mut WebSocket, reason: WsCloseReason) {
    let _ = tokio::time::timeout(
        CLOSE_SEND_TIMEOUT,
        socket.send(Message::Close(Some(reason.close_frame()))),
    )
    .await;
}

async fn record_heartbeat_or_close(
    socket: &mut WebSocket,
    cleanup_guard: &WsSessionCleanupGuard,
    now: u64,
) -> bool {
    let updated = {
        let mut coordinator = cleanup_guard.coordinator.write().await;
        coordinator.auth_mut().record_ws_heartbeat(
            &cleanup_guard.session_id,
            &cleanup_guard.connection_id,
            now,
        )
    };
    if updated.is_err() {
        send_close_frame(socket, WsCloseReason::Expired).await;
        return false;
    }
    true
}

async fn handle_incoming_ws_message(
    socket: &mut WebSocket,
    cleanup_guard: &WsSessionCleanupGuard,
    incoming: Option<Result<Message, axum::Error>>,
) -> bool {
    match incoming {
        Some(Ok(Message::Ping(payload))) => {
            let now = current_unix_secs();
            if !record_heartbeat_or_close(socket, cleanup_guard, now).await {
                return false;
            }
            socket.send(Message::Pong(payload)).await.is_ok()
        }
        Some(Ok(Message::Pong(_))) => {
            let now = current_unix_secs();
            record_heartbeat_or_close(socket, cleanup_guard, now).await
        }
        Some(Ok(Message::Text(text))) => {
            if let Ok(WsClientMessage::Ping | WsClientMessage::Heartbeat) =
                serde_json::from_str::<WsClientMessage>(&text)
            {
                let now = current_unix_secs();
                if !record_heartbeat_or_close(socket, cleanup_guard, now).await {
                    return false;
                }
                let reply = WsServerMessage::Pong {
                    session_id: cleanup_guard.session_id.clone(),
                    server_unix_secs: now,
                };
                if let Ok(encoded) = serde_json::to_string(&reply)
                    && socket.send(Message::Text(encoded.into())).await.is_err()
                {
                    return false;
                }
            }
            true
        }
        Some(Ok(Message::Binary(_))) => true,
        Some(Ok(Message::Close(_)) | Err(_)) | None => false,
    }
}

async fn send_initial_session_bound(
    socket: &mut WebSocket,
    cleanup_guard: &WsSessionCleanupGuard,
    ws_binding_token: String,
    heartbeat_timeout_secs: u64,
) -> bool {
    let message = WsServerMessage::SessionBound {
        session_id: cleanup_guard.session_id.clone(),
        connection_id: cleanup_guard.connection_id.clone(),
        ws_binding_token,
        heartbeat_timeout_secs,
    };
    let Ok(encoded) = serde_json::to_string(&message) else {
        send_close_frame(socket, WsCloseReason::Revoked).await;
        return false;
    };
    drop(message);
    matches!(
        tokio::time::timeout(
            INITIAL_HANDSHAKE_SEND_TIMEOUT,
            socket.send(Message::Text(encoded.into())),
        )
        .await,
        Ok(Ok(()))
    )
}

async fn run_ws_session(
    mut socket: WebSocket,
    mut close_rx: watch::Receiver<Option<WsCloseReason>>,
    mut cleanup_guard: WsSessionCleanupGuard,
    settings: WsSessionSettings,
) {
    let WsSessionSettings {
        ws_binding_token,
        heartbeat_timeout_secs,
        ping_interval,
        tick_interval,
    } = settings;

    let immediate_close = *close_rx.borrow();
    if let Some(reason) = immediate_close {
        send_close_frame(&mut socket, reason).await;
        cleanup_guard.finish().await;
        return;
    }

    if !send_initial_session_bound(
        &mut socket,
        &cleanup_guard,
        ws_binding_token,
        heartbeat_timeout_secs,
    )
    .await
    {
        cleanup_guard.finish().await;
        return;
    }

    let mut ticker = tokio::time::interval(tick_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_ping = Instant::now();

    loop {
        tokio::select! {
            biased;
            reason = wait_for_close_reason(&mut close_rx) => {
                send_close_frame(&mut socket, reason).await;
                break;
            }
            _ = ticker.tick() => {
                let now = current_unix_secs();
                let alive = {
                    let coordinator = cleanup_guard.coordinator.read().await;
                    coordinator.auth().is_ws_connection_alive(
                        &cleanup_guard.session_id,
                        &cleanup_guard.connection_id,
                        now,
                    )
                };
                if !alive {
                    send_close_frame(&mut socket, WsCloseReason::Expired).await;
                    break;
                }
                if last_ping.elapsed() >= ping_interval {
                    if socket.send(Message::Ping(Bytes::from_static(b"zeex-hb"))).await.is_err() {
                        break;
                    }
                    last_ping = Instant::now();
                }
            }
            incoming = socket.recv() => {
                if !handle_incoming_ws_message(&mut socket, &cleanup_guard, incoming).await {
                    break;
                }
            }
        }
    }

    cleanup_guard.finish().await;
}
