use std::io::{Read, Seek, SeekFrom};

use cap_std::fs::{File as CapFile, Metadata as CapMetadata};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contracts::ZeexError;
use crate::fs::path::{classify_path_protection, parse_non_root_segments};
use crate::fs::{PathProtection, StorageRoot, ValidatedPath};
use crate::text::buffer::TextEditorSnapshot;
use crate::text::error::{ConflictActualState, TextError, map_io_error};
use crate::text::format::{
    BINARY_PROBE_BYTES, LineEndingStyle, UTF8_BOM, check_control_byte_ratio, check_no_nul_bytes,
    detect_line_ending, encode_text_for_save, normalize_line_endings_to_lf, strip_utf8_bom,
    validate_full_utf8_text, validate_prefix_probe,
};
use crate::text::revision::{
    TextRevision, extract_modified_timestamp, hash_bytes_hex, hash_reader_streaming,
};

pub const DEFAULT_MAX_EDITABLE_TEXT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_EDITABLE_TEXT_BYTES_LIMIT: usize = DEFAULT_MAX_EDITABLE_TEXT_BYTES;
pub const DEFAULT_TEXT_WINDOW_BYTES: usize = 64 * 1024;
pub const MAX_TEXT_WINDOW_BYTES: usize = 512 * 1024;
const MAX_CONFLICT_HASH_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextOpenOptions {
    pub max_editable_bytes: usize,
}

