mod image;
mod pending;
mod persistence;
mod session;
mod text;
mod upload;

pub use upload::UploadOutcome;

pub use persistence::{LOCAL_RUNTIME_STATE_FILE_NAME, MAX_RUNTIME_STATE_BYTES};
pub use text::{MAX_OPEN_TEXT_DOCUMENTS, MAX_OPEN_TEXT_MEMORY_BYTES};

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::contracts::{
    ConflictPolicy, ConflictResolution, CoreCommand, CoreEvent, PcAccessTransportSettings,
    SessionId, TabId, ZeexError,
};
use crate::fs::StorageRoot;
use crate::image::{ImageEngine, ImageEngineConfig};
use crate::runtime::pending::{
    PendingConflict, PendingConflictKind, PendingRestoreBatch, PendingTransferBatch,
};
use crate::runtime::text::OpenTextDocumentEntry;
use crate::session::{
    ClientKind, ClipboardMode, FsChangeKind, SessionClipboard, SessionManager, SessionSnapshot,
};
use crate::trash::{
    BatchTransferOutcome, ConflictActionInput, ConflictOperation, RestoreEntryOutcome,
    RestoreOutcome, TransferEntryOutcome, TransferItem, TrashItemId, TrashReason,
};

#[derive(Debug)]
pub struct CoreRuntime {
    sessions: SessionManager,
    image_engine: ImageEngine,
    transport_settings: PcAccessTransportSettings,
    pending_conflicts: BTreeMap<String, PendingConflict>,
    next_conflict_sequence: u64,
    open_text_documents: BTreeMap<String, OpenTextDocumentEntry>,
    next_text_document_sequence: u64,
    state_lock: Option<crate::fs::lock::FileLock>,
}

impl CoreRuntime {
    pub fn open(storage_root: impl AsRef<Path>) -> Result<Self, ZeexError> {
        let root = StorageRoot::new(storage_root)?;
        Ok(Self::from_storage_root(root))
    }

    #[must_use]
    pub fn from_storage_root(storage_root: StorageRoot) -> Self {
        Self::from_storage_root_with_image_config(storage_root, ImageEngineConfig::default())
    }

    #[must_use]
    pub fn from_storage_root_with_image_config(
        storage_root: StorageRoot,
        image_config: ImageEngineConfig,
    ) -> Self {
        Self {
            sessions: SessionManager::new(storage_root),
            image_engine: ImageEngine::with_config(image_config),
            transport_settings: PcAccessTransportSettings::secure_default(),
            pending_conflicts: BTreeMap::new(),
            next_conflict_sequence: 0,
            open_text_documents: BTreeMap::new(),
            next_text_document_sequence: 0,
            state_lock: None,
        }
    }

    #[must_use]
    pub fn root(&self) -> &StorageRoot {
        self.sessions.root()
    }

    #[must_use]
    pub const fn sessions(&self) -> &SessionManager {
        &self.sessions
    }

    #[must_use]
    pub const fn sessions_mut(&mut self) -> &mut SessionManager {
        &mut self.sessions
    }

    #[must_use]
    pub const fn image_engine(&self) -> &ImageEngine {
        &self.image_engine
    }

    #[must_use]
    pub const fn transport_settings(&self) -> &PcAccessTransportSettings {
        &self.transport_settings
    }

    #[must_use]
    pub fn pending_conflict_count(&self) -> usize {
        self.pending_conflicts.len()
    }

    pub fn register_pc_session(
        &mut self,
        session_id: SessionId,
    ) -> Result<SessionSnapshot, ZeexError> {
        self.sessions
            .create_session(session_id, ClientKind::PcNative)
    }

    pub fn destroy_session(&mut self, session_id: &SessionId) -> bool {
        self.pending_conflicts
            .retain(|_, conflict| conflict.session_id != *session_id);
        self.open_text_documents
            .retain(|_, document| document.session_id != *session_id);
        self.sessions.destroy_session(session_id).is_ok()
    }

