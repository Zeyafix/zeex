mod crypto;
mod download_token;
mod pairing;
mod session;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeex_core::{PendingPcPairingInfo, SessionId, TransportSecurityMode};

pub use crypto::{constant_time_eq, encode_hex, sha256_digest, sha256_hex};
pub use download_token::{
    DEFAULT_DOWNLOAD_TOKEN_TTL_SECS, DEFAULT_MAX_DOWNLOAD_TOKENS, DownloadAuthorization,
};
pub use pairing::{
    DEFAULT_MAX_PENDING_CHALLENGES, DEFAULT_MAX_PENDING_CHALLENGES_PER_CLIENT,
    DEFAULT_MAX_RATE_LIMIT_CLIENTS, DEFAULT_PAIRING_CHALLENGE_TTL_SECS,
    DEFAULT_PAIRING_GLOBAL_REQUEST_MAX_PER_WINDOW, DEFAULT_PAIRING_REQUEST_MAX_PER_WINDOW,
    DEFAULT_PAIRING_REQUEST_WINDOW_SECS, DEFAULT_RATE_LIMIT_MAX_FAILURES,
    DEFAULT_RATE_LIMIT_WINDOW_SECS, PairingChallengeDetails, PairingChallengeStatus,
};
pub use session::{
    BoundWsSession, DEFAULT_HEARTBEAT_TIMEOUT_SECS, DEFAULT_INITIAL_WS_CONNECT_TIMEOUT_SECS,
    DEFAULT_MAX_ACTIVE_SESSIONS,
};

pub use zeex_protocol::{
    AuthPolicy, IssuedDownloadToken, IssuedPcSession, PairingCancelOutcome,
    PairingChallengeCreated, PairingChallengeKind, PairingChallengeRevealed, PairingClaimOutcome,
    PairingMode, PcSessionSummary, QrPairingPayload, WsConnectionId,
};

use download_token::DownloadTokenStore;
use pairing::{CreateChallengeParams, PairingStore};
use session::SessionRegistry;

const MAX_LABEL_LEN: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthConfig {
    pub pairing_challenge_ttl_secs: u64,
    pub max_pending_challenges: usize,
    pub max_pending_challenges_per_client: usize,
    pub pairing_request_max_per_window: usize,
    pub pairing_global_request_max_per_window: usize,
    pub pairing_request_window_secs: u64,
    pub rate_limit_max_failures: usize,
    pub rate_limit_global_max_failures: usize,
    pub rate_limit_window_secs: u64,
    pub initial_ws_connect_timeout_secs: u64,
    pub heartbeat_timeout_secs: u64,
    pub download_token_ttl_secs: u64,
    pub max_active_sessions: usize,
    pub max_download_tokens: usize,
    pub max_rate_limit_clients: usize,
}

impl AuthConfig {
    #[must_use]
    pub const fn secure_default() -> Self {
        Self {
            pairing_challenge_ttl_secs: DEFAULT_PAIRING_CHALLENGE_TTL_SECS,
            max_pending_challenges: DEFAULT_MAX_PENDING_CHALLENGES,
            max_pending_challenges_per_client: DEFAULT_MAX_PENDING_CHALLENGES_PER_CLIENT,
            pairing_request_max_per_window: DEFAULT_PAIRING_REQUEST_MAX_PER_WINDOW,
            pairing_global_request_max_per_window: DEFAULT_PAIRING_GLOBAL_REQUEST_MAX_PER_WINDOW,
            pairing_request_window_secs: DEFAULT_PAIRING_REQUEST_WINDOW_SECS,
            rate_limit_max_failures: DEFAULT_RATE_LIMIT_MAX_FAILURES,
            rate_limit_global_max_failures: DEFAULT_RATE_LIMIT_MAX_FAILURES,
            rate_limit_window_secs: DEFAULT_RATE_LIMIT_WINDOW_SECS,
            initial_ws_connect_timeout_secs: DEFAULT_INITIAL_WS_CONNECT_TIMEOUT_SECS,
            heartbeat_timeout_secs: DEFAULT_HEARTBEAT_TIMEOUT_SECS,
            download_token_ttl_secs: DEFAULT_DOWNLOAD_TOKEN_TTL_SECS,
            max_active_sessions: DEFAULT_MAX_ACTIVE_SESSIONS,
            max_download_tokens: DEFAULT_MAX_DOWNLOAD_TOKENS,
            max_rate_limit_clients: DEFAULT_MAX_RATE_LIMIT_CLIENTS,
        }
    }

