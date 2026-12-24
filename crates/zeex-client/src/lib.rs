#![forbid(unsafe_code)]

mod download;
mod socket;
mod transport;
mod upload;

pub use upload::{BatchUploadOutcome, UploadProgress};

use std::fmt;
use std::sync::Mutex;
use std::time::Duration;

pub use download::DownloadProgress;
use http::StatusCode;
pub use socket::{MAX_PENDING_UPDATES, SessionUpdates};
use tokio::sync::broadcast;
pub use transport::Endpoint;
use zeex_core::{ContractVersion, CoreCommand, CoreEvent, SessionId, ZeexError};
use zeex_core::{SessionAction, TabId};
pub use zeex_protocol::SessionUpdate;
use zeex_protocol::{
    ApiEnvelope, ApiErrorResponse, ClaimQrChallengeRequest, CreateQrChallengeRequest,
    ExchangePairingCodeRequest, IssuedPcSession, MAX_COMMANDS_BODY_BYTES, PcSessionSummary,
    QrChallengeCreated, QrClaimOutcome,
};

const REMOTE_IO_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct RemoteError {
    pub code: &'static str,
    pub message: String,
}

impl RemoteError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug)]
pub enum RemoteFailure {
    Core(ZeexError),
    Api {
        status: StatusCode,
        error: ApiErrorResponse,
    },
    Transport(RemoteError),
}

impl From<RemoteError> for RemoteFailure {
    fn from(error: RemoteError) -> Self {
        Self::Transport(error)
    }
}

impl fmt::Display for RemoteFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core(err) => err.fmt(f),
            Self::Api { status, error } => write!(
                f,
                "HTTP {}: {} ({})",
                status.as_u16(),
                error.message,
                error.code
            ),
            Self::Transport(err) => f.write_str(&err.message),
        }
    }
}
impl std::error::Error for RemoteFailure {}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for RemoteError {}

struct Credentials {
    bearer_token: String,
    ws_binding_token: String,
}

pub struct Client {
    endpoint: Endpoint,
    session_id: SessionId,
    credentials: Credentials,
    binding: Option<socket::Binding>,
    cancel_listings: Mutex<broadcast::Sender<Option<TabId>>>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

fn validate_token(value: &str, code: &'static str) -> Result<(), RemoteError> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(RemoteError::new(code, "invalid session credential"));
    }
    Ok(())
}

fn check_version(version: ContractVersion) -> Result<(), RemoteError> {
    let expected = ContractVersion::current();
    if version.major != expected.major || version.minor != expected.minor {
        return Err(RemoteError::new(
            "incompatible_contract_version",
            format!("server contract {version} is incompatible with {expected}"),
        ));
    }
    Ok(())
}

fn parse_error_response(status: StatusCode, body: &[u8]) -> RemoteFailure {
    if let Ok(envelope) = serde_json::from_slice::<ApiEnvelope<ZeexError>>(body) {
        return match check_version(envelope.contract_version) {
            Ok(()) => RemoteFailure::Core(envelope.data),
            Err(error) => error.into(),
        };
    }
    if let Ok(envelope) = serde_json::from_slice::<ApiEnvelope<ApiErrorResponse>>(body) {
        return match check_version(envelope.contract_version) {
            Ok(()) => RemoteFailure::Api {
                status,
                error: envelope.data,
            },
            Err(error) => error.into(),
        };
    }
    RemoteError::new(
        "remote_http_error",
        format!("unexpected HTTP response ({status})"),
    )
    .into()
}

fn encode(payload: &impl serde::Serialize) -> Result<bytes::Bytes, RemoteError> {
    let body = serde_json::to_vec(payload).map_err(|_| {
        RemoteError::new("command_serialization_failed", "cannot serialize request")
    })?;
    if body.len() > MAX_COMMANDS_BODY_BYTES {
        return Err(RemoteError::new(
            "request_too_large",
            "command exceeds the API request limit",
        ));
    }
    Ok(body.into())
}

impl Endpoint {
    async fn exchange<T: serde::de::DeserializeOwned>(
        &self,
        credentials: Option<&Credentials>,
        path: &str,
        body: Option<bytes::Bytes>,
    ) -> Result<T, RemoteFailure> {
        let (status, bytes) = self
            .request(
                credentials,
                path,
                body,
                http::HeaderMap::new(),
                transport::collect_response,
            )
            .await?;
        decode(status, &bytes)
    }

    async fn check_compatibility(&self) -> Result<(), RemoteFailure> {
        self.exchange::<serde::de::IgnoredAny>(None, "/api/health", None)
            .await?;
        Ok(())
    }

    pub async fn create_challenge(
        &self,
        client_label: Option<String>,
    ) -> Result<QrChallengeCreated, RemoteFailure> {
        self.check_compatibility().await?;
        self.exchange(
            None,
            "/api/auth/qr/challenge",
            Some(encode(&CreateQrChallengeRequest { client_label })?),
        )
        .await
    }

