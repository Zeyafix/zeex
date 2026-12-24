use crate::{
    Endpoint, REMOTE_IO_TIMEOUT, RemoteError, RemoteFailure, parse_error_response,
    transport::{self, RemoteIo, ServerScheme},
};
use futures_util::{SinkExt, StreamExt};
use http::header::{
    AUTHORIZATION, CONNECTION, HOST, ORIGIN, SEC_WEBSOCKET_KEY, SEC_WEBSOCKET_VERSION, UPGRADE,
};
use http::{HeaderValue, Method, Request};
use std::time::Duration;
use tokio::sync::broadcast;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::error::Error as TungsteniteError;
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use zeex_core::SessionId;
use zeex_protocol::{
    MAX_WS_FRAME_BYTES, SessionUpdate, WS_CLOSE_CODE_EXPIRED, WS_CLOSE_CODE_REVOKED,
    WS_EVENTS_HEADER, WS_EVENTS_VERSION, WsServerMessage,
};

pub const MAX_PENDING_UPDATES: usize = 32;

pub(crate) async fn connect_and_bind_ws(
    parsed: &Endpoint,
    bearer_token: &str,
) -> Result<(Binding, SessionId, String), RemoteFailure> {
    let stream = parsed.open_stream().await?;
    let (ws_scheme, origin_scheme) = match parsed.scheme {
        ServerScheme::Https => ("wss", "https"),
        ServerScheme::Http => ("ws", "http"),
    };
    let ws_uri = format!("{ws_scheme}://{}/api/ws", parsed.host_header);
    let origin = format!("{origin_scheme}://{}", parsed.host_header);
    let request = Request::builder()
        .method(Method::GET)
        .uri(&ws_uri)
        .header(
            HOST,
            HeaderValue::from_str(&parsed.host_header)
                .map_err(|error| RemoteError::new("invalid_host_header", error.to_string()))?,
        )
        .header(
            ORIGIN,
            HeaderValue::from_str(&origin)
                .map_err(|error| RemoteError::new("invalid_origin_header", error.to_string()))?,
        )
        .header(AUTHORIZATION, transport::authorization(bearer_token)?)
        .header(WS_EVENTS_HEADER, WS_EVENTS_VERSION)
        .header(CONNECTION, HeaderValue::from_static("Upgrade"))
        .header(UPGRADE, HeaderValue::from_static("websocket"))
        .header(SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13"))
        .header(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_str(&generate_key())
                .map_err(|error| RemoteError::new("ws_handshake_failed", error.to_string()))?,
        )
        .body(())
        .map_err(|error| RemoteError::new("ws_request_build_failed", error.to_string()))?;

    let (mut ws_stream, response) = tokio::time::timeout(
        REMOTE_IO_TIMEOUT,
        tokio_tungstenite::client_async_with_config(
            request,
            stream,
            Some(
                tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
                    .max_message_size(Some(MAX_WS_FRAME_BYTES))
                    .max_frame_size(Some(MAX_WS_FRAME_BYTES)),
            ),
        ),
    )
    .await
    .map_err(|_| {
        RemoteError::new(
            "ws_handshake_timeout",
            String::from("timed out establishing WebSocket session binding"),
        )
    })?
    .map_err(map_tungstenite_handshake_error)?;

    let (session_id, ws_binding_token, timeout) =
        tokio::time::timeout(REMOTE_IO_TIMEOUT, read_session_bound_frame(&mut ws_stream))
            .await
            .map_err(|_| {
                RemoteError::new("ws_bind_timeout", "timed out waiting for session binding")
            })??;
    let negotiated = response
        .headers()
        .get(WS_EVENTS_HEADER)
        .is_some_and(|v| v == WS_EVENTS_VERSION);
    let binding = Binding::start(ws_stream, timeout, session_id.clone(), negotiated);
    Ok((binding, session_id, ws_binding_token))
}

fn map_tungstenite_handshake_error(error: TungsteniteError) -> RemoteFailure {
    if let TungsteniteError::Http(response) = error {
        let status = response.status();
        let body = response.into_body().unwrap_or_default();
        return parse_error_response(status, &body);
    }
    RemoteFailure::Transport(RemoteError::new(
        "ws_handshake_failed",
        format!("WebSocket handshake failed: {error}"),
    ))
}

async fn read_session_bound_frame(
    ws_stream: &mut WebSocketStream<RemoteIo>,
) -> Result<(SessionId, String, Duration), RemoteFailure> {
    loop {
        match ws_stream.next().await {
            Some(Ok(WsMessage::Text(text))) => {
                let parsed: WsServerMessage = serde_json::from_str(&text).map_err(|_| {
                    RemoteError::new(
                        "invalid_ws_handshake",
                        "failed to parse session_bound frame",
                    )
                })?;
                if let WsServerMessage::SessionBound {
                    session_id,
                    ws_binding_token,
                    heartbeat_timeout_secs,
                    ..
                } = parsed
                {
                    if !(1..=86_400).contains(&heartbeat_timeout_secs) {
                        return Err(RemoteError::new(
                            "invalid_ws_handshake",
                            "invalid heartbeat timeout",
                        )
                        .into());
                    }
                    return Ok((
                        session_id,
                        ws_binding_token,
                        Duration::from_secs(heartbeat_timeout_secs),
                    ));
                }
                return Err(RemoteError::new(
                    "invalid_ws_handshake",
                    String::from("unexpected initial WebSocket frame; expected session_bound"),
                )
                .into());
            }
            Some(Ok(WsMessage::Ping(payload))) => {
                let _ = ws_stream.send(WsMessage::Pong(payload)).await;
            }
            Some(Ok(WsMessage::Pong(_) | WsMessage::Frame(_))) => {}
            Some(Ok(WsMessage::Binary(_))) => {
                return Err(RemoteError::new(
                    "invalid_ws_handshake",
                    String::from("unexpected binary WebSocket frame before session_bound"),
                )
                .into());
            }
            Some(Ok(WsMessage::Close(_))) | None => {
                return Err(RemoteError::new(
                    "ws_closed_before_bind",
                    String::from("WebSocket closed before receiving session_bound frame"),
                )
                .into());
            }
            Some(Err(error)) => {
                return Err(RemoteError::new(
                    "ws_read_failed",
                    format!("failed to read WebSocket session_bound frame: {error}"),
                )
                .into());
            }
        }
    }
}

pub(crate) struct Binding {
    ended: tokio::sync::watch::Receiver<Option<RemoteError>>,
    task: tokio::task::JoinHandle<()>,
    updates: Option<broadcast::Sender<SessionUpdate>>,
}

impl Binding {
    fn start(
        mut socket: WebSocketStream<RemoteIo>,
        timeout: Duration,
        session: SessionId,
        negotiated: bool,
    ) -> Self {
        let updates = negotiated.then(|| broadcast::channel(MAX_PENDING_UPDATES).0);
        let sender = updates.clone();
        let (tx, ended) = tokio::sync::watch::channel(None);
        let task = tokio::spawn(async move {
            tokio::select! {
                () = tx.closed() => {}
                error = monitor(&mut socket, timeout, &session, sender.as_ref()) => {
                    tx.send_replace(Some(error));
                }
            }
            let _ = tokio::time::timeout(Duration::from_secs(2), socket.close(None)).await;
        });
        Self {
            ended,
            task,
            updates,
        }
    }

    pub(crate) fn subscribe(&self) -> Option<SessionUpdates<'_>> {
        Some(SessionUpdates {
            binding: self,
            receiver: self.updates.as_ref()?.subscribe(),
        })
    }

    pub(crate) async fn closed(&self) -> RemoteError {
        let mut rx = self.ended.clone();
        let result = rx.wait_for(Option::is_some).await;
        result
            .ok()
            .and_then(|reason| reason.clone())
            .unwrap_or_else(|| RemoteError::new("ws_closed", "WebSocket closed"))
    }

    pub(crate) async fn disconnect(self) {
        drop(self.ended);
        let _ = self.task.await;
    }
}