    pub fn validate(&self) -> Result<(), AuthError> {
        require_positive_u64("pairingChallengeTtlSecs", self.pairing_challenge_ttl_secs)?;
        require_positive_usize("maxPendingChallenges", self.max_pending_challenges)?;
        require_positive_usize(
            "maxPendingChallengesPerClient",
            self.max_pending_challenges_per_client,
        )?;
        require_positive_usize(
            "pairingRequestMaxPerWindow",
            self.pairing_request_max_per_window,
        )?;
        require_positive_usize(
            "pairingGlobalRequestMaxPerWindow",
            self.pairing_global_request_max_per_window,
        )?;
        require_positive_u64("pairingRequestWindowSecs", self.pairing_request_window_secs)?;
        require_positive_usize("rateLimitMaxFailures", self.rate_limit_max_failures)?;
        require_positive_usize(
            "rateLimitGlobalMaxFailures",
            self.rate_limit_global_max_failures,
        )?;
        require_positive_u64("rateLimitWindowSecs", self.rate_limit_window_secs)?;
        require_positive_u64(
            "initialWsConnectTimeoutSecs",
            self.initial_ws_connect_timeout_secs,
        )?;
        require_positive_u64("heartbeatTimeoutSecs", self.heartbeat_timeout_secs)?;
        require_positive_u64("downloadTokenTtlSecs", self.download_token_ttl_secs)?;
        require_positive_usize("maxActiveSessions", self.max_active_sessions)?;
        require_positive_usize("maxDownloadTokens", self.max_download_tokens)?;
        require_positive_usize("maxRateLimitClients", self.max_rate_limit_clients)?;
        Ok(())
    }
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self::secure_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum AuthError {
    #[error("invalid authentication configuration for {field}: {reason}")]
    #[serde(rename_all = "camelCase")]
    InvalidConfig { field: String, reason: String },

    #[error("invalid authentication input for {field}: {reason}")]
    #[serde(rename_all = "camelCase")]
    InvalidInput { field: String, reason: String },

    #[error("cryptographic random number generation failed: {detail}")]
    #[serde(rename_all = "camelCase")]
    EntropyUnavailable { detail: String },

    #[error("too many pending authentication challenges (limit: {limit})")]
    #[serde(rename_all = "camelCase")]
    TooManyPendingChallenges { limit: usize },

    #[error("too many active PC sessions (limit: {limit})")]
    #[serde(rename_all = "camelCase")]
    TooManyActiveSessions { limit: usize },

    #[error("too many pending download tokens (limit: {limit})")]
    #[serde(rename_all = "camelCase")]
    TooManyDownloadTokens { limit: usize },

    #[error("pairing challenge not found")]
    ChallengeNotFound,

    #[error("pairing challenge expired")]
    ChallengeExpired,

    #[error("pairing challenge verification failed")]
    ChallengeVerificationFailed,

    #[error("pairing challenge already finalized")]
    ChallengeAlreadyFinalized,

    #[error("invalid pairing claim secret")]
    InvalidClaimSecret,

    #[error("TLS certificate does not match this phone's active certificate")]
    CertificateMismatch,

    #[error("TLS certificate commitment verification failed")]
    CertificateCommitmentMismatch,

    #[error("too many pairing attempts; retry after {retry_after_secs}s")]
    #[serde(rename_all = "camelCase")]
    RateLimited { retry_after_secs: u64 },

    #[error("session token is invalid, expired, or revoked")]
    UnauthorizedSession,

    #[error("PC session is already bound to an active WebSocket connection")]
    SessionAlreadyBound,

    #[error("PC session is not yet bound to an active WebSocket connection")]
    SessionWsNotBound,

    #[error("WebSocket session binding header is missing or invalid")]
    InvalidWsBinding,

    #[error("WebSocket connection does not own this PC session")]
    WsConnectionMismatch,

    #[error("download token is invalid, expired, or already used")]
    InvalidDownloadToken,

    #[error("download token does not match requested target")]
    DownloadTargetMismatch,
}

#[derive(Debug)]
pub struct PcAuthManager {
    config: AuthConfig,
    pairing: PairingStore,
    sessions: SessionRegistry,
    download_tokens: DownloadTokenStore,
}

impl Default for PcAuthManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PcAuthManager {
    #[must_use]
    pub fn new() -> Self {
        Self {
            config: AuthConfig::secure_default(),
            pairing: PairingStore::default(),
            sessions: SessionRegistry::default(),
            download_tokens: DownloadTokenStore::default(),
        }
    }