impl Default for TextOpenOptions {
    fn default() -> Self {
        Self {
            max_editable_bytes: DEFAULT_MAX_EDITABLE_TEXT_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextDocument {
    pub relative_path: String,
    pub content: String,
    pub line_ending: LineEndingStyle,
    pub has_utf8_bom: bool,
    pub size_bytes: u64,
    pub readonly: bool,
    pub revision: TextRevision,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReadOnlyTextDocument {
    pub relative_path: String,
    pub size_bytes: u64,
    pub max_editable_bytes: u64,
    pub line_ending: LineEndingStyle,
    pub has_utf8_bom: bool,
    pub readonly: bool,
    #[serde(default)]
    pub protection: PathProtection,
    pub modified_unix_secs: Option<u64>,
    pub modified_subsec_nanos: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TextOpenOutcome {
    Editable(TextDocument),
    ReadOnlyTooLarge(ReadOnlyTextDocument),
    ReadOnlyProtected(ReadOnlyTextDocument),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TextWindow {
    pub relative_path: String,
    pub content: String,
    pub byte_offset: u64,
    pub next_byte_offset: u64,
    pub bytes_consumed: u64,
    pub total_bytes: u64,
    pub has_more: bool,
    pub has_utf8_bom: bool,
    pub line_ending: LineEndingStyle,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum OpenedTextDocument {
    #[serde(rename_all = "camelCase")]
    Editable {
        document_id: String,
        snapshot: TextEditorSnapshot,
    },
    #[serde(rename_all = "camelCase")]
    ReadOnlyTooLarge {
        document: ReadOnlyTextDocument,
        initial_window: TextWindow,
    },
    #[serde(rename_all = "camelCase")]
    ReadOnlyProtected {
        document: ReadOnlyTextDocument,
        initial_window: TextWindow,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextDocumentSaveMode {
    StrictRevision,
    ForceOverwrite,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum TextSaveMode {
    #[serde(rename_all = "camelCase")]
    IfUnmodified {
        expected_revision: TextRevision,
    },
    ForceOverwrite,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextSaveRequest {
    pub relative_path: String,
    pub content: String,
    pub line_ending: LineEndingStyle,
    pub has_utf8_bom: bool,
    pub mode: TextSaveMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TextSaveReport {
    pub relative_path: String,
    pub bytes_written: u64,
    pub line_ending: LineEndingStyle,
    pub has_utf8_bom: bool,
    pub revision: TextRevision,
}

fn resolve_text_path(root: &StorageRoot, relative_path: &str) -> Result<ValidatedPath, TextError> {
    let validated = root.resolve_non_root(relative_path)?;
    if validated.file_name().is_none() {
        return Err(ZeexError::InvalidPath {
            path: validated.relative_path().to_owned(),
            reason: String::from("path has no file name"),
        }
        .into());
    }
    Ok(validated)
}

fn open_read_only_summary(
    validated: &ValidatedPath,
    file: &mut CapFile,
    metadata: &CapMetadata,
    size_bytes: u64,
    max_editable_bytes: usize,
    protection: PathProtection,
) -> Result<ReadOnlyTextDocument, TextError> {
    let probe_limit = u64::try_from(BINARY_PROBE_BYTES).unwrap_or(8 * 1024);
    let mut probe = Vec::with_capacity(BINARY_PROBE_BYTES);
    file.take(probe_limit)
        .read_to_end(&mut probe)
        .map_err(|error| map_io_error(validated.relative_path(), &error))?;

    let is_complete_file = u64::try_from(probe.len()).is_ok_and(|len| len >= size_bytes);
    let probe_text = validate_prefix_probe(validated.relative_path(), &probe, is_complete_file)?;
    let (without_bom, has_utf8_bom) = strip_utf8_bom(probe_text);
    let line_ending = detect_line_ending(without_bom);
    let (modified_unix_secs, modified_subsec_nanos) = extract_modified_timestamp(metadata);

    Ok(ReadOnlyTextDocument {
        relative_path: validated.relative_path().to_owned(),
        size_bytes,
        max_editable_bytes: u64::try_from(max_editable_bytes).unwrap_or(u64::MAX),
        line_ending,
        has_utf8_bom,
        readonly: protection != PathProtection::None || metadata.permissions().readonly(),
        protection,
        modified_unix_secs,
        modified_subsec_nanos,
    })
}

pub fn open_text_document(
    root: &StorageRoot,
    relative_path: &str,
) -> Result<TextOpenOutcome, TextError> {
    open_text_document_with_options(root, relative_path, TextOpenOptions::default())
}

pub fn open_text_document_with_options(
    root: &StorageRoot,
    relative_path: &str,
    options: TextOpenOptions,
) -> Result<TextOpenOutcome, TextError> {
    let validated = resolve_text_path(root, relative_path)?;
    if options.max_editable_bytes > MAX_EDITABLE_TEXT_BYTES_LIMIT {
        return Err(TextError::LimitExceeded {
            path: validated.relative_path().to_owned(),
            limit_bytes: MAX_EDITABLE_TEXT_BYTES_LIMIT,
            reason: format!(
                "max_editable_bytes ({}) exceeds maximum allowed size of {MAX_EDITABLE_TEXT_BYTES_LIMIT} bytes",
                options.max_editable_bytes
            ),
        });
    }
    let (mut file, file_meta) = root.open_regular_file_with_metadata(validated.relative_path())?;
    let reported_size = file_meta.len();
    let max_bytes_u64 = u64::try_from(options.max_editable_bytes).unwrap_or(u64::MAX);
    let path_protection = root.path_protection(validated.relative_path());
    let file_protection = if path_protection == PathProtection::None {
        classify_path_protection(validated.relative_path(), &file_meta)
    } else {
        path_protection
    };

    if file_protection != PathProtection::None {
        let summary = open_read_only_summary(
            &validated,
            &mut file,
            &file_meta,
            reported_size,
            options.max_editable_bytes,
            file_protection,
        )?;
        return Ok(TextOpenOutcome::ReadOnlyProtected(summary));
    }

    if reported_size > max_bytes_u64 {
        let summary = open_read_only_summary(
            &validated,
            &mut file,
            &file_meta,
            reported_size,
            options.max_editable_bytes,
            PathProtection::None,
        )?;
        return Ok(TextOpenOutcome::ReadOnlyTooLarge(summary));
    }

    let read_cap = max_bytes_u64.saturating_add(1);
    let initial_capacity = usize::try_from(reported_size)
        .unwrap_or(options.max_editable_bytes)
        .min(options.max_editable_bytes);
    let mut raw_bytes = Vec::with_capacity(initial_capacity);
    (&mut file)
        .take(read_cap)
        .read_to_end(&mut raw_bytes)
        .map_err(|error| map_io_error(validated.relative_path(), &error))?;

    if raw_bytes.len() > options.max_editable_bytes {
        let probe_len = raw_bytes.len().min(BINARY_PROBE_BYTES);
        let probe_slice = raw_bytes.get(..probe_len).unwrap_or(&raw_bytes);
        let probe_text = validate_prefix_probe(validated.relative_path(), probe_slice, false)?;
        let (without_bom, has_utf8_bom) = strip_utf8_bom(probe_text);
        let line_ending = detect_line_ending(without_bom);
        let fresh_meta = file.metadata().unwrap_or(file_meta);
        let actual_size = fresh_meta
            .len()
            .max(u64::try_from(raw_bytes.len()).unwrap_or(reported_size));
        let (modified_unix_secs, modified_subsec_nanos) = extract_modified_timestamp(&fresh_meta);

        return Ok(TextOpenOutcome::ReadOnlyTooLarge(ReadOnlyTextDocument {
            relative_path: validated.relative_path().to_owned(),
            size_bytes: actual_size,
            max_editable_bytes: max_bytes_u64,
            line_ending,
            has_utf8_bom,
            readonly: fresh_meta.permissions().readonly(),
            protection: PathProtection::None,
            modified_unix_secs,
            modified_subsec_nanos,
        }));
    }

    let full_text = validate_full_utf8_text(validated.relative_path(), &raw_bytes)?;
    let (without_bom, has_utf8_bom) = strip_utf8_bom(full_text);
    let line_ending = detect_line_ending(without_bom);
    let normalized = normalize_line_endings_to_lf(without_bom);
    let revision = TextRevision::from_bytes_and_metadata(&raw_bytes, &file_meta);
    let size_bytes = revision.size_bytes;

    Ok(TextOpenOutcome::Editable(TextDocument {
        relative_path: validated.relative_path().to_owned(),
        content: normalized,
        line_ending,
        has_utf8_bom,
        size_bytes,
        readonly: file_meta.permissions().readonly(),
        revision,
    }))
}

const fn is_utf8_continuation_byte(byte: u8) -> bool {
    (byte & 0b1100_0000) == 0b1000_0000
}

fn align_window_start(
    path: &str,
    raw_buf: &[u8],
    seek_pos: u64,
    req_idx: usize,
) -> Result<usize, TextError> {
    let Some(&byte_at_req) = raw_buf.get(req_idx) else {
        return Ok(raw_buf.len());
    };
    if !is_utf8_continuation_byte(byte_at_req) {
        return Ok(req_idx);
    }

    let mut candidate_idx = req_idx;
    while candidate_idx > 0 {
        candidate_idx -= 1;
        let Some(&candidate_byte) = raw_buf.get(candidate_idx) else {
            break;
        };
        if !is_utf8_continuation_byte(candidate_byte) {
            let delta = req_idx.saturating_sub(candidate_idx);
            let tail = raw_buf.get(candidate_idx..).unwrap_or(&[]);
            let valid_prefix = match std::str::from_utf8(tail) {
                Ok(valid) => valid,
                Err(error) => {
                    if error.valid_up_to() > delta {
                        let valid_slice = tail.get(..error.valid_up_to()).unwrap_or(&[]);
                        std::str::from_utf8(valid_slice).map_err(|prefix_err| {
                            TextError::InvalidUtf8 {
                                path: path.to_owned(),
                                valid_up_to: usize::try_from(seek_pos)
                                    .unwrap_or(usize::MAX)
                                    .saturating_add(candidate_idx)
                                    .saturating_add(prefix_err.valid_up_to()),
                            }
                        })?
                    } else {
                        return Err(TextError::InvalidUtf8 {
                            path: path.to_owned(),
                            valid_up_to: usize::try_from(seek_pos)
                                .unwrap_or(usize::MAX)
                                .saturating_add(req_idx),
                        });
                    }
                }
            };
            if valid_prefix
                .chars()
                .next()
                .is_some_and(|ch| ch.len_utf8() > delta)
            {
                return Ok(candidate_idx);
            }
            return Err(TextError::InvalidUtf8 {
                path: path.to_owned(),
                valid_up_to: usize::try_from(seek_pos)
                    .unwrap_or(usize::MAX)
                    .saturating_add(req_idx),
            });
        }
    }

    Err(TextError::InvalidUtf8 {
        path: path.to_owned(),
        valid_up_to: usize::try_from(seek_pos).unwrap_or(usize::MAX),
    })
}

fn resolve_valid_window_utf8_len(
    path: &str,
    candidate: &[u8],
    reached_file_eof: bool,
    window_start_offset: u64,
) -> Result<usize, TextError> {
    check_no_nul_bytes(path, candidate)?;

    match std::str::from_utf8(candidate) {
        Ok(valid) => Ok(valid.len()),
        Err(error) => {
            if !reached_file_eof && error.error_len().is_none() {
                let valid_len = error.valid_up_to();
                if valid_len == 0 {
                    return Err(TextError::InvalidWindowRequest {
                        path: path.to_owned(),
                        reason: String::from(
                            "max_bytes is too small to fit the next UTF-8 character",
                        ),
                    });
                }
                Ok(valid_len)
            } else {
                Err(TextError::InvalidUtf8 {
                    path: path.to_owned(),
                    valid_up_to: usize::try_from(window_start_offset)
                        .unwrap_or(usize::MAX)
                        .saturating_add(error.valid_up_to()),
                })
            }
        }
    }
}

fn empty_eof_window(relative_path: &str, total_bytes: u64) -> TextWindow {
    TextWindow {
        relative_path: relative_path.to_owned(),
        content: String::new(),
        byte_offset: total_bytes,
        next_byte_offset: total_bytes,
        bytes_consumed: 0,
        total_bytes,
        has_more: false,
        has_utf8_bom: false,
        line_ending: LineEndingStyle::None,
    }
}

pub fn read_text_window(
    root: &StorageRoot,
    relative_path: &str,
    byte_offset: u64,
    max_bytes: usize,
) -> Result<TextWindow, TextError> {
    let validated = resolve_text_path(root, relative_path)?;
    let reported_path = validated.relative_path();
    if max_bytes == 0 {
        return Err(TextError::InvalidWindowRequest {
            path: reported_path.to_owned(),
            reason: String::from("max_bytes must be greater than zero"),
        });
    }
    if max_bytes > MAX_TEXT_WINDOW_BYTES {
        return Err(TextError::InvalidWindowRequest {
            path: reported_path.to_owned(),
            reason: format!(
                "max_bytes ({max_bytes}) exceeds maximum allowed window size of {MAX_TEXT_WINDOW_BYTES} bytes"
            ),
        });
    }

    let (mut file, file_meta) = root.open_regular_file_with_metadata(reported_path)?;
    let total_bytes = file_meta.len();

    if byte_offset >= total_bytes {
        return Ok(empty_eof_window(reported_path, total_bytes));
    }

    let clamped_max = max_bytes;
    let backtrack = usize::try_from(byte_offset.min(3)).unwrap_or(0);
    let seek_pos = byte_offset.saturating_sub(u64::try_from(backtrack).unwrap_or(0));
    let read_budget = backtrack.saturating_add(clamped_max).saturating_add(4);

    let _ = file
        .seek(SeekFrom::Start(seek_pos))
        .map_err(|error| map_io_error(reported_path, &error))?;
    let mut raw_buf = Vec::with_capacity(read_budget);
    file.take(u64::try_from(read_budget).unwrap_or(u64::MAX))
        .read_to_end(&mut raw_buf)
        .map_err(|error| map_io_error(reported_path, &error))?;

    let probe_end = backtrack.saturating_add(clamped_max).min(raw_buf.len());
    if let Some(requested_slice) = raw_buf.get(backtrack..probe_end) {
        check_no_nul_bytes(reported_path, requested_slice)?;
    }

    let aligned_idx = align_window_start(reported_path, &raw_buf, seek_pos, backtrack)?;
    if aligned_idx >= raw_buf.len() {
        return Ok(empty_eof_window(reported_path, total_bytes));
    }

    build_text_window(
        reported_path,
        &raw_buf,
        seek_pos,
        aligned_idx,
        clamped_max,
        total_bytes,
    )
}

fn build_text_window(
    reported_path: &str,
    raw_buf: &[u8],
    seek_pos: u64,
    aligned_idx: usize,
    clamped_max: usize,
    total_bytes: u64,
) -> Result<TextWindow, TextError> {
    let actual_start_offset = seek_pos.saturating_add(u64::try_from(aligned_idx).unwrap_or(0));
    let has_utf8_bom = actual_start_offset == 0
        && raw_buf
            .get(aligned_idx..)
            .is_some_and(|slice| slice.starts_with(&UTF8_BOM));
    let text_start_idx = if has_utf8_bom {
        aligned_idx.saturating_add(UTF8_BOM.len())
    } else {
        aligned_idx
    };
    let text_end_cap = text_start_idx
        .saturating_add(clamped_max)
        .min(raw_buf.len());
    let candidate = raw_buf.get(text_start_idx..text_end_cap).unwrap_or(&[]);
    let candidate_end_offset = seek_pos.saturating_add(u64::try_from(text_end_cap).unwrap_or(0));
    let reached_file_eof = candidate_end_offset >= total_bytes && text_end_cap == raw_buf.len();

    let mut valid_len = resolve_valid_window_utf8_len(
        reported_path,
        candidate,
        reached_file_eof,
        seek_pos.saturating_add(u64::try_from(text_start_idx).unwrap_or(0)),
    )?;

    if valid_len > 1
        && candidate.get(valid_len.saturating_sub(1)) == Some(&b'\r')
        && raw_buf.get(text_start_idx.saturating_add(valid_len)) == Some(&b'\n')
    {
        valid_len = valid_len.saturating_sub(1);
    }

    let final_slice = candidate.get(..valid_len).unwrap_or(&[]);
    check_control_byte_ratio(reported_path, final_slice)?;
    let valid_str = std::str::from_utf8(final_slice).map_err(|error| TextError::InvalidUtf8 {
        path: reported_path.to_owned(),
        valid_up_to: usize::try_from(actual_start_offset)
            .unwrap_or(usize::MAX)
            .saturating_add(error.valid_up_to()),
    })?;

    let line_ending = detect_line_ending(valid_str);
    let content = normalize_line_endings_to_lf(valid_str);
    let next_byte_offset = seek_pos
        .saturating_add(u64::try_from(text_start_idx.saturating_add(valid_len)).unwrap_or(0));
    let bytes_consumed = next_byte_offset.saturating_sub(actual_start_offset);

    Ok(TextWindow {
        relative_path: reported_path.to_owned(),
        content,
        byte_offset: actual_start_offset,
        next_byte_offset,
        bytes_consumed,
        total_bytes,
        has_more: next_byte_offset < total_bytes,
        has_utf8_bom,
        line_ending,
    })
}

fn verify_expected_revision(
    root: &StorageRoot,
    validated: &ValidatedPath,
    expected: &TextRevision,
) -> Result<(), TextError> {
    let reported_path = validated.relative_path();
    let (mut file, file_meta) = match root.open_regular_file_with_metadata(reported_path) {
        Ok(opened) => opened,
        Err(ZeexError::NotFound { .. }) => {
            return Err(TextError::RevisionConflict {
                path: reported_path.to_owned(),
                expected: Box::new(expected.clone()),
                actual: Box::new(ConflictActualState::Deleted),
            });
        }
        Err(error) => {
            return Err(TextError::Storage { source: error });
        }
    };

    let hash_limit = MAX_CONFLICT_HASH_BYTES.max(expected.size_bytes);
    if file_meta.len() > hash_limit {
        let (modified_unix_secs, modified_subsec_nanos) = extract_modified_timestamp(&file_meta);
        return Err(TextError::RevisionConflict {
            path: reported_path.to_owned(),
            expected: Box::new(expected.clone()),
            actual: Box::new(ConflictActualState::ModifiedTooLarge {
                size_bytes: file_meta.len(),
                modified_unix_secs,
                modified_subsec_nanos,
            }),
        });
    }

    let (content_hash, size_bytes) =
        hash_reader_streaming(&mut file).map_err(|error| map_io_error(reported_path, &error))?;
    let actual_revision =
        TextRevision::from_hash_and_metadata(content_hash, size_bytes, &file_meta);

    if &actual_revision != expected {
        return Err(TextError::RevisionConflict {
            path: reported_path.to_owned(),
            expected: Box::new(expected.clone()),
            actual: Box::new(ConflictActualState::Modified {
                revision: actual_revision,
            }),
        });
    }

    Ok(())
}

pub fn check_text_revision(
    root: &StorageRoot,
    relative_path: &str,
    expected: &TextRevision,
) -> Result<Option<ConflictActualState>, TextError> {
    let validated = resolve_text_path(root, relative_path)?;
    match verify_expected_revision(root, &validated, expected) {
        Ok(()) => Ok(None),
        Err(TextError::RevisionConflict { actual, .. }) => Ok(Some(*actual)),
        Err(error) => Err(error),
    }
}

pub fn save_text_document(
    root: &StorageRoot,
    request: &TextSaveRequest,
) -> Result<TextSaveReport, TextError> {
    let validated = resolve_text_path(root, &request.relative_path)?;
    let reported_path = validated.relative_path();
    let segments = parse_non_root_segments(reported_path)?;
    root.ensure_writable_target(&segments, reported_path, "save text file")?;

    if request.content.len() > MAX_EDITABLE_TEXT_BYTES_LIMIT {
        return Err(TextError::LimitExceeded {
            path: reported_path.to_owned(),
            limit_bytes: MAX_EDITABLE_TEXT_BYTES_LIMIT,
            reason: format!(
                "text content ({} bytes) exceeds maximum editable size of {MAX_EDITABLE_TEXT_BYTES_LIMIT} bytes",
                request.content.len()
            ),
        });
    }

    check_no_nul_bytes(reported_path, request.content.as_bytes())?;
    check_control_byte_ratio(reported_path, request.content.as_bytes())?;

    let (encoded_bytes, effective_line_ending) =
        encode_text_for_save(&request.content, request.line_ending, request.has_utf8_bom);

    root.with_text_save_lock(|| {
        match &request.mode {
            TextSaveMode::IfUnmodified { expected_revision } => {
                verify_expected_revision(root, &validated, expected_revision)?;
            }
            TextSaveMode::ForceOverwrite => {
                root.check_replaceable_regular_file_or_missing(reported_path)?;
            }
        }

        let saved_meta = root.atomic_write_bytes_and_metadata(&validated, &encoded_bytes)?;

        let bytes_written = u64::try_from(encoded_bytes.len()).unwrap_or(saved_meta.len());
        let revision = TextRevision::from_hash_and_metadata(
            hash_bytes_hex(&encoded_bytes),
            bytes_written,
            &saved_meta,
        );

        Ok(TextSaveReport {
            relative_path: reported_path.to_owned(),
            bytes_written,
            line_ending: effective_line_ending,
            has_utf8_bom: request.has_utf8_bom,
            revision,
        })
    })
}
