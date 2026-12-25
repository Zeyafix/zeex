use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};
use zeex_core::{PendingPcPairingInfo, TransportSecurityMode};
use zeex_protocol::{
    PairingChallengeCreated, PairingChallengeKind, PairingChallengeRevealed, PairingClaimOutcome,
    compute_sas_client_commit, derive_sas_verification_code, encode_hex_lower, parse_cert_sha256,
    parse_hex_fixed, parse_nonce_128,
};

use super::crypto::{
    TokenDigest, constant_time_eq, digest_claim_secret, digest_verification_nonce,
    fill_random_bytes, generate_random_hex,
};
use super::session::SessionRegistry;
use super::{AuthConfig, AuthError, validate_label};

pub const DEFAULT_PAIRING_CHALLENGE_TTL_SECS: u64 = 120;
pub const DEFAULT_MAX_PENDING_CHALLENGES: usize = 32;
pub const DEFAULT_MAX_PENDING_CHALLENGES_PER_CLIENT: usize = 4;
pub const DEFAULT_PAIRING_REQUEST_MAX_PER_WINDOW: usize = 12;
pub const DEFAULT_PAIRING_GLOBAL_REQUEST_MAX_PER_WINDOW: usize = 36;
pub const DEFAULT_PAIRING_REQUEST_WINDOW_SECS: u64 = 60;
pub const DEFAULT_RATE_LIMIT_MAX_FAILURES: usize = 5;
pub const DEFAULT_RATE_LIMIT_WINDOW_SECS: u64 = 300;
pub const DEFAULT_MAX_RATE_LIMIT_CLIENTS: usize = 128;

const CHALLENGE_ID_ENTROPY_BYTES: usize = 16;
const CLAIM_SECRET_ENTROPY_BYTES: usize = 32;
const VERIFICATION_NONCE_ENTROPY_BYTES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingChallengeStatus {
    AwaitingReveal,
    PendingApproval,
    Approved,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingChallengeDetails {
    pub challenge_id: String,
    pub kind: PairingChallengeKind,
    pub client_label: String,
    pub transport_mode: TransportSecurityMode,
    pub verification_code: Option<String>,
    pub created_at_unix_secs: u64,
    pub expires_at_unix_secs: u64,
    pub status: PairingChallengeStatus,
}

#[derive(Debug, Clone)]
struct PairingChallengeRecord {
    challenge_id: String,
    kind: PairingChallengeKind,
    client_key: String,
    claim_secret_digest: TokenDigest,
    verification_nonce_digest: Option<TokenDigest>,
    client_commit: Option<[u8; 32]>,
    server_nonce: Option<[u8; 16]>,
    expected_cert_sha256: Option<[u8; 32]>,
    verification_code: Option<String>,
    client_label: String,
    transport_mode: TransportSecurityMode,
    created_at_unix_secs: u64,
    expires_at_unix_secs: u64,
    status: PairingChallengeStatus,
}

impl PairingChallengeRecord {
    const fn is_expired(&self, now_unix_secs: u64) -> bool {
        now_unix_secs >= self.expires_at_unix_secs
    }

    fn details(&self) -> PairingChallengeDetails {
        PairingChallengeDetails {
            challenge_id: self.challenge_id.clone(),
            kind: self.kind,
            client_label: self.client_label.clone(),
            transport_mode: self.transport_mode,
            verification_code: self.verification_code.clone(),
            created_at_unix_secs: self.created_at_unix_secs,
            expires_at_unix_secs: self.expires_at_unix_secs,
            status: self.status,
        }
    }
}

#[derive(Debug, Default)]
struct RateLimitTracker {
    global_events: VecDeque<u64>,
    client_events: HashMap<String, VecDeque<u64>>,
}

impl RateLimitTracker {
    fn prune(&mut self, now_unix_secs: u64, window_secs: u64) {
        prune_window(&mut self.global_events, now_unix_secs, window_secs);
        self.client_events.retain(|_, attempts| {
            prune_window(attempts, now_unix_secs, window_secs);
            !attempts.is_empty()
        });
    }

    fn check_limited(
        &self,
        client_key: &str,
        now_unix_secs: u64,
        max_per_client: usize,
        max_global: usize,
        window_secs: u64,
    ) -> Option<u64> {
        let global_retry =
            compute_retry_after(&self.global_events, now_unix_secs, max_global, window_secs);
        let client_retry = self.client_events.get(client_key).and_then(|attempts| {
            compute_retry_after(attempts, now_unix_secs, max_per_client, window_secs)
        });
        match (global_retry, client_retry) {
            (Some(left), Some(right)) => Some(left.max(right)),
            (Some(value), None) | (None, Some(value)) => Some(value),
            (None, None) => None,
        }
    }

    fn record(&mut self, client_key: &str, now_unix_secs: u64, max_clients: usize) {
        self.global_events.push_back(now_unix_secs);
        if !self.client_events.contains_key(client_key)
            && self.client_events.len() >= max_clients
            && let Some(oldest_key) = self
                .client_events
                .iter()
                .min_by_key(|(_, attempts)| attempts.back().copied().unwrap_or(0))
                .map(|(key, _)| key.clone())
        {
            self.client_events.remove(&oldest_key);
        }
        self.client_events
            .entry(client_key.to_owned())
            .or_default()
            .push_back(now_unix_secs);
    }

    fn clear_client(&mut self, client_key: &str) {
        self.client_events.remove(client_key);
    }
}

pub(crate) struct CreateChallengeParams<'a> {
    pub(crate) client_key: &'a str,
    pub(crate) kind: PairingChallengeKind,
    pub(crate) client_label: &'a str,
    pub(crate) transport_mode: TransportSecurityMode,
    pub(crate) client_commit: Option<&'a str>,
    pub(crate) active_leaf_sha256: Option<[u8; 32]>,
    pub(crate) now_unix_secs: u64,
}

