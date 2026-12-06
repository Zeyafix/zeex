use std::collections::HashMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use zeex_core::{SessionId, TransportSecurityMode};

use super::crypto::{TokenDigest, digest_bearer_token, generate_random_hex};
use super::{AuthConfig, AuthError, validate_label};

pub const DEFAULT_DISCONNECT_GRACE_SECS: u64 = 15;
pub const DEFAULT_HEARTBEAT_TIMEOUT_SECS: u64 = 45;
pub const DEFAULT_MAX_ACTIVE_SESSIONS: usize = 32;

const SESSION_ID_ENTROPY_BYTES: usize = 16;
const BEARER_TOKEN_ENTROPY_BYTES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PcSessionSummary {
    pub session_id: SessionId,
    pub client_label: String,
    pub transport_mode: TransportSecurityMode,
    pub created_at_unix_secs: u64,
    pub last_heartbeat_unix_secs: u64,
    pub ws_connected: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone)]
struct SessionRecord {
    session_id: SessionId,
    token_digest: TokenDigest,
    client_label: String,
    transport_mode: TransportSecurityMode,
    created_at_unix_secs: u64,
    last_heartbeat_unix_secs: u64,
    ws_connected: bool,
    disconnected_since_unix_secs: Option<u64>,
}

impl SessionRecord {
    fn summary(&self) -> PcSessionSummary {
        PcSessionSummary {
            session_id: self.session_id.clone(),
            client_label: self.client_label.clone(),
            transport_mode: self.transport_mode,
            created_at_unix_secs: self.created_at_unix_secs,
            last_heartbeat_unix_secs: self.last_heartbeat_unix_secs,
            ws_connected: self.ws_connected,
        }
    }

    fn is_expired(&self, now_unix_secs: u64, config: &AuthConfig) -> bool {
        let heartbeat_deadline = self
            .last_heartbeat_unix_secs
            .saturating_add(config.heartbeat_timeout_secs);
        if now_unix_secs >= heartbeat_deadline {
            return true;
        }
        if let Some(disconnected_at) = self.disconnected_since_unix_secs {
            let grace_deadline = disconnected_at.saturating_add(config.disconnect_grace_secs);
            if now_unix_secs >= grace_deadline {
                return true;
            }
        }
        false
    }
}

#[derive(Debug, Default)]
pub(crate) struct SessionRegistry {
    sessions_by_id: HashMap<SessionId, SessionRecord>,
    session_id_by_token: HashMap<TokenDigest, SessionId>,
}

impl SessionRegistry {
    pub(crate) fn check_capacity(&self, config: &AuthConfig) -> Result<(), AuthError> {
        if self.sessions_by_id.len() >= config.max_active_sessions {
            return Err(AuthError::TooManyActiveSessions {
                limit: config.max_active_sessions,
            });
        }
        Ok(())
    }

    pub(crate) fn issue_session(
        &mut self,
        client_label: &str,
        transport_mode: TransportSecurityMode,
        now_unix_secs: u64,
        config: &AuthConfig,
    ) -> Result<IssuedPcSession, AuthError> {
        let normalized_label = validate_label("clientLabel", client_label)?;
        self.check_capacity(config)?;

        let session_id = loop {
            let suffix = generate_random_hex(SESSION_ID_ENTROPY_BYTES)?;
            let candidate = SessionId::new(format!("pc-{suffix}")).map_err(|error| {
                AuthError::EntropyUnavailable {
                    detail: error.to_string(),
                }
            })?;
            if !self.sessions_by_id.contains_key(&candidate) {
                break candidate;
            }
        };

        let bearer_token = format!(
            "zx_tok_{}",
            generate_random_hex(BEARER_TOKEN_ENTROPY_BYTES)?
        );
        let token_digest = digest_bearer_token(&bearer_token);

        let record = SessionRecord {
            session_id: session_id.clone(),
            token_digest,
            client_label: normalized_label,
            transport_mode,
            created_at_unix_secs: now_unix_secs,
            last_heartbeat_unix_secs: now_unix_secs,
            ws_connected: false,
            disconnected_since_unix_secs: None,
        };
        let summary = record.summary();
        self.session_id_by_token
            .insert(token_digest, session_id.clone());
        self.sessions_by_id.insert(session_id, record);

        Ok(IssuedPcSession {
            summary,
            bearer_token,
        })
    }

    pub(crate) fn authenticate_bearer(
        &self,
        bearer_token: &str,
        now_unix_secs: u64,
        config: &AuthConfig,
    ) -> Result<PcSessionSummary, AuthError> {
        let token_digest = digest_bearer_token(bearer_token);
        let Some(session_id) = self.session_id_by_token.get(&token_digest) else {
            return Err(AuthError::UnauthorizedSession);
        };
        let Some(record) = self.sessions_by_id.get(session_id) else {
            return Err(AuthError::UnauthorizedSession);
        };
        if record.is_expired(now_unix_secs, config) {
            return Err(AuthError::UnauthorizedSession);
        }
        Ok(record.summary())
    }

    pub(crate) fn is_session_active(
        &self,
        session_id: &SessionId,
        now_unix_secs: u64,
        config: &AuthConfig,
    ) -> bool {
        self.sessions_by_id
            .get(session_id)
            .is_some_and(|record| !record.is_expired(now_unix_secs, config))
    }