    pub fn destroy_sessions(&mut self, session_ids: &[SessionId]) -> usize {
        let mut destroyed = 0;
        for session_id in session_ids {
            if self.destroy_session(session_id) {
                destroyed += 1;
            }
        }
        destroyed
    }

    pub fn close_sessions_by_kind(&mut self, client_kind: ClientKind) -> usize {
        let targets = self.sessions.list_session_ids_by_kind(client_kind);
        self.destroy_sessions(&targets)
    }

    #[must_use]
    pub fn open_text_document_count(&self) -> usize {
        self.open_text_documents.len()
    }

    #[must_use]
    pub fn open_text_memory_bytes(&self) -> usize {
        self.open_text_documents
            .values()
            .fold(0_usize, |acc, entry| {
                acc.saturating_add(entry.buffer.memory_bytes())
            })
    }

    pub fn close_session(&mut self, session_id: &SessionId) -> Result<(), ZeexError> {
        self.sessions.destroy_session(session_id)?;
        self.pending_conflicts
            .retain(|_, conflict| conflict.session_id != *session_id);
        self.open_text_documents
            .retain(|_, document| document.session_id != *session_id);
        Ok(())
    }

    pub fn execute(&mut self, command: CoreCommand) -> Result<CoreEvent, ZeexError> {
        if command.is_phone_pc_management() {
            return Err(ZeexError::Internal {
                detail: String::from("PC access session command requires PcAccessServer"),
            });
        }
        match command {
            CoreCommand::GetContractVersion => Ok(CoreEvent::ContractVersionReported {
                version: crate::contracts::ContractVersion::current(),
            }),
            CoreCommand::Session { session_id, action } => {
                self.execute_session_action(&session_id, action)
            }
            CoreCommand::DrainSessionEvents { session_id } => {
                self.ensure_session(&session_id)?;
                Ok(CoreEvent::SessionEvents {
                    events: self.sessions.drain_events(&session_id)?,
                    session_id,
                })
            }
            CoreCommand::OpenTab { session_id, path } => self.handle_open_tab(session_id, &path),
            CoreCommand::CloseTab { session_id, tab_id } => {
                self.handle_close_tab(session_id, tab_id)
            }
            CoreCommand::ListDirectoryRange {
                session_id,
                tab_id,
                path,
                range,
            } => {
                let read = self
                    .sessions
                    .begin_directory_read(session_id, tab_id, path, range)?;
                self.sessions.finish_directory_read(read.run(|| false)?)
            }
            CoreCommand::ListDirectory {
                session_id,
                tab_id,
                path,
            } => self.handle_list_directory(session_id, tab_id, &path),
            CoreCommand::CreateFile { session_id, path } => {
                self.handle_create_file(session_id, &path)
            }
            CoreCommand::CreateDirectory { session_id, path } => {
                self.handle_create_directory(session_id, &path)
            }
            CoreCommand::RenameEntry {
                session_id,
                from_path,
                to_path,
            } => self.handle_rename_entry(session_id, &from_path, &to_path),
            CoreCommand::SetClipboard {
                session_id,
                mode,
                paths,
            } => self.handle_set_clipboard(session_id, mode, &paths),
            CoreCommand::ClearClipboard { session_id } => self.handle_clear_clipboard(session_id),
            CoreCommand::CopyEntries {
                session_id,
                sources,
                destination_dir,
                conflict_resolution,
            } => self.handle_transfer_entries(
                session_id,
                ConflictOperation::Copy,
                &sources,
                &destination_dir,
                conflict_resolution,
                false,
            ),
            CoreCommand::MoveEntries {
                session_id,
                sources,
                destination_dir,
                conflict_resolution,
            } => self.handle_transfer_entries(
                session_id,
                ConflictOperation::Move,
                &sources,
                &destination_dir,
                conflict_resolution,
                false,
            ),
            CoreCommand::PasteClipboard {
                session_id,
                destination_dir,
                conflict_resolution,
            } => self.handle_paste_clipboard(session_id, &destination_dir, conflict_resolution),
            CoreCommand::MoveToTrash { session_id, paths } => {
                self.handle_move_to_trash(session_id, &paths)
            }
            CoreCommand::ListTrash { session_id } => self.handle_list_trash(session_id),
            other => self.execute_trash_image_or_transport(other),
        }
    }