    pub async fn claim_challenge(
        &self,
        challenge: &QrChallengeCreated,
    ) -> Result<Option<Client>, RemoteFailure> {
        let request = ClaimQrChallengeRequest {
            challenge_id: challenge.challenge_id.clone(),
            claim_secret: challenge.claim_secret.clone(),
        };
        match self
            .exchange(None, "/api/auth/qr/claim", Some(encode(&request)?))
            .await?
        {
            QrClaimOutcome::Pending => Ok(None),
            QrClaimOutcome::Rejected => {
                Err(RemoteError::new("pairing_rejected", "phone rejected pairing").into())
            }
            QrClaimOutcome::Expired => {
                Err(RemoteError::new("pairing_expired", "pairing challenge expired").into())
            }
            QrClaimOutcome::Approved(issued) => self.bind_issued(issued).await.map(Some),
        }
    }

    pub async fn pair_with_code(
        &self,
        code: String,
        client_label: Option<String>,
    ) -> Result<Client, RemoteFailure> {
        self.check_compatibility().await?;
        let issued = self
            .exchange(
                None,
                "/api/auth/code/exchange",
                Some(encode(&ExchangePairingCodeRequest { code, client_label })?),
            )
            .await?;
        self.bind_issued(issued).await
    }

    async fn bind_issued(&self, issued: IssuedPcSession) -> Result<Client, RemoteFailure> {
        let client = self.bind(issued.bearer_token).await?;
        if client.session_id != issued.summary.session_id {
            client.disconnect().await;
            return Err(RemoteError::new(
                "session_mismatch",
                "pairing and binding sessions differ",
            )
            .into());
        }
        Ok(client)
    }

    pub async fn connect(
        &self,
        bearer_token: String,
        external_binding: Option<String>,
    ) -> Result<Client, RemoteFailure> {
        validate_token(&bearer_token, "invalid_bearer_token")?;
        let Some(ws_binding_token) = external_binding else {
            self.check_compatibility().await?;
            return self.bind(bearer_token).await;
        };
        validate_token(&ws_binding_token, "invalid_ws_binding")?;
        let credentials = Credentials {
            bearer_token,
            ws_binding_token,
        };
        let summary: PcSessionSummary = self
            .exchange(Some(&credentials), "/api/session/status", None)
            .await?;
        Ok(Client {
            endpoint: self.clone(),
            session_id: summary.session_id,
            credentials,
            binding: None,
            cancel_listings: Mutex::new(broadcast::channel(MAX_PENDING_UPDATES).0),
        })
    }

    async fn bind(&self, bearer_token: String) -> Result<Client, RemoteFailure> {
        validate_token(&bearer_token, "invalid_bearer_token")?;
        let (binding, session_id, ws_binding_token) =
            socket::connect_and_bind_ws(self, &bearer_token).await?;
        validate_token(&ws_binding_token, "invalid_ws_binding")?;
        Ok(Client {
            endpoint: self.clone(),
            session_id,
            credentials: Credentials {
                bearer_token,
                ws_binding_token,
            },
            binding: Some(binding),
            cancel_listings: Mutex::new(broadcast::channel(MAX_PENDING_UPDATES).0),
        })
    }
}

fn decode<T: serde::de::DeserializeOwned>(
    status: StatusCode,
    bytes: &[u8],
) -> Result<T, RemoteFailure> {
    if status != StatusCode::OK {
        return Err(parse_error_response(status, bytes));
    }
    let envelope: ApiEnvelope<T> = serde_json::from_slice(bytes)
        .map_err(|_| RemoteError::new("invalid_server_response", "invalid API response"))?;
    check_version(envelope.contract_version)?;
    Ok(envelope.data)
}

fn validate_reply(
    session: &SessionId,
    command: &CoreCommand,
    event: &CoreEvent,
) -> Result<(), RemoteError> {
    let owner = match event {
        CoreEvent::ContractVersionReported { .. }
            if matches!(command, CoreCommand::GetContractVersion) =>
        {
            return Ok(());
        }
        CoreEvent::SessionState { snapshot }
        | CoreEvent::BackHandled { snapshot, .. }
        | CoreEvent::NavigateUpHandled { snapshot, .. } => &snapshot.session_id,
        CoreEvent::TabOpened { session_id, .. }
        | CoreEvent::TabClosed { session_id, .. }
        | CoreEvent::DirectoryListed { session_id, .. }
        | CoreEvent::DirectoryRangeListed { session_id, .. }
        | CoreEvent::SessionEvents { session_id, .. }
        | CoreEvent::EntryCreated { session_id, .. }
        | CoreEvent::EntryRenamed { session_id, .. }
        | CoreEvent::ClipboardUpdated { session_id, .. }
        | CoreEvent::TransferCompleted { session_id, .. }
        | CoreEvent::TrashItemsMoved { session_id, .. }
        | CoreEvent::TrashListed { session_id, .. }
        | CoreEvent::TrashRestored { session_id, .. }
        | CoreEvent::TrashItemDeletedPermanently { session_id, .. }
        | CoreEvent::TrashEmptied { session_id, .. }
        | CoreEvent::ConflictRequired { session_id, .. }
        | CoreEvent::ConflictCancelled { session_id, .. }
        | CoreEvent::ImageInspected { session_id, .. }
        | CoreEvent::ImagePreviewLoaded { session_id, .. }
        | CoreEvent::ImageRotated { session_id, .. }
        | CoreEvent::TextDocumentOpened { session_id, .. }
        | CoreEvent::TextWindowRead { session_id, .. }
        | CoreEvent::TextDocumentUpdated { session_id, .. }
        | CoreEvent::TextDocumentSaved { session_id, .. }
        | CoreEvent::TextDocumentExternalConflict { session_id, .. }
        | CoreEvent::TextDocumentClosed { session_id, .. } => session_id,
        _ => {
            return Err(RemoteError::new(
                "invalid_server_response",
                "unexpected command response",
            ));
        }
    };
    if owner != session || command.session_id() != Some(session) {
        return Err(RemoteError::new(
            "session_mismatch",
            "response belongs to another session",
        ));
    }
    if matches!(command, CoreCommand::ListDirectoryRange { .. })
        && command.directory_page(event).is_none()
    {
        return Err(RemoteError::new(
            "invalid_directory_page",
            "directory page does not match the request",
        ));
    }
    Ok(())
}

