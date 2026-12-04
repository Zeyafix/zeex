use std::collections::HashMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use zeex_core::TransportSecurityMode;

use super::crypto::{
    TokenDigest, digest_claim_secret, digest_verification_nonce, generate_random_hex,
};
use super::session::{IssuedPcSession, SessionRegistry};
use super::{AuthConfig, AuthError, validate_label};

pub const DEFAULT_QR_CHALLENGE_TTL_SECS: u64 = 120;
pub const DEFAULT_MAX_PENDING_QR_CHALLENGES: usize = 32;

const QR_PAYLOAD_VERSION: u8 = 1;
const QR_PAYLOAD_PREFIX: &str = "zeex-pair://v1?";
const CHALLENGE_ID_ENTROPY_BYTES: usize = 16;
const CLAIM_SECRET_ENTROPY_BYTES: usize = 32;
const VERIFICATION_NONCE_ENTROPY_BYTES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QrPairingPayload {
    pub version: u8,
    pub challenge_id: String,
    pub verification_nonce: String,
}

impl QrPairingPayload {
    #[must_use]
    pub fn encode(&self) -> String {
        format!(
            "{QR_PAYLOAD_PREFIX}challenge={}&nonce={}",
            self.challenge_id, self.verification_nonce
        )
    }

    pub fn parse(raw: &str) -> Result<Self, AuthError> {
        let Some(query) = raw.strip_prefix(QR_PAYLOAD_PREFIX) else {
            return Err(AuthError::InvalidInput {
                field: String::from("qrPayload"),
                reason: String::from("unsupported QR pairing payload prefix"),
            });
        };

        let mut challenge_id: Option<&str> = None;
        let mut verification_nonce: Option<&str> = None;
        for part in query.split('&') {
            let Some((key, value)) = part.split_once('=') else {
                return Err(AuthError::InvalidInput {
                    field: String::from("qrPayload"),
                    reason: String::from("malformed QR pairing query parameter"),
                });
            };
            if !is_safe_token_component(value) {
                return Err(AuthError::InvalidInput {
                    field: String::from("qrPayload"),
                    reason: String::from("invalid characters in QR pairing parameter"),
                });
            }
            match key {
                "challenge" if challenge_id.is_none() => challenge_id = Some(value),
                "nonce" if verification_nonce.is_none() => verification_nonce = Some(value),
                _ => {
                    return Err(AuthError::InvalidInput {
                        field: String::from("qrPayload"),
                        reason: String::from("unexpected or duplicate QR pairing parameter"),
                    });
                }
            }
        }

        let (Some(challenge_id), Some(verification_nonce)) = (challenge_id, verification_nonce)
        else {
            return Err(AuthError::InvalidInput {
                field: String::from("qrPayload"),
                reason: String::from("missing challenge or nonce in QR pairing payload"),
            });
        };

        Ok(Self {
            version: QR_PAYLOAD_VERSION,
            challenge_id: challenge_id.to_owned(),
            verification_nonce: verification_nonce.to_owned(),
        })
    }
}

