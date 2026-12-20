#![forbid(unsafe_code)]

mod socket;
mod transport;

use std::fmt;
use std::time::Duration;

use http::StatusCode;
pub use socket::{MAX_PENDING_UPDATES, SessionUpdates};
pub use transport::Endpoint;
use zeex_core::{ContractVersion, CoreCommand, CoreEvent, SessionId, ZeexError};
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
        let (status, bytes) = self.request(credentials, path, body).await?;
        if status != StatusCode::OK {
            return Err(parse_error_response(status, &bytes));
        }
        let envelope: ApiEnvelope<T> = serde_json::from_slice(&bytes)
            .map_err(|_| RemoteError::new("invalid_server_response", "invalid API response"))?;
        check_version(envelope.contract_version)?;
        Ok(envelope.data)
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
        })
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
        let request = self.endpoint.exchange(
            Some(&self.credentials),
            "/api/commands",
            Some(encode(command)?),
        );
        tokio::select! {
            biased;
            error = self.closed() => Err(error.into()),
            result = request => result,
        }
    }

    pub async fn disconnect(self) {
        if let Some(binding) = self.binding {
            binding.disconnect().await;
        }
    }
}
