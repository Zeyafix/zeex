use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::contracts::{CoreCommand, CoreEvent, SessionId, ZeexError};
use crate::fs::{VolumeId, VolumeRegistry};
use crate::runtime::{CoreRuntime, collect_parent_directories, count_as_u64};
use crate::session::{FsChangeKind, TabActiveView, ValidatedSessionManagerState};
use crate::text::{
    DEFAULT_MAX_EDITABLE_TEXT_BYTES, DEFAULT_MAX_TEXT_SEARCH_MATCHES, DEFAULT_TEXT_WINDOW_BYTES,
    MAX_EDITABLE_TEXT_BYTES_LIMIT, MAX_TEXT_SEARCH_MATCHES, MAX_TEXT_SEARCH_QUERY_BYTES,
    MAX_TEXT_WINDOW_BYTES, OpenedTextDocument, PersistedTextEditorBuffer, TextDocumentSaveMode,
    TextEditorBuffer, TextError, TextOpenOptions, TextOpenOutcome, TextSearchResult,
    TextSearchScope, TextSearchTarget, check_control_byte_ratio, check_no_nul_bytes,
    check_text_revision, normalize_line_endings_to_lf, open_text_document_with_options,
    read_text_window, save_text_document, search_text_case_insensitive,
};

pub const MAX_OPEN_TEXT_MEMORY_BYTES: usize = 6 * 1024 * 1024;
pub const MAX_OPEN_TEXT_DOCUMENTS: usize = 64;

#[derive(Debug, Clone)]
pub(crate) struct OpenTextDocumentEntry {
    pub(crate) session_id: SessionId,
    pub(crate) volume_id: VolumeId,
    pub(crate) buffer: TextEditorBuffer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PersistedOpenTextDocument {
    pub(crate) session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) volume_id: Option<VolumeId>,
    pub(crate) buffer: PersistedTextEditorBuffer,
}

pub(crate) fn parse_text_document_sequence(document_id: &str) -> Option<u64> {
    document_id.strip_prefix("text-doc-")?.parse::<u64>().ok()
}

pub(crate) fn export_open_text_documents(
    volumes: &VolumeRegistry,
    open_documents: &BTreeMap<String, OpenTextDocumentEntry>,
) -> BTreeMap<String, PersistedOpenTextDocument> {
    open_documents
        .iter()
        .map(|(document_id, entry)| {
            (
                document_id.clone(),
                PersistedOpenTextDocument {
                    session_id: entry.session_id.clone(),
                    volume_id: volumes.persisted_volume_id(&entry.volume_id),
                    buffer: entry.buffer.export_persisted(),
                },
            )
        })
        .collect()
}

pub(crate) fn validate_open_text_documents(
    volumes: &VolumeRegistry,
    validated_sessions: &ValidatedSessionManagerState,
    raw_documents: BTreeMap<String, PersistedOpenTextDocument>,
    initial_sequence: u64,
) -> Result<(BTreeMap<String, OpenTextDocumentEntry>, u64), ZeexError> {
    let mut max_sequence = initial_sequence;
    let mut validated = BTreeMap::new();
    let mut total_memory_bytes: usize = 0;

    if raw_documents.len() > MAX_OPEN_TEXT_DOCUMENTS {
        return Err(ZeexError::Internal {
            detail: format!(
                "persisted open text documents ({}) exceed maximum allowed count of {MAX_OPEN_TEXT_DOCUMENTS}",
                raw_documents.len()
            ),
        });
    }

    for (document_id, persisted) in raw_documents {
        if document_id.trim().is_empty() {
            return Err(ZeexError::Internal {
                detail: String::from("persisted text document identifier must not be empty"),
            });
        }
        let _ = SessionId::new(persisted.session_id.as_str())?;
        if let Some(vid) = &persisted.volume_id {
            VolumeId::validate_str(vid.as_str())?;
        }
        if !validated_sessions.contains_session(&persisted.session_id) {
            return Err(ZeexError::Internal {
                detail: format!(
                    "persisted text document {document_id} references unknown session {}",
                    persisted.session_id
                ),
            });
        }
        if let Some(seq) = parse_text_document_sequence(&document_id) {
            max_sequence = max_sequence.max(seq);
        }

        let volume_id = volumes.resolve_volume_id(persisted.volume_id.as_ref());
        let Ok(root) = volumes.require_root(&volume_id) else {
            continue;
        };
        let buffer = TextEditorBuffer::from_persisted(root, persisted.buffer)?;
        total_memory_bytes = total_memory_bytes.saturating_add(buffer.memory_bytes());
        if total_memory_bytes > MAX_OPEN_TEXT_MEMORY_BYTES {
            return Err(ZeexError::Internal {
                detail: format!(
                    "persisted open text documents exceed maximum memory budget of {MAX_OPEN_TEXT_MEMORY_BYTES} bytes"
                ),
            });
        }
        validated.insert(
            document_id,
            OpenTextDocumentEntry {
                session_id: persisted.session_id,
                volume_id,
                buffer,
            },
        );
    }

    Ok((validated, max_sequence))
}