    fn execute_trash_image_or_transport(
        &mut self,
        command: CoreCommand,
    ) -> Result<CoreEvent, ZeexError> {
        match command {
            CoreCommand::RestoreFromTrash {
                session_id,
                item_ids,
                conflict_resolution,
            } => self.handle_restore_from_trash(session_id, &item_ids, conflict_resolution),
            CoreCommand::DeleteTrashItemPermanently {
                session_id,
                item_id,
            } => self.handle_delete_trash_item_permanently(session_id, item_id),
            CoreCommand::EmptyTrash { session_id } => self.handle_empty_trash(session_id),
            CoreCommand::ResolveConflict {
                session_id,
                conflict_id,
                resolution,
            } => self.handle_resolve_conflict(session_id, &conflict_id, resolution),
            CoreCommand::CancelConflict {
                session_id,
                conflict_id,
            } => self.handle_cancel_conflict(session_id, &conflict_id),
            CoreCommand::InspectImage { session_id, path } => {
                self.handle_inspect_image(session_id, &path)
            }
            CoreCommand::LoadImagePreview {
                session_id,
                path,
                request,
            } => self.handle_load_image_preview(session_id, &path, request),
            CoreCommand::RotateImage {
                session_id,
                path,
                direction,
            } => self.handle_rotate_image(session_id, &path, direction),
            CoreCommand::UpdatePcAccessTransport {
                session_id,
                settings,
            } => self.handle_update_transport(session_id, settings),
            CoreCommand::ResetPcAccessTransport { session_id } => {
                self.handle_reset_transport(session_id)
            }
            text_command => self.execute_text_command(text_command),
        }
    }

    fn ensure_session(&mut self, session_id: &SessionId) -> Result<(), ZeexError> {
        self.sessions.ensure_session(session_id, ClientKind::Cli)
    }

    fn invalidate_image_cache_for_paths(&self, paths: &[String]) {
        for path in paths {
            let _ = self.image_engine.invalidate_path_or_prefix(path);
        }
    }

    fn allocate_conflict_id(&mut self) -> String {
        loop {
            self.next_conflict_sequence = self.next_conflict_sequence.saturating_add(1);
            let candidate = format!("conflict-{}", self.next_conflict_sequence);
            if !self.pending_conflicts.contains_key(&candidate) {
                return candidate;
            }
        }
    }

    fn handle_open_tab(
        &mut self,
        session_id: SessionId,
        path: &str,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let snapshot = self.sessions.open_tab(&session_id, path)?;
        Ok(CoreEvent::TabOpened {
            session_id,
            tab_id: snapshot.tab_id,
            path: snapshot.current_path,
        })
    }

    fn handle_close_tab(
        &mut self,
        session_id: SessionId,
        tab_id: TabId,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let _ = self.sessions.close_tab(&session_id, &tab_id)?;
        Ok(CoreEvent::TabClosed { session_id, tab_id })
    }

    fn handle_list_directory(
        &mut self,
        session_id: SessionId,
        tab_id: TabId,
        path: &str,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        self.sessions.verify_tab_in_session(&session_id, &tab_id)?;
        let validated_dir = self.sessions.root().resolve(path)?;
        let normalized_path = validated_dir.relative_path().to_owned();
        let entries = self.sessions.root().list_directory(&normalized_path)?;
        Ok(CoreEvent::DirectoryListed {
            session_id,
            tab_id,
            path: normalized_path,
            entries,
        })
    }