#[derive(Debug, Default)]
pub(crate) struct PairingStore {
    challenges: HashMap<String, PairingChallengeRecord>,
    request_limiter: RateLimitTracker,
    failure_limiter: RateLimitTracker,
}

impl PairingStore {
    pub(crate) fn clear_challenges(&mut self) {
        self.challenges.clear();
    }

    pub(crate) fn prune(&mut self, now_unix_secs: u64, config: &AuthConfig) {
        self.evict_expired(now_unix_secs);
        self.request_limiter
            .prune(now_unix_secs, config.pairing_request_window_secs);
        self.failure_limiter
            .prune(now_unix_secs, config.rate_limit_window_secs);
    }

    fn ensure_creation_allowed(
        &self,
        normalized_client_key: &str,
        now_unix_secs: u64,
        config: &AuthConfig,
    ) -> Result<(), AuthError> {
        if let Some(retry_after_secs) = self.failure_limiter.check_limited(
            normalized_client_key,
            now_unix_secs,
            config.rate_limit_max_failures,
            config.rate_limit_global_max_failures,
            config.rate_limit_window_secs,
        ) {
            return Err(AuthError::RateLimited { retry_after_secs });
        }
        if let Some(retry_after_secs) = self.request_limiter.check_limited(
            normalized_client_key,
            now_unix_secs,
            config.pairing_request_max_per_window,
            config.pairing_global_request_max_per_window,
            config.pairing_request_window_secs,
        ) {
            return Err(AuthError::RateLimited { retry_after_secs });
        }

        let client_pending = self
            .challenges
            .values()
            .filter(|record| {
                record.client_key == normalized_client_key
                    && !record.is_expired(now_unix_secs)
                    && matches!(
                        record.status,
                        PairingChallengeStatus::AwaitingReveal
                            | PairingChallengeStatus::PendingApproval
                    )
            })
            .count();
        if client_pending >= config.max_pending_challenges_per_client {
            return Err(AuthError::TooManyPendingChallenges {
                limit: config.max_pending_challenges_per_client,
            });
        }
        if self.challenges.len() >= config.max_pending_challenges {
            return Err(AuthError::TooManyPendingChallenges {
                limit: config.max_pending_challenges,
            });
        }
        Ok(())
    }