fn map_text_error(error: TextError) -> ZeexError {
    match error {
        TextError::Storage { source } => source,
        TextError::UnsupportedExtension { path } => ZeexError::UnsupportedTextExtension { path },
        TextError::BinaryContent { path, reason } => ZeexError::BinaryTextFile { path, reason },
        TextError::InvalidUtf8 { path, valid_up_to } => ZeexError::InvalidTextEncoding {
            path,
            valid_up_to: count_as_u64(valid_up_to),
        },
        TextError::InvalidWindowRequest { path, reason } => {
            ZeexError::InvalidTextWindow { path, reason }
        }
        TextError::LimitExceeded {
            path,
            limit_bytes,
            reason,
        } => ZeexError::ResourceLimitExceeded {
            resource: path,
            limit_bytes: count_as_u64(limit_bytes),
            reason,
        },
        TextError::RevisionConflict { path, .. } => ZeexError::Internal {
            detail: format!("unexpected revision conflict for {path}"),
        },
    }
}

fn resolve_max_editable_bytes(requested: Option<u64>) -> Result<usize, ZeexError> {
    match requested {
        None => Ok(DEFAULT_MAX_EDITABLE_TEXT_BYTES),
        Some(value) => {
            let hard_limit = count_as_u64(MAX_EDITABLE_TEXT_BYTES_LIMIT);
            if value > hard_limit {
                return Err(ZeexError::ResourceLimitExceeded {
                    resource: String::from("maxEditableBytes"),
                    limit_bytes: hard_limit,
                    reason: format!(
                        "max_editable_bytes ({value}) exceeds maximum allowed size of {MAX_EDITABLE_TEXT_BYTES_LIMIT} bytes"
                    ),
                });
            }
            Ok(usize::try_from(value).unwrap_or(MAX_EDITABLE_TEXT_BYTES_LIMIT))
        }
    }
}

fn resolve_window_bytes(
    path: &str,
    requested: Option<u64>,
    field_name: &str,
) -> Result<usize, ZeexError> {
    match requested {
        None => Ok(DEFAULT_TEXT_WINDOW_BYTES),
        Some(0) => Err(ZeexError::InvalidTextWindow {
            path: path.to_owned(),
            reason: format!("{field_name} must be greater than zero"),
        }),
        Some(value) => {
            let hard_limit = count_as_u64(MAX_TEXT_WINDOW_BYTES);
            if value > hard_limit {
                return Err(ZeexError::InvalidTextWindow {
                    path: path.to_owned(),
                    reason: format!(
                        "{field_name} ({value}) exceeds maximum allowed window size of {MAX_TEXT_WINDOW_BYTES} bytes"
                    ),
                });
            }
            Ok(usize::try_from(value).unwrap_or(MAX_TEXT_WINDOW_BYTES))
        }
    }
}

fn resolve_max_matches(requested: Option<u32>) -> Result<u32, ZeexError> {
    match requested {
        None => Ok(DEFAULT_MAX_TEXT_SEARCH_MATCHES),
        Some(0) => Err(ZeexError::ResourceLimitExceeded {
            resource: String::from("maxMatches"),
            limit_bytes: u64::from(MAX_TEXT_SEARCH_MATCHES),
            reason: format!("max_matches must be between 1 and {MAX_TEXT_SEARCH_MATCHES}"),
        }),
        Some(value) if value > MAX_TEXT_SEARCH_MATCHES => Err(ZeexError::ResourceLimitExceeded {
            resource: String::from("maxMatches"),
            limit_bytes: u64::from(MAX_TEXT_SEARCH_MATCHES),
            reason: format!(
                "max_matches ({value}) exceeds maximum allowed limit of {MAX_TEXT_SEARCH_MATCHES}"
            ),
        }),
        Some(value) => Ok(value),
    }
}