async fn monitor(
    socket: &mut WebSocketStream<RemoteIo>,
    timeout: Duration,
    session: &SessionId,
    updates: Option<&broadcast::Sender<SessionUpdate>>,
) -> RemoteError {
    let mut cursor = 0_u64;
    let mut deadline = tokio::time::Instant::now() + timeout;
    loop {
        if tokio::time::Instant::now() >= deadline {
            return RemoteError::new("heartbeat_timeout", "server heartbeat timed out");
        }
        match tokio::time::timeout_at(deadline, socket.next()).await {
            Err(_) => return RemoteError::new("heartbeat_timeout", "server heartbeat timed out"),
            Ok(Some(Ok(WsMessage::Ping(_)))) => {
                if !matches!(
                    tokio::time::timeout_at(deadline, socket.flush()).await,
                    Ok(Ok(()))
                ) {
                    return RemoteError::new(
                        "heartbeat_failed",
                        "failed to answer server heartbeat",
                    );
                }
                deadline = tokio::time::Instant::now() + timeout;
            }
            Ok(Some(Ok(WsMessage::Pong(_)))) => {
                deadline = tokio::time::Instant::now() + timeout;
            }
            Ok(Some(Ok(WsMessage::Text(text)))) => match serde_json::from_str(&text) {
                Ok(WsServerMessage::Pong { session_id, .. }) if &session_id == session => {
                    deadline = tokio::time::Instant::now() + timeout;
                }
                Ok(WsServerMessage::SessionUpdate {
                    session_id,
                    cursor: next,
                    update,
                }) if &session_id == session && next > cursor => {
                    let Some(sender) = updates else {
                        return RemoteError::new("invalid_ws_frame", "unsolicited session update");
                    };
                    let update = if next == cursor + 1 {
                        update
                    } else {
                        SessionUpdate::ResyncRequired
                    };
                    cursor = next;
                    let _ = sender.send(update);
                }
                _ => {
                    return RemoteError::new(
                        "invalid_ws_frame",
                        "invalid session or WebSocket message",
                    );
                }
            },
            Ok(Some(Ok(WsMessage::Close(frame)))) => {
                return match frame.map(|f| u16::from(f.code)) {
                    Some(WS_CLOSE_CODE_REVOKED) => {
                        RemoteError::new("session_revoked", "session revoked")
                    }
                    Some(WS_CLOSE_CODE_EXPIRED) => {
                        RemoteError::new("session_expired", "session expired")
                    }
                    _ => RemoteError::new("ws_closed", "server closed the connection"),
                };
            }
            Ok(Some(Err(_)) | None) => {
                return RemoteError::new("ws_closed", "lost WebSocket connection");
            }
            Ok(Some(Ok(_))) => {
                return RemoteError::new("invalid_ws_frame", "unexpected WebSocket message");
            }
        }
    }
}

pub struct SessionUpdates<'a> {
    binding: &'a Binding,
    receiver: broadcast::Receiver<SessionUpdate>,
}

impl std::fmt::Debug for SessionUpdates<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SessionUpdates")
            .finish_non_exhaustive()
    }
}

impl SessionUpdates<'_> {
    pub async fn recv(&mut self) -> Result<SessionUpdate, RemoteError> {
        tokio::select! {
            biased;
            error = self.binding.closed() => Err(error),
            item = self.receiver.recv() => match item {
                Ok(update) => Ok(update),
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    self.receiver = self.receiver.resubscribe();
                    Ok(SessionUpdate::ResyncRequired)
                }
                Err(broadcast::error::RecvError::Closed) => Err(RemoteError::new("ws_closed", "session closed")),
            },
        }
    }
}