    pub(crate) fn create_challenge(
        &mut self,
        params: &CreateChallengeParams<'_>,
        config: &AuthConfig,
    ) -> Result<PairingChallengeCreated, AuthError> {
        let normalized_client_key = validate_label("clientKey", params.client_key)?;
        let normalized_label = validate_label("clientLabel", params.client_label)?;
        self.prune(params.now_unix_secs, config);
        self.ensure_creation_allowed(&normalized_client_key, params.now_unix_secs, config)?;

        let expected_cert_sha256 = match params.transport_mode {
            TransportSecurityMode::Tls => {
                let Some(leaf) = params.active_leaf_sha256 else {
                    return Err(AuthError::InvalidInput {
                        field: String::from("transportMode"),
                        reason: String::from("active TLS leaf certificate is unavailable"),
                    });
                };
                Some(leaf)
            }
            TransportSecurityMode::HttpTrustedNetwork => None,
        };

        let (verification_nonce, verification_nonce_digest, client_commit, server_nonce, status) =
            prepare_challenge_material(params.kind, params.transport_mode, params.client_commit)?;

        let prefix = match params.kind {
            PairingChallengeKind::Qr => "qr",
            PairingChallengeKind::Manual => "pair",
        };
        let challenge_id = loop {
            let candidate = format!(
                "{prefix}-{}",
                generate_random_hex(CHALLENGE_ID_ENTROPY_BYTES)?
            );
            if !self.challenges.contains_key(&candidate) {
                break candidate;
            }
        };
        let claim_secret = format!(
            "zx_clm_{}",
            generate_random_hex(CLAIM_SECRET_ENTROPY_BYTES)?
        );
        let expires_at_unix_secs = params
            .now_unix_secs
            .saturating_add(config.pairing_challenge_ttl_secs);

        self.request_limiter.record(
            &normalized_client_key,
            params.now_unix_secs,
            config.max_rate_limit_clients,
        );

        let record = PairingChallengeRecord {
            challenge_id: challenge_id.clone(),
            kind: params.kind,
            client_key: normalized_client_key,
            claim_secret_digest: digest_claim_secret(&claim_secret),
            verification_nonce_digest,
            client_commit,
            server_nonce,
            expected_cert_sha256,
            verification_code: None,
            client_label: normalized_label,
            transport_mode: params.transport_mode,
            created_at_unix_secs: params.now_unix_secs,
            expires_at_unix_secs,
            status,
        };
        self.challenges.insert(challenge_id.clone(), record);

        Ok(PairingChallengeCreated {
            challenge_id,
            claim_secret,
            verification_nonce,
            server_nonce: server_nonce.map(|bytes| encode_hex_lower(&bytes)),
            expires_at_unix_secs,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn reveal_manual_challenge(
        &mut self,
        client_key: &str,
        challenge_id: &str,
        claim_secret: &str,
        client_nonce_hex: &str,
        active_leaf_sha256: Option<[u8; 32]>,
        now_unix_secs: u64,
        config: &AuthConfig,
    ) -> Result<PairingChallengeRevealed, AuthError> {
        let normalized_client_key = validate_label("clientKey", client_key)?;
        self.failure_limiter
            .prune(now_unix_secs, config.rate_limit_window_secs);
        if let Some(retry_after_secs) = self.failure_limiter.check_limited(
            &normalized_client_key,
            now_unix_secs,
            config.rate_limit_max_failures,
            config.rate_limit_global_max_failures,
            config.rate_limit_window_secs,
        ) {
            return Err(AuthError::RateLimited { retry_after_secs });
        }

        let Some(record) = self.challenges.get(challenge_id) else {
            self.failure_limiter.record(
                &normalized_client_key,
                now_unix_secs,
                config.max_rate_limit_clients,
            );
            return Err(AuthError::ChallengeNotFound);
        };
        if record.claim_secret_digest != digest_claim_secret(claim_secret) {
            self.failure_limiter.record(
                &normalized_client_key,
                now_unix_secs,
                config.max_rate_limit_clients,
            );
            return Err(AuthError::InvalidClaimSecret);
        }
        if record.is_expired(now_unix_secs) {
            self.challenges.remove(challenge_id);
            return Err(AuthError::ChallengeExpired);
        }
        if record.kind != PairingChallengeKind::Manual
            || record.transport_mode != TransportSecurityMode::Tls
        {
            return Err(AuthError::InvalidInput {
                field: String::from("challengeId"),
                reason: String::from("reveal applies only to manual HTTPS pairing challenges"),
            });
        }
        if record.status != PairingChallengeStatus::AwaitingReveal {
            return Err(AuthError::ChallengeAlreadyFinalized);
        }

        let client_nonce = parse_nonce_128("clientNonce", client_nonce_hex).map_err(|error| {
            AuthError::InvalidInput {
                field: error.field.to_owned(),
                reason: error.reason,
            }
        })?;
        let (Some(expected_commit), Some(server_nonce), Some(expected_cert)) = (
            record.client_commit,
            record.server_nonce,
            record.expected_cert_sha256,
        ) else {
            return Err(AuthError::ChallengeVerificationFailed);
        };
        if active_leaf_sha256
            .is_none_or(|current_leaf| !constant_time_eq(&current_leaf, &expected_cert))
        {
            self.challenges.remove(challenge_id);
            return Err(AuthError::CertificateMismatch);
        }

        let recomputed_commit = compute_sas_client_commit(&client_nonce, &expected_cert);
        if !constant_time_eq(&recomputed_commit, &expected_commit) {
            self.challenges.remove(challenge_id);
            self.failure_limiter.record(
                &normalized_client_key,
                now_unix_secs,
                config.max_rate_limit_clients,
            );
            return Err(AuthError::CertificateCommitmentMismatch);
        }

        let verification_code = derive_sas_verification_code(
            challenge_id,
            &client_nonce,
            &server_nonce,
            &expected_cert,
        );
        let expires_at_unix_secs = record.expires_at_unix_secs;
        if let Some(entry) = self.challenges.get_mut(challenge_id) {
            entry.verification_code = Some(verification_code);
            entry.status = PairingChallengeStatus::PendingApproval;
        }
        Ok(PairingChallengeRevealed {
            challenge_id: challenge_id.to_owned(),
            expires_at_unix_secs,
        })
    }

    #[must_use]
    pub(crate) fn list_pending_manual_challenges(
        &self,
        now_unix_secs: u64,
    ) -> Vec<PendingPcPairingInfo> {
        let mut items: Vec<PendingPcPairingInfo> = self
            .challenges
            .values()
            .filter(|record| {
                record.kind == PairingChallengeKind::Manual
                    && record.status == PairingChallengeStatus::PendingApproval
                    && !record.is_expired(now_unix_secs)
            })
            .map(|record| PendingPcPairingInfo {
                challenge_id: record.challenge_id.clone(),
                client_label: record.client_label.clone(),
                transport_mode: record.transport_mode,
                verification_code: record.verification_code.clone(),
                created_at_unix_secs: record.created_at_unix_secs,
                expires_at_unix_secs: record.expires_at_unix_secs,
            })
            .collect();
        items.sort_by(|left, right| {
            left.created_at_unix_secs
                .cmp(&right.created_at_unix_secs)
                .then_with(|| left.challenge_id.cmp(&right.challenge_id))
        });
        items
    }

    pub(crate) fn inspect_qr_challenge(
        &self,
        challenge_id: &str,
        verification_nonce: &str,
        observed_cert_sha256: Option<&str>,
        active_leaf_sha256: Option<[u8; 32]>,
        now_unix_secs: u64,
    ) -> Result<PairingChallengeDetails, AuthError> {
        let Some(record) = self.challenges.get(challenge_id) else {
            return Err(AuthError::ChallengeNotFound);
        };
        if record.kind != PairingChallengeKind::Qr {
            return Err(AuthError::ChallengeVerificationFailed);
        }
        let Some(expected_nonce) = record.verification_nonce_digest else {
            return Err(AuthError::ChallengeVerificationFailed);
        };
        if expected_nonce != digest_verification_nonce(verification_nonce) {
            return Err(AuthError::ChallengeVerificationFailed);
        }
        if record.is_expired(now_unix_secs) {
            return Err(AuthError::ChallengeExpired);
        }
        verify_qr_certificate(record, observed_cert_sha256, active_leaf_sha256)?;
        Ok(record.details())
    }

    pub(crate) fn approve_challenge(
        &mut self,
        challenge_id: &str,
        verification_nonce: Option<&str>,
        observed_cert_sha256: Option<&str>,
        client_label_override: Option<&str>,
        active_leaf_sha256: Option<[u8; 32]>,
        now_unix_secs: u64,
    ) -> Result<PairingChallengeDetails, AuthError> {
        let normalized_override = match client_label_override {
            Some(label) => Some(validate_label("clientLabel", label)?),
            None => None,
        };
        let Some(record) = self.challenges.get_mut(challenge_id) else {
            return Err(AuthError::ChallengeNotFound);
        };
        if record.is_expired(now_unix_secs) {
            return Err(AuthError::ChallengeExpired);
        }
        if record.status != PairingChallengeStatus::PendingApproval {
            return Err(AuthError::ChallengeAlreadyFinalized);
        }

        match record.kind {
            PairingChallengeKind::Qr => {
                let (Some(expected_nonce), Some(submitted_nonce)) =
                    (record.verification_nonce_digest, verification_nonce)
                else {
                    return Err(AuthError::ChallengeVerificationFailed);
                };
                if expected_nonce != digest_verification_nonce(submitted_nonce) {
                    return Err(AuthError::ChallengeVerificationFailed);
                }
                if let Err(error) =
                    verify_qr_certificate(record, observed_cert_sha256, active_leaf_sha256)
                {
                    record.status = PairingChallengeStatus::Rejected;
                    return Err(error);
                }
            }
            PairingChallengeKind::Manual => {
                if record.transport_mode == TransportSecurityMode::Tls {
                    let cert_ok = record
                        .expected_cert_sha256
                        .zip(active_leaf_sha256)
                        .is_some_and(|(expected, current)| constant_time_eq(&expected, &current));
                    if !cert_ok {
                        record.status = PairingChallengeStatus::Rejected;
                        return Err(AuthError::CertificateMismatch);
                    }
                }
            }
        }

        if let Some(override_label) = normalized_override {
            record.client_label = override_label;
        }
        record.status = PairingChallengeStatus::Approved;
        Ok(record.details())
    }

    pub(crate) fn reject_challenge(&mut self, challenge_id: &str) -> Result<(), AuthError> {
        let Some(record) = self.challenges.get_mut(challenge_id) else {
            return Err(AuthError::ChallengeNotFound);
        };
        if record.status == PairingChallengeStatus::Rejected {
            return Err(AuthError::ChallengeAlreadyFinalized);
        }
        record.status = PairingChallengeStatus::Rejected;
        Ok(())
    }

    pub(crate) fn cancel_challenge(
        &mut self,
        client_key: &str,
        challenge_id: &str,
        claim_secret: &str,
        now_unix_secs: u64,
        config: &AuthConfig,
    ) -> Result<bool, AuthError> {
        let normalized_client_key = validate_label("clientKey", client_key)?;
        self.failure_limiter
            .prune(now_unix_secs, config.rate_limit_window_secs);
        if let Some(retry_after_secs) = self.failure_limiter.check_limited(
            &normalized_client_key,
            now_unix_secs,
            config.rate_limit_max_failures,
            config.rate_limit_global_max_failures,
            config.rate_limit_window_secs,
        ) {
            return Err(AuthError::RateLimited { retry_after_secs });
        }
        let Some(record) = self.challenges.get(challenge_id) else {
            return Ok(false);
        };
        if record.claim_secret_digest != digest_claim_secret(claim_secret) {
            self.failure_limiter.record(
                &normalized_client_key,
                now_unix_secs,
                config.max_rate_limit_clients,
            );
            return Err(AuthError::InvalidClaimSecret);
        }
        self.challenges.remove(challenge_id);
        Ok(true)
    }

    pub(crate) fn claim_challenge(
        &mut self,
        client_key: &str,
        challenge_id: &str,
        claim_secret: &str,
        now_unix_secs: u64,
        config: &AuthConfig,
        sessions: &mut SessionRegistry,
    ) -> Result<PairingClaimOutcome, AuthError> {
        let normalized_client_key = validate_label("clientKey", client_key)?;
        self.failure_limiter
            .prune(now_unix_secs, config.rate_limit_window_secs);
        if let Some(retry_after_secs) = self.failure_limiter.check_limited(
            &normalized_client_key,
            now_unix_secs,
            config.rate_limit_max_failures,
            config.rate_limit_global_max_failures,
            config.rate_limit_window_secs,
        ) {
            return Err(AuthError::RateLimited { retry_after_secs });
        }

        let Some(record) = self.challenges.get(challenge_id) else {
            return Err(AuthError::ChallengeNotFound);
        };
        if record.claim_secret_digest != digest_claim_secret(claim_secret) {
            self.failure_limiter.record(
                &normalized_client_key,
                now_unix_secs,
                config.max_rate_limit_clients,
            );
            return Err(AuthError::InvalidClaimSecret);
        }
        if record.is_expired(now_unix_secs) {
            self.challenges.remove(challenge_id);
            return Ok(PairingClaimOutcome::Expired);
        }

        match record.status {
            PairingChallengeStatus::AwaitingReveal | PairingChallengeStatus::PendingApproval => {
                Ok(PairingClaimOutcome::Pending)
            }
            PairingChallengeStatus::Rejected => {
                self.challenges.remove(challenge_id);
                Ok(PairingClaimOutcome::Rejected)
            }
            PairingChallengeStatus::Approved => {
                let client_label = record.client_label.clone();
                let transport_mode = record.transport_mode;
                let issued =
                    sessions.issue_session(&client_label, transport_mode, now_unix_secs, config)?;
                self.challenges.remove(challenge_id);
                self.failure_limiter.clear_client(&normalized_client_key);
                Ok(PairingClaimOutcome::Approved(issued))
            }
        }
    }

    #[must_use]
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

type ChallengeMaterial = (
    Option<String>,
    Option<TokenDigest>,
    Option<[u8; 32]>,
    Option<[u8; 16]>,
    PairingChallengeStatus,
);

fn prepare_challenge_material(
    kind: PairingChallengeKind,
    transport_mode: TransportSecurityMode,
    client_commit: Option<&str>,
) -> Result<ChallengeMaterial, AuthError> {
    match (kind, transport_mode) {
        (PairingChallengeKind::Qr, _) => {
            if client_commit.is_some() {
                return Err(AuthError::InvalidInput {
                    field: String::from("clientCommit"),
                    reason: String::from("QR pairing challenges do not accept clientCommit"),
                });
            }
            let nonce = generate_random_hex(VERIFICATION_NONCE_ENTROPY_BYTES)?;
            let digest = digest_verification_nonce(&nonce);
            Ok((
                Some(nonce),
                Some(digest),
                None,
                None,
                PairingChallengeStatus::PendingApproval,
            ))
        }
        (PairingChallengeKind::Manual, TransportSecurityMode::Tls) => {
            let Some(commit_raw) = client_commit else {
                return Err(AuthError::InvalidInput {
                    field: String::from("clientCommit"),
                    reason: String::from(
                        "manual HTTPS pairing requires a 64-hex SHA-256 clientCommit",
                    ),
                });
            };
            let commit_bytes =
                parse_hex_fixed::<32>("clientCommit", commit_raw).map_err(|error| {
                    AuthError::InvalidInput {
                        field: error.field.to_owned(),
                        reason: error.reason,
                    }
                })?;
            let mut server_nonce = [0_u8; 16];
            fill_random_bytes(&mut server_nonce)?;
            Ok((
                None,
                None,
                Some(commit_bytes),
                Some(server_nonce),
                PairingChallengeStatus::AwaitingReveal,
            ))
        }
        (PairingChallengeKind::Manual, TransportSecurityMode::HttpTrustedNetwork) => {
            if client_commit.is_some() {
                return Err(AuthError::InvalidInput {
                    field: String::from("clientCommit"),
                    reason: String::from("manual Trusted HTTP pairing does not use clientCommit"),
                });
            }
            Ok((
                None,
                None,
                None,
                None,
                PairingChallengeStatus::PendingApproval,
            ))
        }
    }
}

fn verify_qr_certificate(
    record: &PairingChallengeRecord,
    observed_cert_sha256: Option<&str>,
    active_leaf_sha256: Option<[u8; 32]>,
) -> Result<(), AuthError> {
    match record.transport_mode {
        TransportSecurityMode::Tls => {
            let Some(observed_raw) = observed_cert_sha256 else {
                return Err(AuthError::CertificateMismatch);
            };
            let observed =
                parse_cert_sha256(observed_raw).map_err(|_| AuthError::CertificateMismatch)?;
            let expected_ok = record
                .expected_cert_sha256
                .is_some_and(|expected| constant_time_eq(&expected, &observed));
            let active_ok =
                active_leaf_sha256.is_some_and(|current| constant_time_eq(&current, &observed));
            if expected_ok && active_ok {
                Ok(())
            } else {
                Err(AuthError::CertificateMismatch)
            }
        }
        TransportSecurityMode::HttpTrustedNetwork => {
            if observed_cert_sha256.is_some() {
                return Err(AuthError::CertificateMismatch);
            }
            Ok(())
        }
    }
}

fn prune_window(attempts: &mut VecDeque<u64>, now_unix_secs: u64, window_secs: u64) {
    attempts.retain(|&timestamp| now_unix_secs < timestamp.saturating_add(window_secs));
}

fn compute_retry_after(
    attempts: &VecDeque<u64>,
    now_unix_secs: u64,
    max_events: usize,
    window_secs: u64,
) -> Option<u64> {
    if attempts.len() < max_events {
        return None;
    }
    let mut sorted: Vec<u64> = attempts.iter().copied().collect();
    sorted.sort_unstable();
    let release_index = sorted.len().saturating_sub(max_events);
    let blocking_timestamp = sorted.get(release_index).copied().unwrap_or(now_unix_secs);
    let retry_after = blocking_timestamp
        .saturating_add(window_secs)
        .saturating_sub(now_unix_secs)
        .max(1);
    Some(retry_after)
}
