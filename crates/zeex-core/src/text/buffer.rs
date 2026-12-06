use std::collections::VecDeque;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::contracts::ZeexError;
use crate::fs::StorageRoot;
use crate::text::document::{
    MAX_EDITABLE_TEXT_BYTES_LIMIT, TextDocument, TextSaveMode, TextSaveRequest,
};
use crate::text::error::TextError;
use crate::text::format::{
    LineEndingStyle, check_control_byte_ratio, check_no_nul_bytes, is_txt_file_name,
    normalize_line_endings_to_lf,
};
use crate::text::revision::TextRevision;

pub const MAX_UNDO_HISTORY: usize = 64;
pub const DEFAULT_MAX_UNDO_MEMORY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextBufferLimits {
    pub max_history_entries: usize,
    pub max_history_bytes: usize,
}

impl Default for TextBufferLimits {
    fn default() -> Self {
        Self {
            max_history_entries: MAX_UNDO_HISTORY,
            max_history_bytes: DEFAULT_MAX_UNDO_MEMORY_BYTES,
        }
    }
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct TextEditorSnapshot {
    pub relative_path: String,
    pub content: String,
    pub line_ending: LineEndingStyle,
    pub has_utf8_bom: bool,
    pub revision: TextRevision,
    pub is_dirty: bool,
    pub can_undo: bool,
    pub can_redo: bool,
    #[ts(type = "number")]
    pub undo_depth: u64,
    #[ts(type = "number")]
    pub redo_depth: u64,
}

impl TextEditorSnapshot {
    #[must_use]
    pub const fn can_undo(&self) -> bool {
        self.can_undo
    }