fn validate_document_id(document_id: &str) -> Result<(), ZeexError> {
    if document_id.trim().is_empty() {
        return Err(ZeexError::InvalidIdentifier {
            field: String::from("documentId"),
            reason: String::from("identifier must not be empty"),
        });
    }
    Ok(())
}

impl CoreRuntime {
    pub(super) fn execute_text_command(
        &mut self,
        command: CoreCommand,
    ) -> Result<CoreEvent, ZeexError> {
        match command {
            CoreCommand::OpenTextDocument {
                session_id,
                path,
                max_editable_bytes,
                window_bytes,
            } => {
                self.handle_open_text_document(session_id, &path, max_editable_bytes, window_bytes)
            }
            CoreCommand::GetTextDocument {
                session_id,
                document_id,
            } => self.handle_get_text_document(session_id, document_id),
            CoreCommand::ReadTextWindow {
                session_id,
                path,
                offset_bytes,
                max_bytes,
            } => self.handle_read_text_window(session_id, &path, offset_bytes, max_bytes),
            CoreCommand::UpdateTextDocument {
                session_id,
                document_id,
                content,
            } => self.handle_update_text_document(session_id, document_id, &content),
            CoreCommand::UndoTextDocument {
                session_id,
                document_id,
            } => self.handle_undo_text_document(session_id, document_id),
            CoreCommand::RedoTextDocument {
                session_id,
                document_id,
            } => self.handle_redo_text_document(session_id, document_id),
            CoreCommand::SaveTextDocument {
                session_id,
                document_id,
                mode,
            } => self.handle_save_text_document(session_id, document_id, mode),
            CoreCommand::CloseTextDocument {
                session_id,
                document_id,
            } => self.handle_close_text_document(session_id, document_id),
            CoreCommand::SearchText {
                session_id,
                target,
                query,
                max_matches,
            } => self.handle_search_text(session_id, target, query, max_matches),
            _ => Err(ZeexError::Internal {
                detail: String::from("unexpected non-text command routed to text dispatcher"),
            }),
        }
    }

    fn allocate_text_document_id(&mut self) -> String {
        loop {
            self.next_text_document_sequence = self.next_text_document_sequence.saturating_add(1);
            let candidate = format!("text-doc-{}", self.next_text_document_sequence);
            if !self.open_text_documents.contains_key(&candidate) {
                return candidate;
            }
        }
    }

    fn owned_text_document(
        &self,
        session_id: &SessionId,
        document_id: &str,
    ) -> Result<&OpenTextDocumentEntry, ZeexError> {
        validate_document_id(document_id)?;
        let Some(entry) = self.open_text_documents.get(document_id) else {
            return Err(ZeexError::NotFound {
                path: document_id.to_owned(),
            });
        };
        if entry.session_id != *session_id {
            return Err(ZeexError::PermissionDenied {
                path: document_id.to_owned(),
            });
        }
        Ok(entry)
    }

    fn owned_text_document_mut(
        &mut self,
        session_id: &SessionId,
        document_id: &str,
    ) -> Result<&mut OpenTextDocumentEntry, ZeexError> {
        validate_document_id(document_id)?;
        let owner_matches = match self.open_text_documents.get(document_id) {
            Some(entry) => entry.session_id == *session_id,
            None => {
                return Err(ZeexError::NotFound {
                    path: document_id.to_owned(),
                });
            }
        };
        if !owner_matches {
            return Err(ZeexError::PermissionDenied {
                path: document_id.to_owned(),
            });
        }
        self.open_text_documents
            .get_mut(document_id)
            .ok_or_else(|| ZeexError::NotFound {
                path: document_id.to_owned(),
            })
    }

    fn take_owned_text_document(
        &mut self,
        session_id: &SessionId,
        document_id: &str,
    ) -> Result<OpenTextDocumentEntry, ZeexError> {
        validate_document_id(document_id)?;
        let owner_matches = match self.open_text_documents.get(document_id) {
            Some(entry) => entry.session_id == *session_id,
            None => {
                return Err(ZeexError::NotFound {
                    path: document_id.to_owned(),
                });
            }
        };
        if !owner_matches {
            return Err(ZeexError::PermissionDenied {
                path: document_id.to_owned(),
            });
        }
        self.open_text_documents
            .remove(document_id)
            .ok_or_else(|| ZeexError::NotFound {
                path: document_id.to_owned(),
            })
    }

