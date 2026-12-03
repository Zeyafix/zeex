use std::collections::{HashMap, VecDeque};
use std::fmt;

use serde::{Deserialize, Serialize};

use super::crypto::{TokenDigest, digest_pairing_code, generate_eight_digit_code};
use super::{AuthConfig, AuthError};

pub const DEFAULT_PAIRING_CODE_TTL_SECS: u64 = 120;
pub const DEFAULT_PAIRING_CODE_DIGITS: usize = 8;
pub const DEFAULT_RATE_LIMIT_MAX_FAILURES: usize = 5;
pub const DEFAULT_RATE_LIMIT_WINDOW_SECS: u64 = 300;
pub const DEFAULT_MAX_RATE_LIMIT_CLIENTS: usize = 128;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingCodeIssued {
    pub code: String,
    pub created_at_unix_secs: u64,
    pub expires_at_unix_secs: u64,
}

impl fmt::Debug for PairingCodeIssued {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PairingCodeIssued")
            .field("code", &"[REDACTED]")
            .field("created_at_unix_secs", &self.created_at_unix_secs)
            .field("expires_at_unix_secs", &self.expires_at_unix_secs)
            .finish()
    }
}

#[derive(Debug, Clone)]
struct ActivePairingCode {
    code_digest: TokenDigest,
    expires_at_unix_secs: u64,
}

impl ActivePairingCode {
    const fn is_expired(&self, now_unix_secs: u64) -> bool {
        now_unix_secs >= self.expires_at_unix_secs
    }
}

#[derive(Debug, Default)]
pub(crate) struct PairingCodeStore {
    active_code: Option<ActivePairingCode>,
    global_failures: VecDeque<u64>,
    client_failures: HashMap<String, VecDeque<u64>>,
}

impl PairingCodeStore {
    pub(crate) fn generate_code(
        &mut self,
        now_unix_secs: u64,
        config: &AuthConfig,
    ) -> Result<PairingCodeIssued, AuthError> {
        let code = generate_eight_digit_code()?;
        let expires_at_unix_secs = now_unix_secs.saturating_add(config.pairing_code_ttl_secs);
        self.active_code = Some(ActivePairingCode {
            code_digest: digest_pairing_code(&code),
            expires_at_unix_secs,
        });
        Ok(PairingCodeIssued {
            code,
            created_at_unix_secs: now_unix_secs,
            expires_at_unix_secs,
        })
    }

    pub(crate) fn clear_code(&mut self) -> bool {
        self.active_code.take().is_some()
    }

    pub(crate) fn has_active_code(&self, now_unix_secs: u64) -> bool {
        self.active_code
            .as_ref()
            .is_some_and(|code| !code.is_expired(now_unix_secs))
    }

    pub(crate) fn prune_rate_limits(&mut self, now_unix_secs: u64, config: &AuthConfig) {
        prune_window(
            &mut self.global_failures,
            now_unix_secs,
            config.rate_limit_window_secs,
        );
        self.client_failures.retain(|_, attempts| {
            prune_window(attempts, now_unix_secs, config.rate_limit_window_secs);
            !attempts.is_empty()
        });
    }

    pub(crate) fn verify_exchange(
        &mut self,
        normalized_client_key: &str,
        submitted_code: &str,
        now_unix_secs: u64,
        config: &AuthConfig,
    ) -> Result<(), AuthError> {
        self.prune_rate_limits(now_unix_secs, config);
        if let Some(retry_after_secs) =
            self.check_rate_limited(normalized_client_key, now_unix_secs, config)
        {
            return Err(AuthError::RateLimited { retry_after_secs });
        }

        let submitted_digest = digest_pairing_code(submitted_code);
        let (expected_digest, code_is_live) = match &self.active_code {
            Some(active) if !active.is_expired(now_unix_secs) => (active.code_digest, true),
            _ => (TokenDigest::zero(), false),
        };
        let digest_matches = expected_digest == submitted_digest;

        if !(code_is_live && digest_matches) {
            if self
                .active_code
                .as_ref()
                .is_some_and(|active| active.is_expired(now_unix_secs))
            {
                self.active_code = None;
            }
            self.record_failure(normalized_client_key, now_unix_secs, config);
            return Err(AuthError::InvalidPairingCode);
        }

        Ok(())
    }

    pub(crate) fn consume_after_exchange(&mut self, normalized_client_key: &str) {
        self.active_code = None;
        self.client_failures.remove(normalized_client_key);
    }

    fn check_rate_limited(
        &self,
        client_key: &str,
        now_unix_secs: u64,
        config: &AuthConfig,
    ) -> Option<u64> {
        let global_retry = compute_retry_after(
            &self.global_failures,
            now_unix_secs,
            config.rate_limit_global_max_failures,
            config.rate_limit_window_secs,
        );
        let client_retry = self.client_failures.get(client_key).and_then(|attempts| {
            compute_retry_after(
                attempts,
                now_unix_secs,
                config.rate_limit_max_failures,
                config.rate_limit_window_secs,
            )
        });
        match (global_retry, client_retry) {
            (Some(left), Some(right)) => Some(left.max(right)),
            (Some(value), None) | (None, Some(value)) => Some(value),
            (None, None) => None,
        }
    }

    fn record_failure(&mut self, client_key: &str, now_unix_secs: u64, config: &AuthConfig) {
        self.global_failures.push_back(now_unix_secs);

        if !self.client_failures.contains_key(client_key)
            && self.client_failures.len() >= config.max_rate_limit_clients
            && let Some(oldest_key) = self
                .client_failures
                .iter()
                .min_by_key(|(_, attempts)| attempts.back().copied().unwrap_or(0))
                .map(|(key, _)| key.clone())
        {
            self.client_failures.remove(&oldest_key);
        }

        self.client_failures
            .entry(client_key.to_owned())
            .or_default()
            .push_back(now_unix_secs);
    }
}

fn prune_window(attempts: &mut VecDeque<u64>, now_unix_secs: u64, window_secs: u64) {
    attempts.retain(|&timestamp| now_unix_secs < timestamp.saturating_add(window_secs));
}

fn compute_retry_after(
    attempts: &VecDeque<u64>,
    now_unix_secs: u64,
    max_failures: usize,
    window_secs: u64,
) -> Option<u64> {
    if attempts.len() < max_failures {
        return None;
    }
    let mut sorted: Vec<u64> = attempts.iter().copied().collect();
    sorted.sort_unstable();
    let release_index = sorted.len().saturating_sub(max_failures);
    let blocking_timestamp = sorted.get(release_index).copied().unwrap_or(now_unix_secs);
    let retry_after = blocking_timestamp
        .saturating_add(window_secs)
        .saturating_sub(now_unix_secs)
        .max(1);
    Some(retry_after)
}
