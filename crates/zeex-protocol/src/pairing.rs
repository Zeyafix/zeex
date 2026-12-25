use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const HEX_LOWER: [u8; 16] = *b"0123456789abcdef";
const HEX_UPPER: [u8; 16] = *b"0123456789ABCDEF";
const SAS_COMMIT_DOMAIN: &[u8] = b"zeex-sas-commit-v1:";
const SAS_CODE_DOMAIN: &[u8] = b"zeex-sas-code-v1:";
const QR_PAYLOAD_VERSION: u8 = 2;
const QR_PAYLOAD_PREFIX: &str = "zeex-pair://v2?";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingFormatError {
    pub field: &'static str,
    pub reason: String,
}

impl PairingFormatError {
    fn new(field: &'static str, reason: impl Into<String>) -> Self {
        Self {
            field,
            reason: reason.into(),
        }
    }
}

impl fmt::Display for PairingFormatError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "invalid {}: {}", self.field, self.reason)
    }
}

impl std::error::Error for PairingFormatError {}

fn hex_char(table: &[u8; 16], nibble: u8) -> char {
    table
        .get(usize::from(nibble & 0x0f))
        .copied()
        .map_or('0', char::from)
}

#[must_use]
pub fn encode_hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &byte in bytes {
        out.push(hex_char(&HEX_LOWER, byte >> 4));
        out.push(hex_char(&HEX_LOWER, byte & 0x0f));
    }
    out
}

#[must_use]
pub fn format_cert_sha256_hex(bytes: &[u8; 32]) -> String {
    encode_hex_lower(bytes)
}

#[must_use]
pub fn format_cert_sha256_colon(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(95);
    for (index, &byte) in bytes.iter().enumerate() {
        if index > 0 {
            out.push(':');
        }
        out.push(hex_char(&HEX_UPPER, byte >> 4));
        out.push(hex_char(&HEX_UPPER, byte & 0x0f));
    }
    out
}

fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub fn parse_hex_fixed<const N: usize>(
    field: &'static str,
    raw: &str,
) -> Result<[u8; N], PairingFormatError> {
    let trimmed = raw.trim();
    let expected_len = N.saturating_mul(2);
    if trimmed.len() != expected_len {
        return Err(PairingFormatError::new(
            field,
            format!("must contain exactly {expected_len} hexadecimal characters"),
        ));
    }
    let mut out = [0_u8; N];
    let bytes = trimmed.as_bytes();
    for (index, slot) in out.iter_mut().enumerate() {
        let hi_byte = bytes.get(index.saturating_mul(2)).copied().unwrap_or(0);
        let lo_byte = bytes.get(index.saturating_mul(2) + 1).copied().unwrap_or(0);
        let (Some(hi), Some(lo)) = (decode_hex_nibble(hi_byte), decode_hex_nibble(lo_byte)) else {
            return Err(PairingFormatError::new(
                field,
                "must contain only hexadecimal characters",
            ));
        };
        *slot = (hi << 4) | lo;
    }
    Ok(out)
}

pub fn parse_cert_sha256(raw: &str) -> Result<[u8; 32], PairingFormatError> {
    let mut hex_digits = String::with_capacity(64);
    for ch in raw.trim().chars() {
        if ch == ':' || ch == '-' {
            continue;
        }
        if !ch.is_ascii_hexdigit() {
            return Err(PairingFormatError::new(
                "certSha256",
                "SHA-256 fingerprint must contain only hexadecimal digits and optional ':' separators",
            ));
        }
        hex_digits.push(ch);
    }
    parse_hex_fixed::<32>("certSha256", &hex_digits)
}

pub fn parse_nonce_128(field: &'static str, raw: &str) -> Result<[u8; 16], PairingFormatError> {
    parse_hex_fixed::<16>(field, raw)
}

#[must_use]
pub fn compute_sas_client_commit(client_nonce: &[u8; 16], cert_sha256: &[u8; 32]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(SAS_COMMIT_DOMAIN);
    hasher.update(client_nonce);
    hasher.update(cert_sha256);
    hasher.finalize().into()
}

#[must_use]
pub fn compute_sas_client_commit_hex(client_nonce: &[u8; 16], cert_sha256: &[u8; 32]) -> String {
    encode_hex_lower(&compute_sas_client_commit(client_nonce, cert_sha256))
}