    pub(super) fn open_text_memory_bytes_excluding(&self, excluded_document_id: &str) -> usize {
        self.open_text_documents
            .iter()
            .filter(|(id, _)| id.as_str() != excluded_document_id)
            .fold(0_usize, |acc, (_, entry)| {
                acc.saturating_add(entry.buffer.memory_bytes())
            })
    }

    pub(super) fn handle_open_text_document(
        &mut self,
        session_id: SessionId,
        path: &str,
        max_editable_bytes: Option<u64>,
        window_bytes: Option<u64>,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let volume_id = self.sessions.active_volume_id(&session_id)?;
        let root = self.sessions.root_for_volume(&volume_id)?.clone();
        let effective_window_bytes = resolve_window_bytes(path, window_bytes, "window_bytes")?;
        let effective_max_editable_bytes = resolve_max_editable_bytes(max_editable_bytes)?;
        let options = TextOpenOptions {
            max_editable_bytes: effective_max_editable_bytes,
        };

        if let Some(reused) =
            self.reuse_open_editable_document(&session_id, &volume_id, &root, path)?
        {
            return Ok(reused);
        }

        let outcome = match open_text_document_with_options(&root, path, options)
            .map_err(map_text_error)?
        {
            TextOpenOutcome::Editable(document) => {
                if self.open_text_documents.len() >= MAX_OPEN_TEXT_DOCUMENTS {
                    return Err(ZeexError::ResourceLimitExceeded {
                        resource: String::from("openTextDocuments"),
                        limit_bytes: count_as_u64(MAX_OPEN_TEXT_MEMORY_BYTES),
                        reason: format!(
                            "maximum open text document count ({MAX_OPEN_TEXT_DOCUMENTS}) reached; close an open document first"
                        ),
                    });
                }
                let projected_memory = self
                    .open_text_memory_bytes()
                    .saturating_add(document.content.len());
                if projected_memory > MAX_OPEN_TEXT_MEMORY_BYTES {
                    return Err(ZeexError::ResourceLimitExceeded {
                        resource: String::from("openTextDocuments"),
                        limit_bytes: count_as_u64(MAX_OPEN_TEXT_MEMORY_BYTES),
                        reason: format!(
                            "opening {} would use {projected_memory} bytes, exceeding the open text document memory budget of {MAX_OPEN_TEXT_MEMORY_BYTES} bytes; close an open document first",
                            document.relative_path
                        ),
                    });
                }
                let buffer = TextEditorBuffer::from_document(document);
                let snapshot = buffer.snapshot();
                let document_id = self.allocate_text_document_id();
                self.open_text_documents.insert(
                    document_id.clone(),
                    OpenTextDocumentEntry {
                        session_id: session_id.clone(),
                        volume_id,
                        buffer,
                    },
                );
                self.sessions.set_active_tab_view(
                    &session_id,
                    TabActiveView::TextEditor {
                        path: snapshot.relative_path.clone(),
                        document_id: Some(document_id.clone()),
                        read_only: false,
                        window_offset_bytes: 0,
                        is_dirty: snapshot.is_dirty,
                    },
                )?;
                OpenedTextDocument::Editable {
                    document_id,
                    snapshot,
                }
            }
            TextOpenOutcome::ReadOnlyTooLarge(document) => {
                let initial_window = self.open_read_only_text_window(
                    &session_id,
                    &root,
                    &document.relative_path,
                    effective_window_bytes,
                )?;
                OpenedTextDocument::ReadOnlyTooLarge {
                    document,
                    initial_window,
                }
            }
            TextOpenOutcome::ReadOnlyProtected(document) => {
                let initial_window = self.open_read_only_text_window(
                    &session_id,
                    &root,
                    &document.relative_path,
                    effective_window_bytes,
                )?;
                OpenedTextDocument::ReadOnlyProtected {
                    document,
                    initial_window,
                }
            }
        };

        Ok(CoreEvent::TextDocumentOpened {
            session_id,
            outcome,
        })
    }

