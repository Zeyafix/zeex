use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::text::error::TextError;

pub const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];
pub const BINARY_PROBE_BYTES: usize = 8 * 1024;
const MAX_SUSPICIOUS_CONTROL_PER_MILLE: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum LineEndingStyle {
    Lf,
    Crlf,
    None,
}

impl LineEndingStyle {
    #[must_use]
    pub const fn effective_for_save(self) -> Self {
        match self {
            Self::Crlf => Self::Crlf,
            Self::Lf | Self::None => Self::Lf,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Crlf => "\r\n",
            Self::Lf | Self::None => "\n",
        }
    }
}

#[must_use]
pub fn is_txt_file_name(file_name: &str) -> bool {
    let Some((stem, extension)) = file_name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty() && extension.eq_ignore_ascii_case("txt")
}

const fn is_suspicious_control_byte(byte: u8) -> bool {
    matches!(byte, 0x01..=0x08 | 0x0B | 0x0E..=0x1F | 0x7F)
}

pub(crate) fn check_no_nul_bytes(path: &str, bytes: &[u8]) -> Result<(), TextError> {
    if bytes.contains(&0x00) {
        return Err(TextError::BinaryContent {
            path: path.to_owned(),
            reason: String::from("NUL byte detected"),
        });
    }
    Ok(())
}

pub(crate) fn check_control_byte_ratio(path: &str, bytes: &[u8]) -> Result<(), TextError> {
    if bytes.is_empty() {
        return Ok(());
    }
    let suspicious_count = bytes
        .iter()
        .copied()
        .filter(|&byte| is_suspicious_control_byte(byte))
        .count();
    if suspicious_count.saturating_mul(1000)
        > bytes.len().saturating_mul(MAX_SUSPICIOUS_CONTROL_PER_MILLE)
    {
        return Err(TextError::BinaryContent {
            path: path.to_owned(),
            reason: String::from("control byte ratio exceeds plain text threshold"),
        });
    }
    Ok(())
}

pub(crate) fn validate_full_utf8_text<'a>(
    path: &str,
    bytes: &'a [u8],
) -> Result<&'a str, TextError> {
    check_no_nul_bytes(path, bytes)?;
    let text = std::str::from_utf8(bytes).map_err(|error| TextError::InvalidUtf8 {
        path: path.to_owned(),
        valid_up_to: error.valid_up_to(),
    })?;
    check_control_byte_ratio(path, bytes)?;
    Ok(text)
}

pub(crate) fn validate_prefix_probe<'a>(
    path: &str,
    bytes: &'a [u8],
    is_complete_file: bool,
) -> Result<&'a str, TextError> {
    check_no_nul_bytes(path, bytes)?;
    let valid_text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => {
            if !is_complete_file && error.error_len().is_none() {
                let prefix =
                    bytes
                        .get(..error.valid_up_to())
                        .ok_or_else(|| TextError::InvalidUtf8 {
                            path: path.to_owned(),
                            valid_up_to: error.valid_up_to(),
                        })?;
                std::str::from_utf8(prefix).map_err(|prefix_error| TextError::InvalidUtf8 {
                    path: path.to_owned(),
                    valid_up_to: prefix_error.valid_up_to(),
                })?
            } else {
                return Err(TextError::InvalidUtf8 {
                    path: path.to_owned(),
                    valid_up_to: error.valid_up_to(),
                });
            }
        }
    };
    check_control_byte_ratio(path, valid_text.as_bytes())?;
    Ok(valid_text)
}

pub(crate) fn strip_utf8_bom(text: &str) -> (&str, bool) {
    match text.strip_prefix('\u{FEFF}') {
        Some(without_bom) => (without_bom, true),
        None => (text, false),
    }
}

pub(crate) fn detect_line_ending(text: &str) -> LineEndingStyle {
    let mut prev_was_cr = false;
    let mut crlf_count: usize = 0;
    let mut lf_count: usize = 0;
    let mut first_style: Option<LineEndingStyle> = None;

    for byte in text.bytes() {
        if byte == b'\n' {
            if prev_was_cr {
                crlf_count = crlf_count.saturating_add(1);
                if first_style.is_none() {
                    first_style = Some(LineEndingStyle::Crlf);
                }
            } else {
                lf_count = lf_count.saturating_add(1);
                if first_style.is_none() {
                    first_style = Some(LineEndingStyle::Lf);
                }
            }
            prev_was_cr = false;
        } else {
            prev_was_cr = byte == b'\r';
        }
    }

    if crlf_count == 0 && lf_count == 0 {
        LineEndingStyle::None
    } else if crlf_count > lf_count {
        LineEndingStyle::Crlf
    } else if lf_count > crlf_count {
        LineEndingStyle::Lf
    } else {
        first_style.unwrap_or(LineEndingStyle::Lf)
    }
}

pub(crate) fn normalize_line_endings_to_lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

pub(crate) fn encode_text_for_save(
    content: &str,
    line_ending: LineEndingStyle,
    has_utf8_bom: bool,
) -> (Vec<u8>, LineEndingStyle) {
    let normalized = normalize_line_endings_to_lf(content);
    let newline_count = normalized.bytes().filter(|&byte| byte == b'\n').count();
    let effective_style = if line_ending == LineEndingStyle::None && newline_count > 0 {
        LineEndingStyle::Lf
    } else {
        line_ending
    };

    let bom_len = if has_utf8_bom { UTF8_BOM.len() } else { 0 };
    let extra_cr = if effective_style == LineEndingStyle::Crlf {
        newline_count
    } else {
        0
    };
    let mut encoded = Vec::with_capacity(
        normalized
            .len()
            .saturating_add(bom_len)
            .saturating_add(extra_cr),
    );
    if has_utf8_bom {
        encoded.extend_from_slice(&UTF8_BOM);
    }

    if effective_style == LineEndingStyle::Crlf {
        for (index, segment) in normalized.split('\n').enumerate() {
            if index > 0 {
                encoded.extend_from_slice(b"\r\n");
            }
            encoded.extend_from_slice(segment.as_bytes());
        }
    } else {
        encoded.extend_from_slice(normalized.as_bytes());
    }

    (encoded, effective_style)
}
