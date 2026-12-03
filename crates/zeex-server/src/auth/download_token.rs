use std::collections::HashMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use zeex_core::SessionId;

use super::crypto::{TokenDigest, digest_download_token, generate_random_hex};
use super::session::SessionRegistry;
use super::{AuthConfig, AuthError};

pub const DEFAULT_DOWNLOAD_TOKEN_TTL_SECS: u64 = 30;
pub const DEFAULT_MAX_DOWNLOAD_TOKENS: usize = 128;

const DOWNLOAD_TOKEN_ENTROPY_BYTES: usize = 32;
const MAX_RELATIVE_PATH_LEN: usize = 4096;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadAuthorization {
    pub session_id: SessionId,
    pub relative_path: String,
    pub is_directory: bool,
}

#[derive(Debug, Clone)]
struct DownloadTokenRecord {
    session_id: SessionId,
    relative_path: String,
    is_directory: bool,
    expires_at_unix_secs: u64,
}

impl DownloadTokenRecord {
    const fn is_expired(&self, now_unix_secs: u64) -> bool {
        now_unix_secs >= self.expires_at_unix_secs
    }
}

#[derive(Debug, Default)]
pub(crate) struct DownloadTokenStore {
    tokens: HashMap<TokenDigest, DownloadTokenRecord>,
}

impl DownloadTokenStore {
    pub(crate) fn issue_token(
        &mut self,
        session_id: SessionId,
        relative_path: &str,
        is_directory: bool,
        now_unix_secs: u64,
        config: &AuthConfig,
        sessions: &SessionRegistry,
    ) -> Result<IssuedDownloadToken, AuthError> {
        validate_download_relative_path(relative_path, is_directory)?;
        self.evict_stale(now_unix_secs, config, sessions);

        if self.tokens.len() >= config.max_download_tokens {
            return Err(AuthError::TooManyDownloadTokens {
                limit: config.max_download_tokens,
            });
        }

        let token = format!(
            "zx_dl_{}",
            generate_random_hex(DOWNLOAD_TOKEN_ENTROPY_BYTES)?
        );
        let token_digest = digest_download_token(&token);
        let expires_at_unix_secs = now_unix_secs.saturating_add(config.download_token_ttl_secs);

        let record = DownloadTokenRecord {
            session_id: session_id.clone(),
            relative_path: relative_path.to_owned(),
            is_directory,
            expires_at_unix_secs,
        };
        self.tokens.insert(token_digest, record);

        Ok(IssuedDownloadToken {
            token,
            session_id,
            relative_path: relative_path.to_owned(),
            is_directory,
            expires_at_unix_secs,
        })
    }

    pub(crate) fn consume_token(
        &mut self,
        download_token: &str,
        expected_relative_path: &str,
        expected_is_directory: bool,
        now_unix_secs: u64,
        config: &AuthConfig,
        sessions: &SessionRegistry,
    ) -> Result<DownloadAuthorization, AuthError> {
        let token_digest = digest_download_token(download_token);
        let Some(record) = self.tokens.get(&token_digest) else {
            return Err(AuthError::InvalidDownloadToken);
        };
        if record.is_expired(now_unix_secs)
            || !sessions.is_session_active(&record.session_id, now_unix_secs, config)
        {
            self.tokens.remove(&token_digest);
            return Err(AuthError::InvalidDownloadToken);
        }
        if record.relative_path != expected_relative_path
            || record.is_directory != expected_is_directory
        {
            return Err(AuthError::DownloadTargetMismatch);
        }

        let Some(consumed) = self.tokens.remove(&token_digest) else {
            return Err(AuthError::InvalidDownloadToken);
        };
        Ok(DownloadAuthorization {
            session_id: consumed.session_id,
            relative_path: consumed.relative_path,
            is_directory: consumed.is_directory,
        })
    }

    pub(crate) fn revoke_for_session(&mut self, session_id: &SessionId) {
        self.tokens
            .retain(|_, record| record.session_id != *session_id);
    }

    pub(crate) fn revoke_for_sessions(&mut self, session_ids: &[SessionId]) {
        if session_ids.is_empty() {
            return;
        }
        self.tokens
            .retain(|_, record| !session_ids.contains(&record.session_id));
    }

    pub(crate) fn revoke_all(&mut self) {
        self.tokens.clear();
    }

    pub(crate) fn evict_stale(
        &mut self,
        now_unix_secs: u64,
        config: &AuthConfig,
        sessions: &SessionRegistry,
    ) {
        self.tokens.retain(|_, record| {
            !record.is_expired(now_unix_secs)
                && sessions.is_session_active(&record.session_id, now_unix_secs, config)
        });
    }

    pub(crate) fn active_count(
        &self,
        now_unix_secs: u64,
        config: &AuthConfig,
        sessions: &SessionRegistry,
    ) -> usize {
        self.tokens
            .values()
            .filter(|record| {
                !record.is_expired(now_unix_secs)
                    && sessions.is_session_active(&record.session_id, now_unix_secs, config)
            })
            .count()
    }
}

fn validate_download_relative_path(
    relative_path: &str,
    is_directory: bool,
) -> Result<(), AuthError> {
    if relative_path.len() > MAX_RELATIVE_PATH_LEN {
        return Err(AuthError::InvalidInput {
            field: String::from("relativePath"),
            reason: String::from("relative path exceeds maximum length"),
        });
    }
    if relative_path.is_empty() {
        if is_directory {
            return Ok(());
        }
        return Err(AuthError::InvalidInput {
            field: String::from("relativePath"),
            reason: String::from("file download path must not be empty"),
        });
    }
    if relative_path.starts_with('/')
        || relative_path.ends_with('/')
        || relative_path.contains('\\')
        || relative_path.bytes().any(|byte| byte == 0)
    {
        return Err(AuthError::InvalidInput {
            field: String::from("relativePath"),
            reason: String::from(
                "relative path must be normalized without leading or trailing slashes",
            ),
        });
    }
    for segment in relative_path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(AuthError::InvalidInput {
                field: String::from("relativePath"),
                reason: String::from(
                    "relative path contains disallowed traversal or empty segment",
                ),
            });
        }
    }
    Ok(())
}