    fn open_read_only_text_window(
        &mut self,
        session_id: &SessionId,
        root: &crate::fs::StorageRoot,
        relative_path: &str,
        window_bytes: usize,
    ) -> Result<crate::text::TextWindow, ZeexError> {
        let initial_window =
            read_text_window(root, relative_path, 0, window_bytes).map_err(map_text_error)?;
        self.sessions.set_active_tab_view(
            session_id,
            TabActiveView::TextEditor {
                path: relative_path.to_owned(),
                document_id: None,
                read_only: true,
                window_offset_bytes: initial_window.byte_offset,
                is_dirty: false,
            },
        )?;
        Ok(initial_window)
    }

    fn reuse_open_editable_document(
        &mut self,
        session_id: &SessionId,
        volume_id: &VolumeId,
        root: &crate::fs::StorageRoot,
        path: &str,
    ) -> Result<Option<CoreEvent>, ZeexError> {
        let Ok(validated) = root.resolve_non_root(path) else {
            return Ok(None);
        };
        let normalized = validated.relative_path().to_owned();
        let Some((existing_id, snapshot)) =
            self.find_open_editable_document(session_id, volume_id, &normalized)
        else {
            return Ok(None);
        };
        if let Some(owner_tab) = self
            .sessions
            .find_tab_by_open_document(session_id, &existing_id)
        {
            let _ = self.sessions.switch_tab(session_id, &owner_tab)?;
        } else {
            self.sessions.set_active_tab_view(
                session_id,
                TabActiveView::TextEditor {
                    path: snapshot.relative_path.clone(),
                    document_id: Some(existing_id.clone()),
                    read_only: false,
                    window_offset_bytes: 0,
                    is_dirty: snapshot.is_dirty,
                },
            )?;
        }
        Ok(Some(CoreEvent::TextDocumentOpened {
            session_id: session_id.clone(),
            outcome: OpenedTextDocument::Editable {
                document_id: existing_id,
                snapshot,
            },
        }))
    }

    fn find_open_editable_document(
        &self,
        session_id: &SessionId,
        volume_id: &VolumeId,
        relative_path: &str,
    ) -> Option<(String, crate::text::TextEditorSnapshot)> {
        self.open_text_documents
            .iter()
            .find(|(_, entry)| {
                entry.session_id == *session_id
                    && entry.volume_id == *volume_id
                    && entry.buffer.relative_path() == relative_path
            })
            .map(|(id, entry)| (id.clone(), entry.buffer.snapshot()))
    }

    pub(super) fn handle_get_text_document(
        &mut self,
        session_id: SessionId,
        document_id: String,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let (volume_id, snapshot) = {
            let entry = self.owned_text_document_mut(&session_id, &document_id)?;
            (entry.volume_id.clone(), entry.buffer.snapshot())
        };
        let external_conflict = self
            .sessions
            .root_for_volume(&volume_id)
            .ok()
            .and_then(|root| {
                check_text_revision(root, &snapshot.relative_path, &snapshot.revision)
                    .ok()
                    .flatten()
            });
        Ok(CoreEvent::TextDocumentUpdated {
            session_id,
            document_id,
            snapshot,
            external_conflict,
        })
    }

    pub(super) fn handle_read_text_window(
        &mut self,
        session_id: SessionId,
        path: &str,
        offset_bytes: u64,
        max_bytes: Option<u64>,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let root = self.sessions.active_root(&session_id)?.clone();
        let effective_max_bytes = resolve_window_bytes(path, max_bytes, "max_bytes")?;
        let window = read_text_window(&root, path, offset_bytes, effective_max_bytes)
            .map_err(map_text_error)?;
        self.sessions.sync_text_window_offset(
            &session_id,
            &window.relative_path,
            window.byte_offset,
        );
        Ok(CoreEvent::TextWindowRead { session_id, window })
    }