    pub(crate) fn mark_ws_connected(
        &mut self,
        bearer_token: &str,
        now_unix_secs: u64,
        config: &AuthConfig,
    ) -> Result<PcSessionSummary, AuthError> {
        let record = self.lookup_active_mut(bearer_token, now_unix_secs, config)?;
        record.ws_connected = true;
        record.disconnected_since_unix_secs = None;
        record.last_heartbeat_unix_secs = record.last_heartbeat_unix_secs.max(now_unix_secs);
        Ok(record.summary())
    }

    pub(crate) fn record_heartbeat(
        &mut self,
        bearer_token: &str,
        now_unix_secs: u64,
        config: &AuthConfig,
    ) -> Result<PcSessionSummary, AuthError> {
        let record = self.lookup_active_mut(bearer_token, now_unix_secs, config)?;
        record.last_heartbeat_unix_secs = record.last_heartbeat_unix_secs.max(now_unix_secs);
        Ok(record.summary())
    }

    pub(crate) fn mark_ws_disconnected(
        &mut self,
        bearer_token: &str,
        now_unix_secs: u64,
        config: &AuthConfig,
    ) -> Result<PcSessionSummary, AuthError> {
        let record = self.lookup_active_mut(bearer_token, now_unix_secs, config)?;
        record.ws_connected = false;
        if record.disconnected_since_unix_secs.is_none() {
            record.disconnected_since_unix_secs = Some(now_unix_secs);
        }
        Ok(record.summary())
    }

    pub(crate) fn sweep_expired(
        &mut self,
        now_unix_secs: u64,
        config: &AuthConfig,
    ) -> Vec<SessionId> {
        let mut expired: Vec<(SessionId, TokenDigest)> = self
            .sessions_by_id
            .values()
            .filter(|record| record.is_expired(now_unix_secs, config))
            .map(|record| (record.session_id.clone(), record.token_digest))
            .collect();
        expired.sort_by(|left, right| left.0.as_str().cmp(right.0.as_str()));

        let mut removed = Vec::with_capacity(expired.len());
        for (session_id, token_digest) in expired {
            self.sessions_by_id.remove(&session_id);
            self.session_id_by_token.remove(&token_digest);
            removed.push(session_id);
        }
        removed
    }

    pub(crate) fn list_active_sessions(
        &self,
        now_unix_secs: u64,
        config: &AuthConfig,
    ) -> Vec<PcSessionSummary> {
        let mut active: Vec<PcSessionSummary> = self
            .sessions_by_id
            .values()
            .filter(|record| !record.is_expired(now_unix_secs, config))
            .map(SessionRecord::summary)
            .collect();
        active.sort_by(|left, right| {
            left.created_at_unix_secs
                .cmp(&right.created_at_unix_secs)
                .then_with(|| left.session_id.as_str().cmp(right.session_id.as_str()))
        });
        active
    }

    pub(crate) fn tracked_session_ids(&self) -> Vec<SessionId> {
        let mut ids: Vec<SessionId> = self.sessions_by_id.keys().cloned().collect();
        ids.sort_by(|left, right| left.as_str().cmp(right.as_str()));
        ids
    }

    pub(crate) fn revoke_session(&mut self, session_id: &SessionId) -> bool {
        let Some(record) = self.sessions_by_id.remove(session_id) else {
            return false;
        };
        self.session_id_by_token.remove(&record.token_digest);
        true
    }

    pub(crate) fn revoke_all_sessions(&mut self) -> Vec<SessionId> {
        let mut revoked: Vec<SessionId> = self.sessions_by_id.keys().cloned().collect();
        revoked.sort_by(|left, right| left.as_str().cmp(right.as_str()));
        self.sessions_by_id.clear();
        self.session_id_by_token.clear();
        revoked
    }

    pub(crate) fn revoke_sessions_by_transport(
        &mut self,
        mode: TransportSecurityMode,
    ) -> Vec<SessionId> {
        let mut targets: Vec<(SessionId, TokenDigest)> = self
            .sessions_by_id
            .values()
            .filter(|record| record.transport_mode == mode)
            .map(|record| (record.session_id.clone(), record.token_digest))
            .collect();
        targets.sort_by(|left, right| left.0.as_str().cmp(right.0.as_str()));

        let mut revoked = Vec::with_capacity(targets.len());
        for (session_id, token_digest) in targets {
            self.sessions_by_id.remove(&session_id);
            self.session_id_by_token.remove(&token_digest);
            revoked.push(session_id);
        }
        revoked
    }

    fn lookup_active_mut(
        &mut self,
        bearer_token: &str,
        now_unix_secs: u64,
        config: &AuthConfig,
    ) -> Result<&mut SessionRecord, AuthError> {
        let token_digest = digest_bearer_token(bearer_token);
        let Some(session_id) = self.session_id_by_token.get(&token_digest).cloned() else {
            return Err(AuthError::UnauthorizedSession);
        };
        let Some(record) = self.sessions_by_id.get_mut(&session_id) else {
            return Err(AuthError::UnauthorizedSession);
        };
        if record.is_expired(now_unix_secs, config) {
            return Err(AuthError::UnauthorizedSession);
        }
        Ok(record)
    }
}