fn is_safe_token_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QrChallengeStatus {
    Pending,
    Approved,
    Rejected,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QrChallengeCreated {
    pub challenge_id: String,
    pub claim_secret: String,
    pub qr_payload: String,
    pub expires_at_unix_secs: u64,
}

impl fmt::Debug for QrChallengeCreated {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QrChallengeCreated")
            .field("challenge_id", &self.challenge_id)
            .field("claim_secret", &"[REDACTED]")
            .field("qr_payload", &self.qr_payload)
            .field("expires_at_unix_secs", &self.expires_at_unix_secs)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QrChallengeDetails {
    pub challenge_id: String,
    pub client_label: String,
    pub transport_mode: TransportSecurityMode,
    pub expires_at_unix_secs: u64,
    pub status: QrChallengeStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum QrClaimOutcome {
    Pending,
    Rejected,
    Expired,
    Approved(IssuedPcSession),
}

#[derive(Debug, Clone)]
struct QrChallengeRecord {
    challenge_id: String,
    claim_secret_digest: TokenDigest,
    verification_nonce_digest: TokenDigest,
    client_label: String,
    transport_mode: TransportSecurityMode,
    expires_at_unix_secs: u64,
    status: QrChallengeStatus,
}

impl QrChallengeRecord {
    const fn is_expired(&self, now_unix_secs: u64) -> bool {
        now_unix_secs >= self.expires_at_unix_secs
    }
}

#[derive(Debug, Default)]
pub(crate) struct QrChallengeStore {
    challenges: HashMap<String, QrChallengeRecord>,
}

impl QrChallengeStore {
    pub(crate) fn create_challenge(
        &mut self,
        client_label: &str,
        transport_mode: TransportSecurityMode,
        now_unix_secs: u64,
        config: &AuthConfig,
    ) -> Result<QrChallengeCreated, AuthError> {
        let normalized_label = validate_label("clientLabel", client_label)?;
        self.evict_expired(now_unix_secs);

        if self.challenges.len() >= config.max_pending_qr_challenges {
            return Err(AuthError::TooManyPendingChallenges {
                limit: config.max_pending_qr_challenges,
            });
        }

        let challenge_id = loop {
            let candidate = format!("qr-{}", generate_random_hex(CHALLENGE_ID_ENTROPY_BYTES)?);
            if !self.challenges.contains_key(&candidate) {
                break candidate;
            }
        };
        let claim_secret = format!(
            "zx_clm_{}",
            generate_random_hex(CLAIM_SECRET_ENTROPY_BYTES)?
        );
        let verification_nonce = generate_random_hex(VERIFICATION_NONCE_ENTROPY_BYTES)?;
        let expires_at_unix_secs = now_unix_secs.saturating_add(config.qr_challenge_ttl_secs);

        let payload = QrPairingPayload {
            version: QR_PAYLOAD_VERSION,
            challenge_id: challenge_id.clone(),
            verification_nonce: verification_nonce.clone(),
        };
        let qr_payload = payload.encode();

        let record = QrChallengeRecord {
            challenge_id: challenge_id.clone(),
            claim_secret_digest: digest_claim_secret(&claim_secret),
            verification_nonce_digest: digest_verification_nonce(&verification_nonce),
            client_label: normalized_label,
            transport_mode,
            expires_at_unix_secs,
            status: QrChallengeStatus::Pending,
        };
        self.challenges.insert(challenge_id.clone(), record);

        Ok(QrChallengeCreated {
            challenge_id,
            claim_secret,
            qr_payload,
            expires_at_unix_secs,
        })
    }

    pub(crate) fn inspect_challenge(
        &self,
        challenge_id: &str,
        verification_nonce: &str,
        now_unix_secs: u64,
    ) -> Result<QrChallengeDetails, AuthError> {
        let Some(record) = self.challenges.get(challenge_id) else {
            return Err(AuthError::ChallengeNotFound);
        };
        let submitted_nonce = digest_verification_nonce(verification_nonce);
        if record.verification_nonce_digest != submitted_nonce {
            return Err(AuthError::ChallengeVerificationFailed);
        }
        if record.is_expired(now_unix_secs) {
            return Err(AuthError::ChallengeExpired);
        }
        Ok(QrChallengeDetails {
            challenge_id: record.challenge_id.clone(),
            client_label: record.client_label.clone(),
            transport_mode: record.transport_mode,
            expires_at_unix_secs: record.expires_at_unix_secs,
            status: record.status,
        })
    }

    pub(crate) fn approve_challenge(
        &mut self,
        challenge_id: &str,
        verification_nonce: &str,
        now_unix_secs: u64,
    ) -> Result<(), AuthError> {
        let _ = self.approve_challenge_with_label(
            challenge_id,
            verification_nonce,
            None,
            now_unix_secs,
        )?;
        Ok(())
    }

    pub(crate) fn approve_challenge_with_label(
        &mut self,
        challenge_id: &str,
        verification_nonce: &str,
        client_label_override: Option<&str>,
        now_unix_secs: u64,
    ) -> Result<QrChallengeDetails, AuthError> {
        let normalized_override = match client_label_override {
            Some(label) => Some(validate_label("clientLabel", label)?),
            None => None,
        };
        let Some(record) = self.challenges.get_mut(challenge_id) else {
            return Err(AuthError::ChallengeNotFound);
        };
        let submitted_nonce = digest_verification_nonce(verification_nonce);
        if record.verification_nonce_digest != submitted_nonce {
            return Err(AuthError::ChallengeVerificationFailed);
        }
        if record.is_expired(now_unix_secs) {
            return Err(AuthError::ChallengeExpired);
        }
        if record.status != QrChallengeStatus::Pending {
            return Err(AuthError::ChallengeAlreadyFinalized);
        }
        if let Some(override_label) = normalized_override {
            record.client_label = override_label;
        }
        record.status = QrChallengeStatus::Approved;
        Ok(QrChallengeDetails {
            challenge_id: record.challenge_id.clone(),
            client_label: record.client_label.clone(),
            transport_mode: record.transport_mode,
            expires_at_unix_secs: record.expires_at_unix_secs,
            status: record.status,
        })
    }

    pub(crate) fn reject_challenge(&mut self, challenge_id: &str) -> Result<(), AuthError> {
        let Some(record) = self.challenges.get_mut(challenge_id) else {
            return Err(AuthError::ChallengeNotFound);
        };
        if record.status == QrChallengeStatus::Rejected {
            return Err(AuthError::ChallengeAlreadyFinalized);
        }
        record.status = QrChallengeStatus::Rejected;
        Ok(())
    }

    pub(crate) fn claim_challenge(
        &mut self,
        challenge_id: &str,
        claim_secret: &str,
        now_unix_secs: u64,
        config: &AuthConfig,
        sessions: &mut SessionRegistry,
    ) -> Result<QrClaimOutcome, AuthError> {
        let Some(record) = self.challenges.get(challenge_id) else {
            return Err(AuthError::ChallengeNotFound);
        };
        let submitted_secret = digest_claim_secret(claim_secret);
        if record.claim_secret_digest != submitted_secret {
            return Err(AuthError::InvalidClaimSecret);
        }
        if record.is_expired(now_unix_secs) {
            self.challenges.remove(challenge_id);
            return Ok(QrClaimOutcome::Expired);
        }

        match record.status {
            QrChallengeStatus::Pending => Ok(QrClaimOutcome::Pending),
            QrChallengeStatus::Rejected => {
                self.challenges.remove(challenge_id);
                Ok(QrClaimOutcome::Rejected)
            }
            QrChallengeStatus::Approved => {
                let client_label = record.client_label.clone();
                let transport_mode = record.transport_mode;
                let issued =
                    sessions.issue_session(&client_label, transport_mode, now_unix_secs, config)?;
                self.challenges.remove(challenge_id);
                Ok(QrClaimOutcome::Approved(issued))
            }
        }
    }

    pub(crate) fn pending_count(&self, now_unix_secs: u64) -> usize {
        self.challenges
            .values()
            .filter(|record| !record.is_expired(now_unix_secs))
            .count()
    }

    pub(crate) fn revoke_by_transport(&mut self, mode: TransportSecurityMode) {
        self.challenges
            .retain(|_, record| record.transport_mode != mode);
    }

    fn evict_expired(&mut self, now_unix_secs: u64) {
        self.challenges
            .retain(|_, record| !record.is_expired(now_unix_secs));
    }
}