    pub(super) fn handle_update_text_document(
        &mut self,
        session_id: SessionId,
        document_id: String,
        content: &str,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        if content.len() > MAX_EDITABLE_TEXT_BYTES_LIMIT {
            return Err(ZeexError::ResourceLimitExceeded {
                resource: String::from("textContent"),
                limit_bytes: count_as_u64(MAX_EDITABLE_TEXT_BYTES_LIMIT),
                reason: format!(
                    "text content ({} bytes) exceeds maximum editable size of {MAX_EDITABLE_TEXT_BYTES_LIMIT} bytes",
                    content.len()
                ),
            });
        }
        let other_docs_bytes = self.open_text_memory_bytes_excluding(&document_id);
        let entry = self.owned_text_document_mut(&session_id, &document_id)?;
        let reported_path = entry.buffer.relative_path().to_owned();
        check_no_nul_bytes(&reported_path, content.as_bytes()).map_err(map_text_error)?;
        check_control_byte_ratio(&reported_path, content.as_bytes()).map_err(map_text_error)?;
        let normalized = normalize_line_endings_to_lf(content);
        let available_budget = MAX_OPEN_TEXT_MEMORY_BYTES.saturating_sub(other_docs_bytes);
        if normalized.len() > available_budget {
            return Err(ZeexError::ResourceLimitExceeded {
                resource: String::from("openTextDocuments"),
                limit_bytes: count_as_u64(MAX_OPEN_TEXT_MEMORY_BYTES),
                reason: format!(
                    "updating {reported_path} would exceed the open text document memory budget of {MAX_OPEN_TEXT_MEMORY_BYTES} bytes; close an open document first"
                ),
            });
        }
        let _ = entry.buffer.apply_edit(&normalized);
        entry.buffer.trim_history_to_total_budget(available_budget);
        let snapshot = entry.buffer.snapshot();
        self.sessions
            .sync_text_document_dirty(&session_id, &document_id, snapshot.is_dirty);
        Ok(CoreEvent::TextDocumentUpdated {
            session_id,
            document_id,
            snapshot,
            external_conflict: None,
        })
    }

    pub(super) fn handle_undo_text_document(
        &mut self,
        session_id: SessionId,
        document_id: String,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let entry = self.owned_text_document_mut(&session_id, &document_id)?;
        let _ = entry.buffer.undo();
        let snapshot = entry.buffer.snapshot();
        self.sessions
            .sync_text_document_dirty(&session_id, &document_id, snapshot.is_dirty);
        Ok(CoreEvent::TextDocumentUpdated {
            session_id,
            document_id,
            snapshot,
            external_conflict: None,
        })
    }

    pub(super) fn handle_redo_text_document(
        &mut self,
        session_id: SessionId,
        document_id: String,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let entry = self.owned_text_document_mut(&session_id, &document_id)?;
        let _ = entry.buffer.redo();
        let snapshot = entry.buffer.snapshot();
        self.sessions
            .sync_text_document_dirty(&session_id, &document_id, snapshot.is_dirty);
        Ok(CoreEvent::TextDocumentUpdated {
            session_id,
            document_id,
            snapshot,
            external_conflict: None,
        })
    }

    pub(super) fn handle_save_text_document(
        &mut self,
        session_id: SessionId,
        document_id: String,
        mode: TextDocumentSaveMode,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let (volume_id, save_request) = {
            let entry = self.owned_text_document_mut(&session_id, &document_id)?;
            let req = match mode {
                TextDocumentSaveMode::StrictRevision => entry.buffer.save_request_if_unmodified(),
                TextDocumentSaveMode::ForceOverwrite => entry.buffer.save_request_force_overwrite(),
            };
            (entry.volume_id.clone(), req)
        };
        let root = self.sessions.root_for_volume(&volume_id)?.clone();

        match save_text_document(&root, &save_request) {
            Ok(report) => {
                let affected_paths = vec![report.relative_path.clone()];
                let parent_dirs = collect_parent_directories(&affected_paths);
                let snapshot = {
                    let entry = self.owned_text_document_mut(&session_id, &document_id)?;
                    entry.buffer.mark_saved(report.revision.clone());
                    entry.buffer.snapshot()
                };
                self.sessions.sync_text_document_dirty(
                    &session_id,
                    &document_id,
                    snapshot.is_dirty,
                );
                self.invalidate_image_dimensions_for_paths_in_volume(&volume_id, &affected_paths);
                self.sessions.publish_fs_change_in_volume(
                    &session_id,
                    &volume_id,
                    FsChangeKind::Modified,
                    affected_paths,
                    parent_dirs,
                );
                Ok(CoreEvent::TextDocumentSaved {
                    session_id,
                    document_id,
                    report,
                    snapshot,
                })
            }
            Err(TextError::RevisionConflict {
                path,
                expected,
                actual,
            }) => Ok(CoreEvent::TextDocumentExternalConflict {
                session_id,
                document_id,
                relative_path: path,
                expected_revision: *expected,
                actual_state: *actual,
            }),
            Err(error) => Err(map_text_error(error)),
        }
    }