async fn listing_cancelled(listing: Option<(&TabId, broadcast::Receiver<Option<TabId>>)>) {
    let Some((tab, mut events)) = listing else {
        return std::future::pending().await;
    };
    while let Ok(Some(other)) = events.recv().await {
        if other == *tab {
            break;
        }
    }
}

impl Client {
    #[must_use]
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    pub fn subscribe(&self) -> Result<SessionUpdates<'_>, RemoteError> {
        self.binding
            .as_ref()
            .and_then(socket::Binding::subscribe)
            .ok_or_else(|| {
                RemoteError::new(
                    "events_unavailable",
                    "session updates require a compatible owned WebSocket",
                )
            })
    }

    pub async fn closed(&self) -> RemoteError {
        match &self.binding {
            Some(binding) => binding.closed().await,
            None => std::future::pending().await,
        }
    }

    pub async fn execute(&self, command: &CoreCommand) -> Result<CoreEvent, RemoteFailure> {
        let listing = {
            let cancellations = self
                .cancel_listings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match command {
                CoreCommand::ListDirectoryRange { tab_id, .. } => {
                    let _ = cancellations.send(Some(tab_id.clone()));
                    Some((tab_id, cancellations.subscribe()))
                }
                CoreCommand::CloseTab { tab_id, .. } => {
                    let _ = cancellations.send(Some(tab_id.clone()));
                    None
                }
                CoreCommand::Session {
                    action:
                        SessionAction::NavigateTo { .. }
                        | SessionAction::NavigateToBreadcrumb { .. }
                        | SessionAction::NavigateUp
                        | SessionAction::Back,
                    ..
                } => {
                    let _ = cancellations.send(None);
                    None
                }
                _ => None,
            }
        };
        let request = self.endpoint.exchange(
            Some(&self.credentials),
            "/api/commands",
            Some(encode(command)?),
        );
        tokio::select! {
            biased;
            error = self.closed() => Err(error.into()),
            () = listing_cancelled(listing) => Err(RemoteError::new("listing_cancelled", "directory request superseded").into()),
            result = request => {
                let event = result?;
                validate_reply(&self.session_id, command, &event)?;
                Ok(event)
            },
        }
    }

    pub async fn disconnect(self) {
        if let Some(binding) = self.binding {
            binding.disconnect().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_foreign_replies_and_phone_credentials_even_on_success() -> Result<(), ZeexError> {
        let session = SessionId::new("pc-current")?;
        let command = CoreCommand::ListTrash {
            session_id: session.clone(),
        };
        let mut event = CoreEvent::TrashListed {
            session_id: SessionId::new("pc-expired")?,
            items: vec![],
        };
        assert!(
            matches!(validate_reply(&session, &command, &event), Err(err) if err.code == "session_mismatch")
        );
        event = CoreEvent::PcPairingCodeIssued {
            session_id: session.clone(),
            pairing_code: zeex_core::PcPairingCodeSnapshot {
                code: "never-return-this".into(),
                created_at_unix_secs: 1,
                expires_at_unix_secs: 2,
            },
        };
        assert!(
            matches!(validate_reply(&session, &command, &event), Err(err) if err.code == "invalid_server_response")
        );
        Ok(())
    }

    #[test]
    fn credential_headers_are_redacted_in_diagnostics() -> Result<(), Box<dyn std::error::Error>> {
        let credentials = Credentials {
            bearer_token: "bearer-secret".into(),
            ws_binding_token: "binding-secret".into(),
        };
        let request = Endpoint::new("http://127.0.0.1", None)?
            .request_builder(Some(&credentials), http::Method::GET, "/api/session/status")?
            .body(())?;
        let debug = format!("{request:?}");
        assert!(!debug.contains(&credentials.bearer_token));
        assert!(!debug.contains(&credentials.ws_binding_token));
        Ok(())
    }
}
