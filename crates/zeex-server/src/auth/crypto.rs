use std::fmt;
use std::hash::{Hash, Hasher};

use sha2::{Digest, Sha256};

use super::AuthError;

const HEX_DIGITS: [u8; 16] = *b"0123456789abcdef";
const PAIRING_CODE_MODULUS: u32 = 100_000_000;
const PAIRING_CODE_REJECTION_LIMIT: u32 = 4_200_000_000;
const MAX_REJECTION_ATTEMPTS: usize = 64;

const DOMAIN_BEARER_TOKEN: &[u8] = b"zeex-pc-bearer-v1";
const DOMAIN_QR_CLAIM_SECRET: &[u8] = b"zeex-qr-claim-v1";
const DOMAIN_QR_VERIFICATION_NONCE: &[u8] = b"zeex-qr-nonce-v1";
const DOMAIN_PAIRING_CODE: &[u8] = b"zeex-pairing-code-v1";
const DOMAIN_DOWNLOAD_TOKEN: &[u8] = b"zeex-download-token-v1";
const DOMAIN_WS_BINDING_TOKEN: &[u8] = b"zeex-ws-binding-v1";

#[must_use]
pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let max_len = left.len().max(right.len());
    let mut diff = u8::from(left.len() != right.len());
    for index in 0..max_len {
        let lhs = left.get(index).copied().unwrap_or(0);
        let rhs = right.get(index).copied().unwrap_or(0);
        diff |= core::hint::black_box(lhs ^ rhs);
    }
    core::hint::black_box(diff) == 0
}

#[must_use]
pub fn sha256_digest(input: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(input);
    hasher.finalize().into()
}

#[must_use]
pub fn sha256_hex(input: &[u8]) -> String {
    encode_hex(&sha256_digest(input))
}

fn nibble_to_hex(nibble: u8) -> char {
    HEX_DIGITS
        .get(usize::from(nibble & 0x0f))
        .copied()
        .map_or('0', char::from)
}

#[must_use]
pub fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &byte in bytes {
        out.push(nibble_to_hex(byte >> 4));
        out.push(nibble_to_hex(byte & 0x0f));
    }
    out
}

pub(crate) fn fill_random_bytes(dest: &mut [u8]) -> Result<(), AuthError> {
    getrandom::fill(dest).map_err(|error| AuthError::EntropyUnavailable {
        detail: error.to_string(),
    })
}

pub(crate) fn generate_random_hex(byte_len: usize) -> Result<String, AuthError> {
    let mut bytes = vec![0u8; byte_len];
    fill_random_bytes(&mut bytes)?;
    Ok(encode_hex(&bytes))
}

pub(crate) fn generate_eight_digit_code() -> Result<String, AuthError> {
    for _ in 0..MAX_REJECTION_ATTEMPTS {
        let mut bytes = [0u8; 4];
        fill_random_bytes(&mut bytes)?;
        let candidate = u32::from_be_bytes(bytes);
        if candidate < PAIRING_CODE_REJECTION_LIMIT {
            return Ok(format!("{:08}", candidate % PAIRING_CODE_MODULUS));
        }
    }
    Err(AuthError::EntropyUnavailable {
        detail: String::from("exceeded CSPRNG rejection sampling attempts"),
    })
}

#[derive(Clone, Copy, Eq)]
pub(crate) struct TokenDigest([u8; 32]);

impl TokenDigest {
    #[must_use]
    pub(crate) const fn zero() -> Self {
        Self([0u8; 32])
    }

    #[must_use]
    pub(crate) fn hash_domain(domain: &[u8], secret: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(domain);
        hasher.update(b":");
        hasher.update(secret);
        Self(hasher.finalize().into())
    }
}

impl PartialEq for TokenDigest {
    fn eq(&self, other: &Self) -> bool {
        constant_time_eq(&self.0, &other.0)
    }
}

impl Hash for TokenDigest {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl fmt::Debug for TokenDigest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("TokenDigest([REDACTED])")
    }
}

#[must_use]
pub(crate) fn digest_bearer_token(token: &str) -> TokenDigest {
    TokenDigest::hash_domain(DOMAIN_BEARER_TOKEN, token.as_bytes())
}

#[must_use]
pub(crate) fn digest_claim_secret(secret: &str) -> TokenDigest {
    TokenDigest::hash_domain(DOMAIN_QR_CLAIM_SECRET, secret.as_bytes())
}

#[must_use]
pub(crate) fn digest_verification_nonce(nonce: &str) -> TokenDigest {
    TokenDigest::hash_domain(DOMAIN_QR_VERIFICATION_NONCE, nonce.as_bytes())
}

#[must_use]
pub(crate) fn digest_pairing_code(code: &str) -> TokenDigest {
    TokenDigest::hash_domain(DOMAIN_PAIRING_CODE, code.as_bytes())
}

#[must_use]
pub(crate) fn digest_download_token(token: &str) -> TokenDigest {
    TokenDigest::hash_domain(DOMAIN_DOWNLOAD_TOKEN, token.as_bytes())
}

#[must_use]
pub(crate) fn digest_ws_binding_token(token: &str) -> TokenDigest {
    TokenDigest::hash_domain(DOMAIN_WS_BINDING_TOKEN, token.as_bytes())
}