    pub(super) fn handle_close_text_document(
        &mut self,
        session_id: SessionId,
        document_id: String,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let _ = self.take_owned_text_document(&session_id, &document_id)?;
        self.sessions
            .clear_text_document_view(&session_id, &document_id);
        Ok(CoreEvent::TextDocumentClosed {
            session_id,
            document_id,
        })
    }

    pub(super) fn handle_search_text(
        &mut self,
        session_id: SessionId,
        target: TextSearchTarget,
        query: String,
        max_matches: Option<u32>,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        if query.len() > MAX_TEXT_SEARCH_QUERY_BYTES {
            return Err(ZeexError::ResourceLimitExceeded {
                resource: String::from("searchQuery"),
                limit_bytes: count_as_u64(MAX_TEXT_SEARCH_QUERY_BYTES),
                reason: format!(
                    "search query ({} bytes) exceeds maximum allowed length of {MAX_TEXT_SEARCH_QUERY_BYTES} bytes",
                    query.len()
                ),
            });
        }
        let effective_max_matches = resolve_max_matches(max_matches)?;
        let result = match target {
            TextSearchTarget::Document { document_id } => {
                let entry = self.owned_text_document(&session_id, &document_id)?;
                let found = search_text_case_insensitive(
                    entry.buffer.content(),
                    &query,
                    effective_max_matches,
                );
                TextSearchResult {
                    relative_path: entry.buffer.relative_path().to_owned(),
                    query,
                    scope: TextSearchScope::EditableDocument { document_id },
                    matches: found.matches,
                    truncated: found.truncated,
                    max_matches: effective_max_matches,
                }
            }
            TextSearchTarget::Path {
                path,
                offset_bytes,
                max_bytes,
            } => self.search_text_path(
                &session_id,
                &path,
                query,
                offset_bytes,
                max_bytes,
                effective_max_matches,
            )?,
        };

        Ok(CoreEvent::TextSearched { session_id, result })
    }

    fn search_text_path(
        &self,
        session_id: &SessionId,
        path: &str,
        query: String,
        offset_bytes: Option<u64>,
        max_bytes: Option<u64>,
        max_matches: u32,
    ) -> Result<TextSearchResult, ZeexError> {
        let root = self.sessions.active_root(session_id)?.clone();
        if offset_bytes.is_some() || max_bytes.is_some() {
            let effective_max_bytes = resolve_window_bytes(path, max_bytes, "max_bytes")?;
            let window =
                read_text_window(&root, path, offset_bytes.unwrap_or(0), effective_max_bytes)
                    .map_err(map_text_error)?;
            return Ok(build_window_search_result(window, query, max_matches));
        }

        match open_text_document_with_options(&root, path, TextOpenOptions::default())
            .map_err(map_text_error)?
        {
            TextOpenOutcome::Editable(document) => {
                let found = search_text_case_insensitive(&document.content, &query, max_matches);
                Ok(TextSearchResult {
                    relative_path: document.relative_path,
                    query,
                    scope: TextSearchScope::FileFull,
                    matches: found.matches,
                    truncated: found.truncated,
                    max_matches,
                })
            }
            TextOpenOutcome::ReadOnlyTooLarge(document)
            | TextOpenOutcome::ReadOnlyProtected(document) => {
                let window =
                    read_text_window(&root, &document.relative_path, 0, DEFAULT_TEXT_WINDOW_BYTES)
                        .map_err(map_text_error)?;
                Ok(build_window_search_result(window, query, max_matches))
            }
        }
    }
}

fn build_window_search_result(
    window: crate::text::TextWindow,
    query: String,
    max_matches: u32,
) -> TextSearchResult {
    let found = search_text_case_insensitive(&window.content, &query, max_matches);
    TextSearchResult {
        relative_path: window.relative_path,
        query,
        scope: TextSearchScope::FileWindow {
            byte_offset: window.byte_offset,
            next_byte_offset: window.next_byte_offset,
            total_bytes: window.total_bytes,
            has_more: window.has_more,
        },
        matches: found.matches,
        truncated: found.truncated,
        max_matches,
    }
}
