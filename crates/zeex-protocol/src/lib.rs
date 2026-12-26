#![forbid(unsafe_code)]

pub mod discovery;
pub mod pairing;
mod schema;

use std::fmt;

use schemars::JsonSchema;

pub use discovery::{
    DEFAULT_DISCOVERY_TTL_SECS, DiscoveredPhoneEndpoint, DiscoveryAdvertisement, MDNS_MULTICAST_V4,
    MDNS_PORT, ZEEX_DISCOVERY_MULTICAST_V4, ZEEX_DISCOVERY_PORT, ZEEX_DISCOVERY_VERSION,
    ZEEX_SERVICE_TYPE,
};
pub use pairing::{
    PairingFormatError, QrPairingPayload, compute_sas_client_commit, compute_sas_client_commit_hex,
    derive_sas_verification_code, encode_hex_lower, format_cert_sha256_colon,
    format_cert_sha256_hex, parse_cert_sha256, parse_hex_fixed, parse_nonce_128,
};
pub use schema::render_protocol_schemas;
use serde::{Deserialize, Serialize};
use zeex_core::{
    ContractVersion, FsChangeKind, PcAccessTransportSettings, PcSessionInfo, SessionId,
    StorageVolumeInfo, TabId,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PairingMode {
    LocalOnly,
    LanApproval,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuthPolicy {
    pub pairing_mode: PairingMode,
    pub require_token: bool,
}

impl AuthPolicy {
    #[must_use]
    pub const fn secure_default() -> Self {
        Self {
            pairing_mode: PairingMode::LanApproval,
            require_token: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApiEnvelope<T> {
    pub contract_version: ContractVersion,
    pub data: T,
}

impl<T> ApiEnvelope<T> {
    #[must_use]
    pub const fn new(data: T) -> Self {
        Self {
            contract_version: ContractVersion::current(),
            data,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HealthSnapshot {
    pub status: String,
    pub contract_version: ContractVersion,
    pub transport: PcAccessTransportSettings,
    pub auth: AuthPolicy,
}

#[must_use]
pub fn health_snapshot() -> HealthSnapshot {
    HealthSnapshot {
        status: String::from("ok"),
        contract_version: ContractVersion::current(),
        transport: PcAccessTransportSettings::secure_default(),
        auth: AuthPolicy::secure_default(),
    }
}

pub type PcSessionSummary = PcSessionInfo;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct WsConnectionId(String);

impl From<String> for WsConnectionId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl WsConnectionId {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl fmt::Display for WsConnectionId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IssuedPcSession {
    pub summary: PcSessionSummary,
    pub bearer_token: String,
}

impl fmt::Debug for IssuedPcSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IssuedPcSession")
            .field("summary", &self.summary)
            .field("bearer_token", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PairingChallengeKind {
    Qr,
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreatePairingChallengeRequest {
    pub kind: PairingChallengeKind,
    #[serde(default)]
    pub client_label: Option<String>,
    #[serde(default)]
    pub client_commit: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairingChallengeCreated {
    pub challenge_id: String,
    pub claim_secret: String,
    #[serde(default)]
    pub verification_nonce: Option<String>,
    #[serde(default)]
    pub server_nonce: Option<String>,
    pub expires_at_unix_secs: u64,
}

impl fmt::Debug for PairingChallengeCreated {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PairingChallengeCreated")
            .field("challenge_id", &self.challenge_id)
            .field("claim_secret", &"[REDACTED]")
            .field(
                "verification_nonce",
                &self.verification_nonce.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "server_nonce",
                &self.server_nonce.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_at_unix_secs", &self.expires_at_unix_secs)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RevealPairingChallengeRequest {
    pub challenge_id: String,
    pub claim_secret: String,
    pub client_nonce: String,
}

impl fmt::Debug for RevealPairingChallengeRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RevealPairingChallengeRequest")
            .field("challenge_id", &self.challenge_id)
            .field("claim_secret", &"[REDACTED]")
            .field("client_nonce", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairingChallengeRevealed {
    pub challenge_id: String,
    pub expires_at_unix_secs: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClaimPairingChallengeRequest {
    pub challenge_id: String,
    pub claim_secret: String,
}

impl fmt::Debug for ClaimPairingChallengeRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ClaimPairingChallengeRequest")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PairingClaimOutcome {
    Pending,
    Rejected,
    Expired,
    Approved(IssuedPcSession),
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CancelPairingChallengeRequest {
    pub challenge_id: String,
    pub claim_secret: String,
}

impl fmt::Debug for CancelPairingChallengeRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CancelPairingChallengeRequest")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PairingCancelOutcome {
    pub cancelled: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IssuedDownloadToken {
    pub token: String,
    pub session_id: SessionId,
    pub relative_path: String,
    pub is_directory: bool,
    pub expires_at_unix_secs: u64,
}

impl fmt::Debug for IssuedDownloadToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IssuedDownloadToken")
            .field("token", &"[REDACTED]")
            .field("session_id", &self.session_id)
            .field("relative_path", &self.relative_path)
            .field("is_directory", &self.is_directory)
            .field("expires_at_unix_secs", &self.expires_at_unix_secs)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IssueDownloadTokenRequest {
    pub relative_path: String,
    #[serde(default)]
    pub is_directory: bool,
}

pub const PAIRING_CHALLENGE_PATH: &str = "/api/auth/pairing/challenge";
pub const PAIRING_REVEAL_PATH: &str = "/api/auth/pairing/reveal";
pub const PAIRING_CLAIM_PATH: &str = "/api/auth/pairing/claim";
pub const PAIRING_CANCEL_PATH: &str = "/api/auth/pairing/cancel";
pub const WS_BINDING_HEADER_NAME: &str = "x-zeex-ws-binding";
pub const OTHER_SESSION_ORIGIN: &str = "other";
pub const DOWNLOAD_TOKEN_HEADER_NAME: &str = "x-zeex-download-token";
pub const FILE_DOWNLOAD_PATH: &str = "/api/download/file";
pub const FOLDER_DOWNLOAD_PATH: &str = "/api/download/folder";
pub const FILE_UPLOAD_PATH: &str = "/api/upload/file";
pub const FILE_UPLOAD_MEDIA_TYPE: &str = "application/vnd.zeex.file";
pub const FOLDER_UPLOAD_PATH: &str = "/api/upload/folder";
pub const FOLDER_UPLOAD_MEDIA_TYPE: &str = "application/vnd.zeex.folder";
pub const MAX_UPLOAD_METADATA_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileUpload {
    pub destination: String,
    pub size_bytes: u64,
    pub on_conflict: Option<zeex_core::ConflictPolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum FolderUploadEntry {
    Directory { path: String },
    File { path: String, size_bytes: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApiErrorResponse {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsClientMessage {
    Ping,
    Heartbeat,
}

pub const WS_EVENTS_HEADER: &str = "x-zeex-events";
pub const WS_EVENTS_VERSION: &str = "1";
pub const MAX_WS_FRAME_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum SessionUpdate {
    FsChanged {
        kind: FsChangeKind,
        own_change: bool,
        affected_paths: Vec<String>,
        parent_directories: Vec<String>,
    },
    TabPathHealed {
        tab_id: TabId,
        previous_path: String,
        current_path: String,
    },
    VolumesChanged {
        volumes: Vec<StorageVolumeInfo>,
    },
    ResyncRequired,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsServerMessage {
    #[serde(rename_all = "camelCase")]
    SessionUpdate {
        session_id: SessionId,
        cursor: u64,
        update: SessionUpdate,
    },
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
            Self::SessionUpdate {
                session_id,
                cursor,
                update,
            } => formatter
                .debug_struct("SessionUpdate")
                .field("session_id", session_id)
                .field("cursor", cursor)
                .field("update", update)
                .finish(),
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

pub const MAX_COMMANDS_BODY_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_INFLIGHT_RESPONSE_BYTES: usize = 48 * 1024 * 1024;
pub const WS_CLOSE_CODE_REVOKED: u16 = 4000;
pub const WS_CLOSE_CODE_EXPIRED: u16 = 4001;