    fn handle_create_file(
        &mut self,
        session_id: SessionId,
        path: &str,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let entry = self.sessions.root().create_file(path)?;
        let affected_paths = vec![entry.relative_path.clone()];
        self.invalidate_image_cache_for_paths(&affected_paths);
        let parent_dirs = collect_parent_directories(&affected_paths);
        self.sessions.publish_fs_change(
            &session_id,
            FsChangeKind::Created,
            affected_paths,
            parent_dirs,
        );
        Ok(CoreEvent::EntryCreated { session_id, entry })
    }

    fn handle_create_directory(
        &mut self,
        session_id: SessionId,
        path: &str,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let entry = self.sessions.root().create_directory(path)?;
        let affected_paths = vec![entry.relative_path.clone()];
        self.invalidate_image_cache_for_paths(&affected_paths);
        let parent_dirs = collect_parent_directories(&affected_paths);
        self.sessions.publish_fs_change(
            &session_id,
            FsChangeKind::Created,
            affected_paths,
            parent_dirs,
        );
        Ok(CoreEvent::EntryCreated { session_id, entry })
    }

    fn handle_rename_entry(
        &mut self,
        session_id: SessionId,
        from_path: &str,
        to_path: &str,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let validated_from = self.sessions.root().resolve_non_root(from_path)?;
        let normalized_from = validated_from.relative_path().to_owned();
        let entry = self
            .sessions
            .root()
            .rename_entry(&normalized_from, to_path)?;
        let affected_paths = vec![normalized_from.clone(), entry.relative_path.clone()];
        self.invalidate_image_cache_for_paths(&affected_paths);
        let parent_dirs = collect_parent_directories(&affected_paths);
        self.sessions.publish_fs_change(
            &session_id,
            FsChangeKind::Renamed,
            affected_paths,
            parent_dirs,
        );
        Ok(CoreEvent::EntryRenamed {
            session_id,
            from_path: normalized_from,
            entry,
        })
    }

    fn handle_set_clipboard(
        &mut self,
        session_id: SessionId,
        mode: ClipboardMode,
        paths: &[String],
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let clipboard = self.sessions.set_clipboard(&session_id, mode, paths)?;
        Ok(CoreEvent::ClipboardUpdated {
            session_id,
            clipboard: Some(clipboard),
        })
    }

