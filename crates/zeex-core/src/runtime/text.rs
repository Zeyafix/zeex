use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::contracts::{CoreCommand, CoreEvent, SessionId, ZeexError};
use crate::fs::StorageRoot;
use crate::runtime::{CoreRuntime, collect_parent_directories, count_as_u64};
use crate::session::{FsChangeKind, ValidatedSessionManagerState};
use crate::text::{
    DEFAULT_MAX_EDITABLE_TEXT_BYTES, DEFAULT_TEXT_WINDOW_BYTES, MAX_TEXT_WINDOW_BYTES,
    OpenedTextDocument, PersistedTextEditorBuffer, TextDocumentSaveMode, TextEditorBuffer,
    TextError, TextOpenOptions, TextOpenOutcome, check_control_byte_ratio, check_no_nul_bytes,
    open_text_document_with_options, read_text_window, save_text_document,
};

#[derive(Debug, Clone)]
pub(crate) struct OpenTextDocumentEntry {
    pub(crate) session_id: SessionId,
    pub(crate) buffer: TextEditorBuffer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PersistedOpenTextDocument {
    pub(crate) session_id: SessionId,
    pub(crate) buffer: PersistedTextEditorBuffer,
}

pub(crate) fn parse_text_document_sequence(document_id: &str) -> Option<u64> {
    document_id.strip_prefix("text-doc-")?.parse::<u64>().ok()
}

pub(crate) fn export_open_text_documents(
    open_documents: &BTreeMap<String, OpenTextDocumentEntry>,
) -> BTreeMap<String, PersistedOpenTextDocument> {
    open_documents
        .iter()
        .map(|(document_id, entry)| {
            (
                document_id.clone(),
                PersistedOpenTextDocument {
                    session_id: entry.session_id.clone(),
                    buffer: entry.buffer.export_persisted(),
                },
            )
        })
        .collect()
}

pub(crate) fn validate_open_text_documents(
    root: &StorageRoot,
    validated_sessions: &ValidatedSessionManagerState,
    raw_documents: BTreeMap<String, PersistedOpenTextDocument>,
    initial_sequence: u64,
) -> Result<(BTreeMap<String, OpenTextDocumentEntry>, u64), ZeexError> {
    let mut max_sequence = initial_sequence;
    let mut validated = BTreeMap::new();

    for (document_id, persisted) in raw_documents {
        if document_id.trim().is_empty() {
            return Err(ZeexError::Internal {
                detail: String::from("persisted text document identifier must not be empty"),
            });
        }
        let _ = SessionId::new(persisted.session_id.as_str())?;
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

        let buffer = TextEditorBuffer::from_persisted(root, persisted.buffer)?;
        validated.insert(
            document_id,
            OpenTextDocumentEntry {
                session_id: persisted.session_id,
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
        TextError::RevisionConflict { path, .. } => ZeexError::Internal {
            detail: format!("unexpected revision conflict for {path}"),
        },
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
        Some(value) => Ok(usize::try_from(value)
            .unwrap_or(MAX_TEXT_WINDOW_BYTES)
            .min(MAX_TEXT_WINDOW_BYTES)),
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

    pub(super) fn handle_open_text_document(
        &mut self,
        session_id: SessionId,
        path: &str,
        max_editable_bytes: Option<u64>,
        window_bytes: Option<u64>,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let effective_window_bytes = resolve_window_bytes(path, window_bytes, "window_bytes")?;
        let options = TextOpenOptions {
            max_editable_bytes: max_editable_bytes
                .map_or(DEFAULT_MAX_EDITABLE_TEXT_BYTES, |limit| {
                    usize::try_from(limit).unwrap_or(usize::MAX)
                }),
        };

        let outcome = match open_text_document_with_options(self.sessions.root(), path, options)
            .map_err(map_text_error)?
        {
            TextOpenOutcome::Editable(document) => {
                let buffer = TextEditorBuffer::from_document(document);
                let snapshot = buffer.snapshot();
                let document_id = self.allocate_text_document_id();
                self.open_text_documents.insert(
                    document_id.clone(),
                    OpenTextDocumentEntry {
                        session_id: session_id.clone(),
                        buffer,
                    },
                );
                OpenedTextDocument::Editable {
                    document_id,
                    snapshot,
                }
            }
            TextOpenOutcome::ReadOnlyTooLarge(document) => {
                let initial_window = read_text_window(
                    self.sessions.root(),
                    &document.relative_path,
                    0,
                    effective_window_bytes,
                )
                .map_err(map_text_error)?;
                OpenedTextDocument::ReadOnlyTooLarge {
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

    pub(super) fn handle_read_text_window(
        &mut self,
        session_id: SessionId,
        path: &str,
        offset_bytes: u64,
        max_bytes: Option<u64>,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let effective_max_bytes = resolve_window_bytes(path, max_bytes, "max_bytes")?;
        let window = read_text_window(
            self.sessions.root(),
            path,
            offset_bytes,
            effective_max_bytes,
        )
        .map_err(map_text_error)?;
        Ok(CoreEvent::TextWindowRead { session_id, window })
    }

    pub(super) fn handle_update_text_document(
        &mut self,
        session_id: SessionId,
        document_id: String,
        content: &str,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let entry = self.owned_text_document_mut(&session_id, &document_id)?;
        let reported_path = entry.buffer.relative_path().to_owned();
        check_no_nul_bytes(&reported_path, content.as_bytes()).map_err(map_text_error)?;
        check_control_byte_ratio(&reported_path, content.as_bytes()).map_err(map_text_error)?;
        let _ = entry.buffer.apply_edit(content);
        let snapshot = entry.buffer.snapshot();
        Ok(CoreEvent::TextDocumentUpdated {
            session_id,
            document_id,
            snapshot,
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
        Ok(CoreEvent::TextDocumentUpdated {
            session_id,
            document_id,
            snapshot,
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
        Ok(CoreEvent::TextDocumentUpdated {
            session_id,
            document_id,
            snapshot,
        })
    }

    pub(super) fn handle_save_text_document(
        &mut self,
        session_id: SessionId,
        document_id: String,
        mode: TextDocumentSaveMode,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let save_request = {
            let entry = self.owned_text_document_mut(&session_id, &document_id)?;
            match mode {
                TextDocumentSaveMode::StrictRevision => entry.buffer.save_request_if_unmodified(),
                TextDocumentSaveMode::ForceOverwrite => entry.buffer.save_request_force_overwrite(),
            }
        };

        match save_text_document(self.sessions.root(), &save_request) {
            Ok(report) => {
                let affected_paths = vec![report.relative_path.clone()];
                let parent_dirs = collect_parent_directories(&affected_paths);
                let snapshot = {
                    let entry = self.owned_text_document_mut(&session_id, &document_id)?;
                    entry.buffer.mark_saved(report.revision.clone());
                    entry.buffer.snapshot()
                };
                self.sessions.publish_fs_change(
                    &session_id,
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
        Ok(CoreEvent::TextDocumentClosed {
            session_id,
            document_id,
        })
    }
}