    #[must_use]
    pub const fn can_redo(&self) -> bool {
        self.can_redo
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PersistedBufferHistoryEntry {
    pub(crate) version_id: u64,
    pub(crate) content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PersistedTextEditorBuffer {
    pub(crate) relative_path: String,
    pub(crate) content: String,
    pub(crate) line_ending: LineEndingStyle,
    pub(crate) has_utf8_bom: bool,
    pub(crate) revision: TextRevision,
    pub(crate) version_id: u64,
    pub(crate) next_version_id: u64,
    pub(crate) saved_version_id: u64,
    pub(crate) limits: TextBufferLimits,
    pub(crate) undo_stack: Vec<PersistedBufferHistoryEntry>,
    pub(crate) redo_stack: Vec<PersistedBufferHistoryEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BufferHistoryEntry {
    version_id: u64,
    content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEditorBuffer {
    relative_path: String,
    content: String,
    line_ending: LineEndingStyle,
    has_utf8_bom: bool,
    revision: TextRevision,
    version_id: u64,
    next_version_id: u64,
    saved_version_id: u64,
    limits: TextBufferLimits,
    undo_stack: VecDeque<BufferHistoryEntry>,
    redo_stack: VecDeque<BufferHistoryEntry>,
    history_bytes: usize,
}

impl TextEditorBuffer {
    #[must_use]
    pub fn from_document(document: TextDocument) -> Self {
        Self::from_document_with_limits(document, TextBufferLimits::default())
    }

    #[must_use]
    pub fn from_document_with_limits(document: TextDocument, limits: TextBufferLimits) -> Self {
        Self {
            relative_path: document.relative_path,
            content: document.content,
            line_ending: document.line_ending,
            has_utf8_bom: document.has_utf8_bom,
            revision: document.revision,
            version_id: 0,
            next_version_id: 1,
            saved_version_id: 0,
            limits,
            undo_stack: VecDeque::new(),
            redo_stack: VecDeque::new(),
            history_bytes: 0,
        }
    }

    #[must_use]
    pub fn relative_path(&self) -> &str {
        &self.relative_path
    }

    #[must_use]
    pub fn content(&self) -> &str {
        &self.content
    }

    #[must_use]
    pub const fn line_ending(&self) -> LineEndingStyle {
        self.line_ending
    }

    #[must_use]
    pub const fn has_utf8_bom(&self) -> bool {
        self.has_utf8_bom
    }

    #[must_use]
    pub const fn revision(&self) -> &TextRevision {
        &self.revision
    }

    #[must_use]
    pub const fn limits(&self) -> TextBufferLimits {
        self.limits
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    #[must_use]
    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    #[must_use]
    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    #[must_use]
    pub const fn history_bytes(&self) -> usize {
        self.history_bytes
    }

    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        self.content.len().saturating_add(self.history_bytes)
    }

    pub(crate) fn trim_history_to_total_budget(&mut self, max_total_bytes: usize) {
        let allowed_history = max_total_bytes.saturating_sub(self.content.len());
        while self.history_bytes > allowed_history {
            let removed = self
                .undo_stack
                .pop_front()
                .or_else(|| self.redo_stack.pop_front());
            if let Some(entry) = removed {
                self.history_bytes = self.history_bytes.saturating_sub(entry.content.len());
            } else {
                self.history_bytes = 0;
                break;
            }
        }
    }

    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        self.version_id != self.saved_version_id
    }

    pub fn apply_edit(&mut self, new_content: impl AsRef<str>) -> bool {
        let normalized = normalize_line_endings_to_lf(new_content.as_ref());
        if normalized == self.content {
            return false;
        }

        self.clear_redo_stack();

        let previous_entry = BufferHistoryEntry {
            version_id: self.version_id,
            content: std::mem::replace(&mut self.content, normalized),
        };
        self.version_id = self.next_version_id;
        self.next_version_id = self.next_version_id.saturating_add(1);

        if self.limits.max_history_entries > 0 {
            self.history_bytes = self
                .history_bytes
                .saturating_add(previous_entry.content.len());
            self.undo_stack.push_back(previous_entry);
            self.enforce_history_bounds(true);
        }

        true
    }

    pub fn undo(&mut self) -> bool {
        let Some(previous_entry) = self.undo_stack.pop_back() else {
            return false;
        };
        self.history_bytes = self
            .history_bytes
            .saturating_sub(previous_entry.content.len());

        let current_entry = BufferHistoryEntry {
            version_id: self.version_id,
            content: std::mem::replace(&mut self.content, previous_entry.content),
        };
        self.version_id = previous_entry.version_id;

        if self.limits.max_history_entries > 0 {
            self.history_bytes = self
                .history_bytes
                .saturating_add(current_entry.content.len());
            self.redo_stack.push_back(current_entry);
            self.enforce_history_bounds(false);
        }

        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next_entry) = self.redo_stack.pop_back() else {
            return false;
        };
        self.history_bytes = self.history_bytes.saturating_sub(next_entry.content.len());

        let current_entry = BufferHistoryEntry {
            version_id: self.version_id,
            content: std::mem::replace(&mut self.content, next_entry.content),
        };
        self.version_id = next_entry.version_id;

        if self.limits.max_history_entries > 0 {
            self.history_bytes = self
                .history_bytes
                .saturating_add(current_entry.content.len());
            self.undo_stack.push_back(current_entry);
            self.enforce_history_bounds(true);
        }

        true
    }

    pub fn mark_saved(&mut self, new_revision: TextRevision) {
        self.revision = new_revision;
        self.saved_version_id = self.version_id;
        if self.line_ending == LineEndingStyle::None && self.content.contains('\n') {
            self.line_ending = LineEndingStyle::Lf;
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> TextEditorSnapshot {
        let undo_depth = u64::try_from(self.undo_stack.len()).unwrap_or(u64::MAX);
        let redo_depth = u64::try_from(self.redo_stack.len()).unwrap_or(u64::MAX);
        TextEditorSnapshot {
            relative_path: self.relative_path.clone(),
            content: self.content.clone(),
            line_ending: self.line_ending,
            has_utf8_bom: self.has_utf8_bom,
            revision: self.revision.clone(),
            is_dirty: self.is_dirty(),
            can_undo: undo_depth > 0,
            can_redo: redo_depth > 0,
            undo_depth,
            redo_depth,
        }
    }

    pub(crate) fn export_persisted(&self) -> PersistedTextEditorBuffer {
        PersistedTextEditorBuffer {
            relative_path: self.relative_path.clone(),
            content: self.content.clone(),
            line_ending: self.line_ending,
            has_utf8_bom: self.has_utf8_bom,
            revision: self.revision.clone(),
            version_id: self.version_id,
            next_version_id: self.next_version_id,
            saved_version_id: self.saved_version_id,
            limits: self.limits,
            undo_stack: self
                .undo_stack
                .iter()
                .map(|entry| PersistedBufferHistoryEntry {
                    version_id: entry.version_id,
                    content: entry.content.clone(),
                })
                .collect(),
            redo_stack: self
                .redo_stack
                .iter()
                .map(|entry| PersistedBufferHistoryEntry {
                    version_id: entry.version_id,
                    content: entry.content.clone(),
                })
                .collect(),
        }
    }

    pub(crate) fn from_persisted(
        root: &StorageRoot,
        persisted: PersistedTextEditorBuffer,
    ) -> Result<Self, ZeexError> {
        let validated_path = root.resolve_non_root(&persisted.relative_path)?;
        let normalized_path = validated_path.relative_path().to_owned();
        let file_name = validated_path
            .file_name()
            .ok_or_else(|| ZeexError::InvalidPath {
                path: normalized_path.clone(),
                reason: String::from("path has no file name"),
            })?;
        if !is_txt_file_name(file_name) {
            return Err(ZeexError::Internal {
                detail: format!(
                    "persisted text document {normalized_path} does not have a .txt extension"
                ),
            });
        }
        if persisted.revision.content_hash.trim().is_empty() {
            return Err(ZeexError::Internal {
                detail: format!(
                    "persisted text document {normalized_path} has an empty revision hash"
                ),
            });
        }

        validate_persisted_text_content(&normalized_path, &persisted.content)?;
        let normalized_content = normalize_line_endings_to_lf(&persisted.content);

        let mut max_version_id = persisted.version_id.max(persisted.saved_version_id);
        let mut history_bytes: usize = 0;

        let mut undo_stack = VecDeque::with_capacity(persisted.undo_stack.len());
        for entry in persisted.undo_stack {
            validate_persisted_text_content(&normalized_path, &entry.content)?;
            let normalized = normalize_line_endings_to_lf(&entry.content);
            max_version_id = max_version_id.max(entry.version_id);
            history_bytes = history_bytes.saturating_add(normalized.len());
            undo_stack.push_back(BufferHistoryEntry {
                version_id: entry.version_id,
                content: normalized,
            });
        }

        let mut redo_stack = VecDeque::with_capacity(persisted.redo_stack.len());
        for entry in persisted.redo_stack {
            validate_persisted_text_content(&normalized_path, &entry.content)?;
            let normalized = normalize_line_endings_to_lf(&entry.content);
            max_version_id = max_version_id.max(entry.version_id);
            history_bytes = history_bytes.saturating_add(normalized.len());
            redo_stack.push_back(BufferHistoryEntry {
                version_id: entry.version_id,
                content: normalized,
            });
        }

        if persisted.next_version_id <= max_version_id {
            return Err(ZeexError::Internal {
                detail: format!(
                    "persisted text document {normalized_path} has invalid version sequence"
                ),
            });
        }

        let clamped_limits = TextBufferLimits {
            max_history_entries: persisted.limits.max_history_entries.min(MAX_UNDO_HISTORY),
            max_history_bytes: persisted
                .limits
                .max_history_bytes
                .min(DEFAULT_MAX_UNDO_MEMORY_BYTES),
        };
        let mut buffer = Self {
            relative_path: normalized_path,
            content: normalized_content,
            line_ending: persisted.line_ending,
            has_utf8_bom: persisted.has_utf8_bom,
            revision: persisted.revision,
            version_id: persisted.version_id,
            next_version_id: persisted.next_version_id,
            saved_version_id: persisted.saved_version_id,
            limits: clamped_limits,
            undo_stack,
            redo_stack,
            history_bytes,
        };
        buffer.enforce_history_bounds(true);
        Ok(buffer)
    }

    #[must_use]
    pub fn save_request_if_unmodified(&self) -> TextSaveRequest {
        self.save_request(TextSaveMode::IfUnmodified {
            expected_revision: self.revision.clone(),
        })
    }

    #[must_use]
    pub fn save_request_force_overwrite(&self) -> TextSaveRequest {
        self.save_request(TextSaveMode::ForceOverwrite)
    }

    #[must_use]
    pub fn save_request(&self, mode: TextSaveMode) -> TextSaveRequest {
        TextSaveRequest {
            relative_path: self.relative_path.clone(),
            content: self.content.clone(),
            line_ending: self.line_ending,
            has_utf8_bom: self.has_utf8_bom,
            mode,
        }
    }

    fn clear_redo_stack(&mut self) {
        while let Some(entry) = self.redo_stack.pop_front() {
            self.history_bytes = self.history_bytes.saturating_sub(entry.content.len());
        }
    }

    fn enforce_history_bounds(&mut self, prefer_evicting_undo: bool) {
        while self.undo_stack.len() > self.limits.max_history_entries {
            if let Some(removed) = self.undo_stack.pop_front() {
                self.history_bytes = self.history_bytes.saturating_sub(removed.content.len());
            }
        }
        while self.redo_stack.len() > self.limits.max_history_entries {
            if let Some(removed) = self.redo_stack.pop_front() {
                self.history_bytes = self.history_bytes.saturating_sub(removed.content.len());
            }
        }

        while self.history_bytes > self.limits.max_history_bytes {
            let removed = if prefer_evicting_undo {
                self.undo_stack
                    .pop_front()
                    .or_else(|| self.redo_stack.pop_front())
            } else {
                self.redo_stack
                    .pop_front()
                    .or_else(|| self.undo_stack.pop_front())
            };
            if let Some(entry) = removed {
                self.history_bytes = self.history_bytes.saturating_sub(entry.content.len());
            } else {
                self.history_bytes = 0;
                break;
            }
        }
    }
}

fn validate_persisted_text_content(path: &str, content: &str) -> Result<(), ZeexError> {
    if content.len() > MAX_EDITABLE_TEXT_BYTES_LIMIT {
        return Err(ZeexError::Internal {
            detail: format!(
                "persisted text document {path} exceeds maximum editable size of {MAX_EDITABLE_TEXT_BYTES_LIMIT} bytes"
            ),
        });
    }
    check_no_nul_bytes(path, content.as_bytes())
        .and_then(|()| check_control_byte_ratio(path, content.as_bytes()))
        .map_err(|error| match error {
            TextError::BinaryContent { path, reason } => ZeexError::Internal {
                detail: format!("persisted text document {path} contains binary content: {reason}"),
            },
            other => ZeexError::Internal {
                detail: format!("persisted text document {path} is invalid: {other}"),
            },
        })
}