    fn handle_clear_clipboard(&mut self, session_id: SessionId) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        self.sessions.clear_clipboard(&session_id)?;
        Ok(CoreEvent::ClipboardUpdated {
            session_id,
            clipboard: None,
        })
    }

    fn handle_paste_clipboard(
        &mut self,
        session_id: SessionId,
        destination_dir: &str,
        conflict_resolution: Option<ConflictResolution>,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let clipboard = self
            .sessions
            .clipboard(&session_id)?
            .filter(|clip| !clip.is_empty())
            .ok_or_else(|| ZeexError::NotFound {
                path: String::from("clipboard"),
            })?;
        let (operation, clear_clipboard_on_complete) = match clipboard.mode {
            ClipboardMode::Copy => (ConflictOperation::Copy, false),
            ClipboardMode::Cut => (ConflictOperation::Move, true),
        };
        self.handle_transfer_entries(
            session_id,
            operation,
            &clipboard.entries,
            destination_dir,
            conflict_resolution,
            clear_clipboard_on_complete,
        )
    }

    fn handle_transfer_entries(
        &mut self,
        session_id: SessionId,
        operation: ConflictOperation,
        sources: &[String],
        destination_dir: &str,
        conflict_resolution: Option<ConflictResolution>,
        clear_clipboard_on_complete: bool,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let validated_dest_dir =
            validate_existing_directory(self.sessions.root(), destination_dir)?;
        if self.sessions.root().is_path_read_only(&validated_dest_dir) {
            return Err(ZeexError::ReadOnlyPath {
                path: validated_dest_dir,
                reason: String::from("cannot write into read-only folder"),
            });
        }
        let mut items = Vec::with_capacity(sources.len());
        for source in sources {
            let validated_source = self.sessions.root().resolve_non_root(source)?;
            let entry_name =
                validated_source
                    .file_name()
                    .ok_or_else(|| ZeexError::InvalidPath {
                        path: source.clone(),
                        reason: String::from("source path does not have an entry name"),
                    })?;
            let dest_relative = join_relative_path(&validated_dest_dir, entry_name);
            items.push(TransferItem::new(
                validated_source.relative_path().to_owned(),
                dest_relative,
            ));
        }

        let input = match conflict_resolution {
            Some(resolution) => ConflictActionInput::Single(resolution),
            None => ConflictActionInput::Prompt,
        };
        self.run_transfer_batch(
            session_id,
            operation,
            clear_clipboard_on_complete,
            Vec::new(),
            &items,
            input,
        )
    }

    fn run_transfer_batch(
        &mut self,
        session_id: SessionId,
        operation: ConflictOperation,
        clear_clipboard_on_complete: bool,
        mut prior_completed: Vec<TransferEntryOutcome>,
        items: &[TransferItem],
        input: ConflictActionInput,
    ) -> Result<CoreEvent, ZeexError> {
        let outcome = match operation {
            ConflictOperation::Copy => self
                .sessions
                .root()
                .copy_entries_with_conflicts(items, input)?,
            ConflictOperation::Move => self
                .sessions
                .root()
                .move_entries_with_conflicts(items, input)?,
            ConflictOperation::Restore => {
                return Err(ZeexError::Internal {
                    detail: String::from("restore operation cannot execute as a transfer batch"),
                });
            }
        };

        let change_kind = match operation {
            ConflictOperation::Copy => FsChangeKind::Copied,
            ConflictOperation::Move => FsChangeKind::Moved,
            ConflictOperation::Restore => FsChangeKind::RestoredFromTrash,
        };

        match outcome {
            BatchTransferOutcome::Completed(report) => {
                let (affected_paths, parent_dirs) =
                    collect_transfer_mutation_paths(&report.entries);
                self.invalidate_image_cache_for_paths(&affected_paths);
                self.sessions.publish_fs_change(
                    &session_id,
                    change_kind,
                    affected_paths,
                    parent_dirs,
                );
                if clear_clipboard_on_complete {
                    self.sessions.clear_clipboard(&session_id)?;
                }
                prior_completed.extend(report.entries);
                Ok(CoreEvent::TransferCompleted {
                    session_id,
                    operation,
                    entries: prior_completed,
                    applied_to_all_policy: report.applied_to_all_policy,
                })
            }
            BatchTransferOutcome::PendingConflict {
                completed,
                conflict,
                remaining,
            } => {
                let (affected_paths, parent_dirs) = collect_transfer_mutation_paths(&completed);
                self.invalidate_image_cache_for_paths(&affected_paths);
                self.sessions.publish_fs_change(
                    &session_id,
                    change_kind,
                    affected_paths,
                    parent_dirs,
                );
                if clear_clipboard_on_complete {
                    let remaining_sources: Vec<String> = remaining
                        .iter()
                        .map(|item| item.source_relative_path.clone())
                        .collect();
                    let next_clipboard = if remaining_sources.is_empty() {
                        None
                    } else {
                        Some(SessionClipboard {
                            mode: ClipboardMode::Cut,
                            entries: remaining_sources,
                        })
                    };
                    self.sessions
                        .replace_clipboard_raw(&session_id, next_clipboard)?;
                }
                prior_completed.extend(completed);
                let completed_count = count_as_u64(prior_completed.len());
                let remaining_items = count_as_u64(remaining.len());
                let conflict_id = self.allocate_conflict_id();
                self.pending_conflicts.insert(
                    conflict_id.clone(),
                    PendingConflict {
                        session_id: session_id.clone(),
                        kind: PendingConflictKind::Transfer(PendingTransferBatch {
                            operation,
                            clear_clipboard_on_complete,
                            completed: prior_completed,
                            remaining,
                        }),
                    },
                );
                Ok(CoreEvent::ConflictRequired {
                    session_id,
                    conflict_id,
                    prompt: conflict,
                    completed_count,
                    remaining_items,
                })
            }
        }
    }

    fn handle_move_to_trash(
        &mut self,
        session_id: SessionId,
        paths: &[String],
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        let items = self
            .sessions
            .root()
            .move_many_to_trash(&path_refs, TrashReason::Deleted)?;
        let affected_paths: Vec<String> = items
            .iter()
            .map(|item| item.original_relative_path.clone())
            .collect();
        self.invalidate_image_cache_for_paths(&affected_paths);
        let parent_dirs = collect_parent_directories(&affected_paths);
        self.sessions.publish_fs_change(
            &session_id,
            FsChangeKind::MovedToTrash,
            affected_paths,
            parent_dirs,
        );
        Ok(CoreEvent::TrashItemsMoved { session_id, items })
    }

    fn handle_list_trash(&mut self, session_id: SessionId) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let items = self.sessions.root().list_trash()?;
        Ok(CoreEvent::TrashListed { session_id, items })
    }

    fn handle_restore_from_trash(
        &mut self,
        session_id: SessionId,
        item_ids: &[TrashItemId],
        conflict_resolution: Option<ConflictResolution>,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let mut seen = BTreeSet::new();
        for item_id in item_ids {
            let _ = TrashItemId::new(item_id.as_str())?;
            if !seen.insert(item_id.as_str()) {
                return Err(ZeexError::InvalidIdentifier {
                    field: String::from("itemIds"),
                    reason: format!("duplicate trash item identifier: {}", item_id.as_str()),
                });
            }
        }
        self.run_restore_batch(session_id, Vec::new(), item_ids, conflict_resolution)
    }

    fn run_restore_batch(
        &mut self,
        session_id: SessionId,
        mut prior_completed: Vec<RestoreEntryOutcome>,
        item_ids: &[TrashItemId],
        initial_resolution: Option<ConflictResolution>,
    ) -> Result<CoreEvent, ZeexError> {
        let mut sticky_policy: Option<ConflictPolicy> = None;
        let mut next_resolution = initial_resolution;
        let mut newly_restored_paths = Vec::new();
        let mut parent_dirs = BTreeSet::new();

        for (index, item_id) in item_ids.iter().enumerate() {
            let active_resolution = sticky_policy.map_or(next_resolution, |policy| {
                Some(ConflictResolution {
                    policy,
                    apply_to_all: true,
                })
            });

            let extra_parents = self.sessions.root().get_trash_item(item_id).map_or_else(
                |_| Vec::new(),
                |item| {
                    missing_ancestor_parents_for_restore(
                        self.sessions.root(),
                        &item.original_relative_path,
                    )
                },
            );

            match self
                .sessions
                .root()
                .restore_from_trash(item_id, active_resolution)?
            {
                RestoreOutcome::Restored {
                    item,
                    restored_relative_path,
                    applied_policy,
                    overwritten_trash_item_id,
                } => {
                    if applied_policy.is_some()
                        && let Some(consumed) = next_resolution.take()
                        && consumed.apply_to_all
                    {
                        sticky_policy = Some(consumed.policy);
                    }
                    parent_dirs.insert(parent_of_relative_path(&restored_relative_path));
                    for extra_parent in extra_parents {
                        parent_dirs.insert(extra_parent);
                    }
                    newly_restored_paths.push(restored_relative_path.clone());
                    prior_completed.push(RestoreEntryOutcome::Restored {
                        item,
                        restored_relative_path,
                        applied_policy,
                        overwritten_trash_item_id,
                    });
                }
                RestoreOutcome::Skipped {
                    item,
                    existing_relative_path,
                } => {
                    if let Some(consumed) = next_resolution.take()
                        && consumed.apply_to_all
                    {
                        sticky_policy = Some(consumed.policy);
                    }
                    prior_completed.push(RestoreEntryOutcome::Skipped {
                        item,
                        existing_relative_path,
                    });
                }
                RestoreOutcome::Conflict { prompt } => {
                    self.invalidate_image_cache_for_paths(&newly_restored_paths);
                    self.sessions.publish_fs_change(
                        &session_id,
                        FsChangeKind::RestoredFromTrash,
                        newly_restored_paths,
                        parent_dirs.into_iter().collect(),
                    );
                    let remaining_item_ids = item_ids
                        .get(index..)
                        .map_or_else(Vec::new, <[TrashItemId]>::to_vec);
                    return Ok(self.pause_restore_batch(
                        session_id,
                        prior_completed,
                        remaining_item_ids,
                        prompt,
                    ));
                }
            }
        }

        self.invalidate_image_cache_for_paths(&newly_restored_paths);
        self.sessions.publish_fs_change(
            &session_id,
            FsChangeKind::RestoredFromTrash,
            newly_restored_paths,
            parent_dirs.into_iter().collect(),
        );
        Ok(CoreEvent::TrashRestored {
            session_id,
            entries: prior_completed,
            applied_to_all_policy: sticky_policy,
        })
    }

    fn pause_restore_batch(
        &mut self,
        session_id: SessionId,
        completed: Vec<RestoreEntryOutcome>,
        remaining_item_ids: Vec<TrashItemId>,
        prompt: crate::trash::ConflictPrompt,
    ) -> CoreEvent {
        let completed_count = count_as_u64(completed.len());
        let remaining_items = count_as_u64(remaining_item_ids.len());
        let conflict_id = self.allocate_conflict_id();
        self.pending_conflicts.insert(
            conflict_id.clone(),
            PendingConflict {
                session_id: session_id.clone(),
                kind: PendingConflictKind::Restore(PendingRestoreBatch {
                    completed,
                    remaining_item_ids,
                }),
            },
        );
        CoreEvent::ConflictRequired {
            session_id,
            conflict_id,
            prompt,
            completed_count,
            remaining_items,
        }
    }

    fn handle_delete_trash_item_permanently(
        &mut self,
        session_id: SessionId,
        item_id: TrashItemId,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        self.sessions
            .root()
            .delete_trash_item_permanently(&item_id)?;
        Ok(CoreEvent::TrashItemDeletedPermanently {
            session_id,
            item_id,
        })
    }

    fn handle_empty_trash(&mut self, session_id: SessionId) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let removed_count = self.sessions.root().empty_trash()?;
        Ok(CoreEvent::TrashEmptied {
            session_id,
            removed_count,
        })
    }

    fn take_owned_pending_conflict(
        &mut self,
        session_id: &SessionId,
        conflict_id: &str,
    ) -> Result<PendingConflict, ZeexError> {
        if conflict_id.trim().is_empty() {
            return Err(ZeexError::InvalidIdentifier {
                field: String::from("conflictId"),
                reason: String::from("identifier must not be empty"),
            });
        }
        let owner_matches = match self.pending_conflicts.get(conflict_id) {
            Some(pending) => pending.session_id == *session_id,
            None => {
                return Err(ZeexError::NotFound {
                    path: conflict_id.to_owned(),
                });
            }
        };
        if !owner_matches {
            return Err(ZeexError::PermissionDenied {
                path: conflict_id.to_owned(),
            });
        }
        self.pending_conflicts
            .remove(conflict_id)
            .ok_or_else(|| ZeexError::NotFound {
                path: conflict_id.to_owned(),
            })
    }

    fn handle_resolve_conflict(
        &mut self,
        session_id: SessionId,
        conflict_id: &str,
        resolution: ConflictResolution,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let pending = self.take_owned_pending_conflict(&session_id, conflict_id)?;
        let rollback_copy = pending.clone();

        let result = match pending.kind {
            PendingConflictKind::Transfer(batch) => self.run_transfer_batch(
                session_id,
                batch.operation,
                batch.clear_clipboard_on_complete,
                batch.completed,
                &batch.remaining,
                ConflictActionInput::Single(resolution),
            ),
            PendingConflictKind::Restore(batch) => self.run_restore_batch(
                session_id,
                batch.completed,
                &batch.remaining_item_ids,
                Some(resolution),
            ),
        };

        if result.is_err() {
            self.pending_conflicts
                .insert(conflict_id.to_owned(), rollback_copy);
        }

        result
    }

    fn handle_cancel_conflict(
        &mut self,
        session_id: SessionId,
        conflict_id: &str,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let pending = self.take_owned_pending_conflict(&session_id, conflict_id)?;
        let operation = pending.operation();
        let completed_count = pending.completed_count();
        let cancelled_items = pending.remaining_count();
        Ok(CoreEvent::ConflictCancelled {
            session_id,
            conflict_id: conflict_id.to_owned(),
            operation,
            completed_count,
            cancelled_items,
        })
    }

    fn handle_update_transport(
        &mut self,
        session_id: SessionId,
        settings: PcAccessTransportSettings,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        settings.validate()?;
        self.transport_settings = settings.clone();
        Ok(CoreEvent::PcAccessTransportUpdated {
            session_id,
            settings,
        })
    }

    fn handle_reset_transport(&mut self, session_id: SessionId) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let settings = PcAccessTransportSettings::secure_default();
        self.transport_settings = settings.clone();
        Ok(CoreEvent::PcAccessTransportUpdated {
            session_id,
            settings,
        })
    }
}