#[must_use]
pub fn derive_sas_verification_code(
    challenge_id: &str,
    client_nonce: &[u8; 16],
    server_nonce: &[u8; 16],
    cert_sha256: &[u8; 32],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(SAS_CODE_DOMAIN);
    hasher.update(challenge_id.as_bytes());
    hasher.update(b":");
    hasher.update(client_nonce);
    hasher.update(server_nonce);
    hasher.update(cert_sha256);
    let digest: [u8; 32] = hasher.finalize().into();
    let head = [
        digest.first().copied().unwrap_or(0),
        digest.get(1).copied().unwrap_or(0),
        digest.get(2).copied().unwrap_or(0),
        digest.get(3).copied().unwrap_or(0),
        digest.get(4).copied().unwrap_or(0),
        digest.get(5).copied().unwrap_or(0),
        digest.get(6).copied().unwrap_or(0),
        digest.get(7).copied().unwrap_or(0),
    ];
    let number = u64::from_be_bytes(head) % 1_000_000;
    format!("{:03} {:03}", number / 1_000, number % 1_000)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QrPairingPayload {
    pub version: u8,
    pub challenge_id: String,
    pub verification_nonce: String,
    pub cert_sha256: Option<String>,
}

impl QrPairingPayload {
    #[must_use]
    pub fn new(
        challenge_id: String,
        verification_nonce: String,
        cert_sha256: Option<[u8; 32]>,
    ) -> Self {
        Self {
            version: QR_PAYLOAD_VERSION,
            challenge_id,
            verification_nonce,
            cert_sha256: cert_sha256.map(|bytes| format_cert_sha256_hex(&bytes)),
        }
    }

    #[must_use]
    pub fn encode(&self) -> String {
        match &self.cert_sha256 {
            Some(cert) => format!(
                "{QR_PAYLOAD_PREFIX}challenge={}&nonce={}&cert={cert}",
                self.challenge_id, self.verification_nonce
            ),
            None => format!(
                "{QR_PAYLOAD_PREFIX}challenge={}&nonce={}",
                self.challenge_id, self.verification_nonce
            ),
        }
    }

    pub fn parse(raw: &str) -> Result<Self, PairingFormatError> {
        let Some(query) = raw.strip_prefix(QR_PAYLOAD_PREFIX) else {
            return Err(PairingFormatError::new(
                "qrPayload",
                "unsupported QR pairing payload prefix",
            ));
        };

        let mut challenge_id: Option<&str> = None;
        let mut verification_nonce: Option<&str> = None;
        let mut cert_sha256: Option<String> = None;

        for part in query.split('&') {
            let Some((key, value)) = part.split_once('=') else {
                return Err(PairingFormatError::new(
                    "qrPayload",
                    "malformed QR pairing query parameter",
                ));
            };
            if !is_safe_token_component(value) {
                return Err(PairingFormatError::new(
                    "qrPayload",
                    "invalid characters in QR pairing parameter",
                ));
            }
            match key {
                "challenge" if challenge_id.is_none() => challenge_id = Some(value),
                "nonce" if verification_nonce.is_none() => verification_nonce = Some(value),
                "cert" if cert_sha256.is_none() => {
                    let parsed = parse_hex_fixed::<32>("cert", value)?;
                    cert_sha256 = Some(format_cert_sha256_hex(&parsed));
                }
                _ => {
                    return Err(PairingFormatError::new(
                        "qrPayload",
                        "unexpected or duplicate QR pairing parameter",
                    ));
                }
            }
        }

        let (Some(challenge_id), Some(verification_nonce)) = (challenge_id, verification_nonce)
        else {
            return Err(PairingFormatError::new(
                "qrPayload",
                "missing challenge or nonce in QR pairing payload",
            ));
        };

        Ok(Self {
            version: QR_PAYLOAD_VERSION,
            challenge_id: challenge_id.to_owned(),
            verification_nonce: verification_nonce.to_owned(),
            cert_sha256,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sas_commit_and_code_bind_nonces_challenge_and_certificate() {
        let client_nonce = [0x11_u8; 16];
        let server_nonce = [0x22_u8; 16];
        let cert_a = [0xaa_u8; 32];
        let cert_b = [0xbb_u8; 32];

        let commit_a = compute_sas_client_commit(&client_nonce, &cert_a);
        let commit_b = compute_sas_client_commit(&client_nonce, &cert_b);
        assert_ne!(commit_a, commit_b);
        assert_eq!(
            compute_sas_client_commit_hex(&client_nonce, &cert_a).len(),
            64
        );

        let code_a = derive_sas_verification_code("pair-1", &client_nonce, &server_nonce, &cert_a);
        let code_same =
            derive_sas_verification_code("pair-1", &client_nonce, &server_nonce, &cert_a);
        let code_other_cert =
            derive_sas_verification_code("pair-1", &client_nonce, &server_nonce, &cert_b);
        let code_other_challenge =
            derive_sas_verification_code("pair-2", &client_nonce, &server_nonce, &cert_a);
        assert_eq!(code_a, code_same);
        assert_eq!(code_a.len(), 7);
        assert_eq!(code_a.as_bytes().get(3), Some(&b' '));
        assert!(code_a.bytes().enumerate().all(|(i, b)| if i == 3 {
            b == b' '
        } else {
            b.is_ascii_digit()
        }));
        assert_ne!(code_a, code_other_cert);
        assert_ne!(code_a, code_other_challenge);
    }

    #[test]
    fn qr_payload_v2_roundtrips_with_and_without_cert_and_rejects_invalid()
    -> Result<(), PairingFormatError> {
        let cert = [0x5c_u8; 32];
        let https_payload = QrPairingPayload::new(
            String::from("qr-0123456789abcdef0123456789abcdef"),
            String::from("fedcba9876543210fedcba9876543210"),
            Some(cert),
        );
        let encoded_https = https_payload.encode();
        assert!(encoded_https.len() <= 180);
        assert_eq!(QrPairingPayload::parse(&encoded_https)?, https_payload);

        let plain_payload = QrPairingPayload::new(
            String::from("qr-0123456789abcdef0123456789abcdef"),
            String::from("fedcba9876543210fedcba9876543210"),
            None,
        );
        let encoded_plain = plain_payload.encode();
        assert_eq!(QrPairingPayload::parse(&encoded_plain)?, plain_payload);

        assert!(QrPairingPayload::parse("zeex-pair://v1?challenge=a&nonce=b").is_err());
        assert!(
            QrPairingPayload::parse("zeex-pair://v2?challenge=a&nonce=b&cert=not-hex").is_err()
        );
        assert!(QrPairingPayload::parse("zeex-pair://v2?challenge=a&nonce=b&nonce=c").is_err());
        assert_eq!(parse_cert_sha256(&format_cert_sha256_colon(&cert))?, cert);
        Ok(())
    }
}