    pub fn with_config(config: AuthConfig) -> Result<Self, AuthError> {
        config.validate()?;
        Ok(Self {
            config,
            pairing: PairingStore::default(),
            sessions: SessionRegistry::default(),
            download_tokens: DownloadTokenStore::default(),
        })
    }

    #[must_use]
    pub const fn config(&self) -> &AuthConfig {
        &self.config
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_pairing_challenge(
        &mut self,
        client_key: &str,
        kind: PairingChallengeKind,
        client_label: impl AsRef<str>,
        transport_mode: TransportSecurityMode,
        client_commit: Option<&str>,
        active_leaf_sha256: Option<[u8; 32]>,
        now_unix_secs: u64,
    ) -> Result<PairingChallengeCreated, AuthError> {
        self.pairing.create_challenge(
            &CreateChallengeParams {
                client_key,
                kind,
                client_label: client_label.as_ref(),
                transport_mode,
                client_commit,
                active_leaf_sha256,
                now_unix_secs,
            },
            &self.config,
        )
    }

    pub fn reveal_manual_pairing(
        &mut self,
        client_key: &str,
        challenge_id: &str,
        claim_secret: &str,
        client_nonce: &str,
        active_leaf_sha256: Option<[u8; 32]>,
        now_unix_secs: u64,
    ) -> Result<PairingChallengeRevealed, AuthError> {
        self.pairing.reveal_manual_challenge(
            client_key,
            challenge_id,
            claim_secret,
            client_nonce,
            active_leaf_sha256,
            now_unix_secs,
            &self.config,
        )
    }

    #[must_use]
    pub fn list_pending_manual_pairings(&self, now_unix_secs: u64) -> Vec<PendingPcPairingInfo> {
        self.pairing.list_pending_manual_challenges(now_unix_secs)
    }

    pub fn inspect_qr_challenge(
        &self,
        challenge_id: &str,
        verification_nonce: &str,
        observed_cert_sha256: Option<&str>,
        active_leaf_sha256: Option<[u8; 32]>,
        now_unix_secs: u64,
    ) -> Result<PairingChallengeDetails, AuthError> {
        self.pairing.inspect_qr_challenge(
            challenge_id,
            verification_nonce,
            observed_cert_sha256,
            active_leaf_sha256,
            now_unix_secs,
        )
    }

    pub fn approve_pairing_challenge(
        &mut self,
        challenge_id: &str,
        verification_nonce: Option<&str>,
        observed_cert_sha256: Option<&str>,
        client_label_override: Option<&str>,
        active_leaf_sha256: Option<[u8; 32]>,
        now_unix_secs: u64,
    ) -> Result<PairingChallengeDetails, AuthError> {
        self.pairing.approve_challenge(
            challenge_id,
            verification_nonce,
            observed_cert_sha256,
            client_label_override,
            active_leaf_sha256,
            now_unix_secs,
        )
    }

    pub fn reject_pairing_challenge(&mut self, challenge_id: &str) -> Result<(), AuthError> {
        self.pairing.reject_challenge(challenge_id)
    }

    pub fn cancel_pairing_challenge(
        &mut self,
        client_key: &str,
        challenge_id: &str,
        claim_secret: &str,
        now_unix_secs: u64,
    ) -> Result<bool, AuthError> {
        self.pairing.cancel_challenge(
            client_key,
            challenge_id,
            claim_secret,
            now_unix_secs,
            &self.config,
        )
    }

    pub fn claim_pairing_challenge(
        &mut self,
        client_key: &str,
        challenge_id: &str,
        claim_secret: &str,
        now_unix_secs: u64,
    ) -> Result<PairingClaimOutcome, AuthError> {
        self.pairing.claim_challenge(
            client_key,
            challenge_id,
            claim_secret,
            now_unix_secs,
            &self.config,
            &mut self.sessions,
        )
    }

    #[must_use]
    pub fn pending_pairing_challenge_count(&self, now_unix_secs: u64) -> usize {
        self.pairing.pending_count(now_unix_secs)
    }

    pub(crate) fn cancel_pairing(&mut self) {
        self.pairing.clear_challenges();
    }

    pub fn authenticate_bearer(
        &self,
        bearer_token: &str,
        now_unix_secs: u64,
    ) -> Result<PcSessionSummary, AuthError> {
        self.sessions
            .authenticate_bearer(bearer_token, now_unix_secs, &self.config)
    }

    pub fn authenticate_bound_session(
        &self,
        bearer_token: &str,
        ws_binding_token: &str,
        now_unix_secs: u64,
    ) -> Result<PcSessionSummary, AuthError> {
        self.sessions.authenticate_bound_session(
            bearer_token,
            Some(ws_binding_token),
            None,
            now_unix_secs,
            &self.config,
        )
    }

    pub fn authenticate_bound_session_for_transport(
        &self,
        bearer_token: &str,
        ws_binding_token: Option<&str>,
        transport_mode: TransportSecurityMode,
        now_unix_secs: u64,
    ) -> Result<PcSessionSummary, AuthError> {
        self.sessions.authenticate_bound_session(
            bearer_token,
            ws_binding_token,
            Some(transport_mode),
            now_unix_secs,
            &self.config,
        )
    }

    #[must_use]
    pub fn has_session_id(&self, session_id: &SessionId) -> bool {
        self.sessions.contains_session_id(session_id)
    }

    pub fn bind_ws_connection(
        &mut self,
        bearer_token: &str,
        now_unix_secs: u64,
    ) -> Result<BoundWsSession, AuthError> {
        self.sessions
            .bind_ws_connection(bearer_token, None, now_unix_secs, &self.config)
    }

    pub fn bind_ws_connection_for_transport(
        &mut self,
        bearer_token: &str,
        transport_mode: TransportSecurityMode,
        now_unix_secs: u64,
    ) -> Result<BoundWsSession, AuthError> {
        self.sessions.bind_ws_connection(
            bearer_token,
            Some(transport_mode),
            now_unix_secs,
            &self.config,
        )
    }

    pub fn record_ws_heartbeat(
        &mut self,
        session_id: &SessionId,
        connection_id: &WsConnectionId,
        now_unix_secs: u64,
    ) -> Result<PcSessionSummary, AuthError> {
        self.sessions
            .record_ws_heartbeat(session_id, connection_id, now_unix_secs, &self.config)
    }

    #[must_use]
    pub fn is_ws_connection_alive(
        &self,
        session_id: &SessionId,
        connection_id: &WsConnectionId,
        now_unix_secs: u64,
    ) -> bool {
        self.sessions
            .is_ws_connection_alive(session_id, connection_id, now_unix_secs, &self.config)
    }

    pub fn disconnect_ws(
        &mut self,
        session_id: &SessionId,
        connection_id: &WsConnectionId,
    ) -> Result<bool, AuthError> {
        let removed = self
            .sessions
            .terminate_on_ws_disconnect(session_id, connection_id)?;
        if removed {
            self.download_tokens.revoke_for_session(session_id);
        }
        Ok(removed)
    }

    pub fn sweep_expired(&mut self, now_unix_secs: u64) -> Vec<SessionId> {
        let expired_sessions = self.sessions.sweep_expired(now_unix_secs, &self.config);
        self.download_tokens.revoke_for_sessions(&expired_sessions);
        self.download_tokens
            .evict_stale(now_unix_secs, &self.config, &self.sessions);
        self.pairing.prune(now_unix_secs, &self.config);
        expired_sessions
    }

    #[must_use]
    pub fn list_active_sessions(&self, now_unix_secs: u64) -> Vec<PcSessionSummary> {
        self.sessions
            .list_active_sessions(now_unix_secs, &self.config)
    }

    #[must_use]
    pub fn session_ids(&self) -> Vec<SessionId> {
        self.sessions.session_ids()
    }

    pub fn revoke_session(&mut self, session_id: &SessionId) -> bool {
        let removed = self.sessions.revoke_session(session_id);
        if removed {
            self.download_tokens.revoke_for_session(session_id);
        }
        removed
    }

    pub fn revoke_all_sessions(&mut self) -> Vec<SessionId> {
        let revoked = self.sessions.revoke_all_sessions();
        self.download_tokens.revoke_all();
        revoked
    }

    pub fn revoke_sessions_by_transport(&mut self, mode: TransportSecurityMode) -> Vec<SessionId> {
        self.pairing.revoke_by_transport(mode);
        let revoked = self.sessions.revoke_sessions_by_transport(mode);
        self.download_tokens.revoke_for_sessions(&revoked);
        revoked
    }

    pub fn issue_download_token(
        &mut self,
        bearer_token: &str,
        ws_binding_token: &str,
        relative_path: &str,
        is_directory: bool,
        now_unix_secs: u64,
    ) -> Result<IssuedDownloadToken, AuthError> {
        self.issue_download_token_for_volume(
            bearer_token,
            ws_binding_token,
            None,
            relative_path,
            is_directory,
            now_unix_secs,
        )
    }

    pub fn issue_download_token_for_volume(
        &mut self,
        bearer_token: &str,
        ws_binding_token: &str,
        volume_id: Option<zeex_core::VolumeId>,
        relative_path: &str,
        is_directory: bool,
        now_unix_secs: u64,
    ) -> Result<IssuedDownloadToken, AuthError> {
        let summary = self.sessions.authenticate_bound_session(
            bearer_token,
            Some(ws_binding_token),
            None,
            now_unix_secs,
            &self.config,
        )?;
        self.download_tokens.issue_token(
            download_token::DownloadTokenRequest {
                session_id: summary.session_id,
                volume_id,
                relative_path,
                is_directory,
            },
            now_unix_secs,
            &self.config,
            &self.sessions,
        )
    }

    pub fn consume_download_token(
        &mut self,
        download_token: &str,
        expected_relative_path: &str,
        expected_is_directory: bool,
        now_unix_secs: u64,
    ) -> Result<DownloadAuthorization, AuthError> {
        self.download_tokens.consume_token(
            download_token,
            |_, path, directory| {
                path == expected_relative_path && directory == expected_is_directory
            },
            now_unix_secs,
            &self.config,
            &self.sessions,
        )
    }

    pub(crate) fn consume_transfer_token(
        &mut self,
        token: &str,
        session: &SessionId,
        expect_directory: bool,
        now: u64,
    ) -> Result<DownloadAuthorization, AuthError> {
        self.download_tokens.consume_token(
            token,
            |owner, _, directory| owner == session && directory == expect_directory,
            now,
            &self.config,
            &self.sessions,
        )
    }

    pub(crate) fn is_session_active(&self, session: &SessionId, now: u64) -> bool {
        self.sessions.is_session_active(session, now, &self.config)
    }

    #[must_use]
    pub fn active_download_token_count(&self, now_unix_secs: u64) -> usize {
        self.download_tokens
            .active_count(now_unix_secs, &self.config, &self.sessions)
    }
}

fn require_positive_u64(field: &str, value: u64) -> Result<(), AuthError> {
    if value == 0 {
        return Err(AuthError::InvalidConfig {
            field: field.to_owned(),
            reason: String::from("value must be greater than zero"),
        });
    }
    Ok(())
}

fn require_positive_usize(field: &str, value: usize) -> Result<(), AuthError> {
    if value == 0 {
        return Err(AuthError::InvalidConfig {
            field: field.to_owned(),
            reason: String::from("value must be greater than zero"),
        });
    }
    Ok(())
}

pub(crate) fn validate_label(field: &str, value: &str) -> Result<String, AuthError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(AuthError::InvalidInput {
            field: field.to_owned(),
            reason: String::from("value must not be empty"),
        });
    }
    if trimmed.len() > MAX_LABEL_LEN {
        return Err(AuthError::InvalidInput {
            field: field.to_owned(),
            reason: String::from("value exceeds maximum length"),
        });
    }
    if trimmed.chars().any(char::is_control) {
        return Err(AuthError::InvalidInput {
            field: field.to_owned(),
            reason: String::from("value must not contain control characters"),
        });
    }
    Ok(trimmed.to_owned())
}