fn count_as_u64(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}

fn validate_existing_directory(
    root: &StorageRoot,
    relative_dir: &str,
) -> Result<String, ZeexError> {
    root.validate_existing_directory(relative_dir)
}

fn join_relative_path(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

fn parent_of_relative_path(relative_path: &str) -> String {
    match relative_path.rsplit_once('/') {
        Some((parent, _)) => parent.to_owned(),
        None => String::new(),
    }
}

fn collect_parent_directories(paths: &[String]) -> Vec<String> {
    let mut parents = BTreeSet::new();
    for path in paths {
        parents.insert(parent_of_relative_path(path));
    }
    parents.into_iter().collect()
}

fn collect_transfer_mutation_paths(entries: &[TransferEntryOutcome]) -> (Vec<String>, Vec<String>) {
    let mut affected_paths = Vec::new();
    let mut parent_dirs = BTreeSet::new();

    for entry in entries {
        match entry {
            TransferEntryOutcome::Copied { report, .. } => {
                parent_dirs.insert(parent_of_relative_path(&report.destination_relative_path));
                affected_paths.push(report.destination_relative_path.clone());
            }
            TransferEntryOutcome::Moved { report, .. } => {
                parent_dirs.insert(parent_of_relative_path(&report.source_relative_path));
                parent_dirs.insert(parent_of_relative_path(&report.destination_relative_path));
                affected_paths.push(report.source_relative_path.clone());
                affected_paths.push(report.destination_relative_path.clone());
            }
            TransferEntryOutcome::Skipped { .. } => {}
        }
    }

    (affected_paths, parent_dirs.into_iter().collect())
}

fn is_existing_directory(root: &StorageRoot, relative_dir: &str) -> bool {
    root.validate_existing_directory(relative_dir).is_ok()
}

fn missing_ancestor_parents_for_restore(
    root: &StorageRoot,
    original_relative_path: &str,
) -> Vec<String> {
    let mut extra_parents = Vec::new();
    let parent_part = parent_of_relative_path(original_relative_path);
    if parent_part.is_empty() {
        return extra_parents;
    }

    let mut progressive = String::new();
    for segment in parent_part.split('/') {
        let parent_of_segment = progressive.clone();
        if !progressive.is_empty() {
            progressive.push('/');
        }
        progressive.push_str(segment);
        if !is_existing_directory(root, &progressive) {
            extra_parents.push(parent_of_segment);
        }
    }
    extra_parents
}
