mod image;
mod pending;
mod persistence;
mod session;
mod text;
mod upload;

pub use upload::UploadOutcome;

pub use persistence::{
    LOCAL_RUNTIME_STATE_FILE_NAME, MAX_RUNTIME_STATE_BYTES, PersistedStateWrite,
};
pub use text::{MAX_OPEN_TEXT_DOCUMENTS, MAX_OPEN_TEXT_MEMORY_BYTES};

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::contracts::{
    ConflictPolicy, ConflictResolution, CoreCommand, CoreEvent, PcAccessTransportSettings,
    SessionId, TabId, ZeexError,
};
use crate::fs::cross_volume::{copy_entries_across_volumes, move_entries_across_volumes};
use crate::fs::{
    EntryInspectionJob, EntryInspectionResult, ImageDimensionsCache, MAX_INSPECT_ENTRIES_BATCH,
    MountedVolumeSpec, StorageRoot, VolumeId, VolumeRegistry, VolumeSyncDiff,
};
use crate::image::{EntryThumbnailJob, ImageEngine, ImageEngineConfig, ThumbnailDiskCacheSettings};
use crate::runtime::pending::{
    PendingConflict, PendingConflictKind, PendingRestoreBatch, PendingTransferBatch,
};
use crate::runtime::text::OpenTextDocumentEntry;
use crate::session::{
    ClientKind, ClipboardMode, FsChangeKind, SessionClipboard, SessionManager, SessionSnapshot,
};
use crate::trash::{
    BatchTransferOutcome, ConflictActionInput, ConflictOperation, RestoreEntryOutcome,
    RestoreOutcome, TransferEntryOutcome, TransferItem, TrashItemId, TrashItemMetadata,
    TrashReason,
};

struct TransferBatchContext {
    session_id: SessionId,
    operation: ConflictOperation,
    source_volume_id: VolumeId,
    destination_volume_id: VolumeId,
    clear_clipboard_on_complete: bool,
}

#[derive(Debug)]
pub struct CoreRuntime {
    sessions: SessionManager,
    image_engine: Arc<ImageEngine>,
    image_dimensions_cache: Mutex<ImageDimensionsCache>,
    transport_settings: PcAccessTransportSettings,
    pub(super) thumbnail_disk_cache_settings: ThumbnailDiskCacheSettings,
    pending_conflicts: BTreeMap<String, PendingConflict>,
    next_conflict_sequence: u64,
    open_text_documents: BTreeMap<String, OpenTextDocumentEntry>,
    next_text_document_sequence: u64,
    state_lock: Option<crate::fs::lock::FileLock>,
    state_dir: Option<PathBuf>,
}

impl CoreRuntime {
    pub fn open(storage_root: impl AsRef<Path>) -> Result<Self, ZeexError> {
        let root = StorageRoot::new(storage_root)?;
        Ok(Self::from_storage_root(root))
    }

    pub fn open_volumes(specs: Vec<MountedVolumeSpec>) -> Result<Self, ZeexError> {
        let registry = VolumeRegistry::from_specs(specs)?;
        Ok(Self::from_volumes(registry))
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
        Self::from_volumes_with_image_config(
            VolumeRegistry::single_root(storage_root),
            image_config,
        )
    }

    #[must_use]
    pub fn from_volumes(volumes: VolumeRegistry) -> Self {
        Self::from_volumes_with_image_config(volumes, ImageEngineConfig::default())
    }

    #[must_use]
    pub fn from_volumes_with_image_config(
        volumes: VolumeRegistry,
        image_config: ImageEngineConfig,
    ) -> Self {
        Self {
            sessions: SessionManager::with_volumes(volumes),
            image_engine: Arc::new(ImageEngine::with_config(image_config)),
            image_dimensions_cache: Mutex::new(ImageDimensionsCache::default()),
            transport_settings: PcAccessTransportSettings::secure_default(),
            thumbnail_disk_cache_settings: ThumbnailDiskCacheSettings::default(),
            pending_conflicts: BTreeMap::new(),
            next_conflict_sequence: 0,
            open_text_documents: BTreeMap::new(),
            next_text_document_sequence: 0,
            state_lock: None,
            state_dir: None,
        }
    }

    #[must_use]
    pub const fn root(&self) -> &StorageRoot {
        self.sessions.root()
    }

    #[must_use]
    pub const fn volumes(&self) -> &VolumeRegistry {
        self.sessions.volumes()
    }

    pub fn sync_volumes(
        &mut self,
        specs: Vec<MountedVolumeSpec>,
    ) -> Result<VolumeSyncDiff, ZeexError> {
        let diff = self.sessions.sync_volumes(specs)?;
        if !diff.removed_ids.is_empty() {
            let primary_id = self.sessions.volumes().primary_id().clone();
            for removed_id in &diff.removed_ids {
                let _ = self.image_engine.invalidate_volume(removed_id);
                if let Ok(mut dims) = self.image_dimensions_cache.lock() {
                    dims.invalidate_volume(removed_id);
                }
            }
            self.open_text_documents
                .retain(|_, doc| !diff.removed_ids.contains(&doc.volume_id));
            self.pending_conflicts.retain(|_, conflict| {
                !diff
                    .removed_ids
                    .iter()
                    .any(|removed| conflict.references_volume(&primary_id, removed))
            });
        }
        if diff.changed {
            let _ = self.persist_if_configured();
        }
        Ok(diff)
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
    pub fn image_engine(&self) -> &ImageEngine {
        &self.image_engine
    }

    #[must_use]
    pub fn image_engine_arc(&self) -> Arc<ImageEngine> {
        Arc::clone(&self.image_engine)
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
        let removed = self.sessions.destroy_session(session_id).is_ok();
        if removed {
            let _ = self.persist_if_configured();
        }
        removed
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
        let _ = self.persist_if_configured();
        Ok(())
    }

    pub fn execute(&mut self, command: CoreCommand) -> Result<CoreEvent, ZeexError> {
        if command.is_phone_pc_management() {
            return Err(ZeexError::Internal {
                detail: String::from("PC access session command requires PcAccessServer"),
            });
        }
        let should_persist = self.has_state_dir() && command.is_state_mutating();
        let result = match command {
            CoreCommand::GetContractVersion => Ok(CoreEvent::ContractVersionReported {
                version: crate::contracts::ContractVersion::current(),
            }),
            CoreCommand::ListVolumes { session_id } => self.handle_list_volumes(session_id),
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
            CoreCommand::GetClipboard { session_id } => self.handle_get_clipboard(session_id),
            CoreCommand::RemoveClipboardEntry { session_id, path } => {
                self.handle_remove_clipboard_entry(session_id, &path)
            }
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
            other => self.execute_trash_image_or_transport(other),
        };
        if should_persist && result.is_ok() {
            let _ = self.persist_if_configured();
        }
        result
    }

    fn execute_trash_image_or_transport(
        &mut self,
        command: CoreCommand,
    ) -> Result<CoreEvent, ZeexError> {
        match command {
            CoreCommand::MoveToTrash { session_id, paths } => {
                self.handle_move_to_trash(session_id, &paths)
            }
            CoreCommand::ListTrash { session_id } => self.handle_list_trash(session_id),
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
            CoreCommand::InspectDirectoryEntries {
                session_id,
                tab_id,
                paths,
            } => {
                let job = self.begin_entry_inspection(session_id, tab_id, paths)?;
                self.finish_entry_inspection(job.run(|| false)?)
            }
            CoreCommand::LoadEntryThumbnail {
                session_id,
                tab_id,
                path,
                max_size,
            } => {
                let job = self.begin_entry_thumbnail(session_id, tab_id, &path, max_size)?;
                job.run(|| false)
            }
            CoreCommand::GetThumbnailDiskCacheStatus { session_id } => {
                self.handle_get_thumbnail_disk_cache_status(session_id)
            }
            CoreCommand::UpdateThumbnailDiskCacheSettings {
                session_id,
                settings,
            } => self.handle_update_thumbnail_disk_cache_settings(session_id, settings),
            CoreCommand::ClearThumbnailDiskCache { session_id } => {
                self.handle_clear_thumbnail_disk_cache(session_id)
            }
            CoreCommand::InspectImage { session_id, path } => {
                self.handle_inspect_image(session_id, &path)
            }
            CoreCommand::LoadImagePreview {
                session_id,
                path,
                request,
            } => self.handle_load_image_preview(session_id, &path, request),
            CoreCommand::LoadImageAnimation {
                session_id,
                path,
                request,
                reduced_motion,
            } => self.handle_load_image_animation(session_id, &path, request, reduced_motion),
            CoreCommand::RotateImage {
                session_id,
                path,
                direction,
            } => self.handle_rotate_image(session_id, &path, direction),
            CoreCommand::ResolveImageSiblings { session_id, path } => {
                self.handle_resolve_image_siblings(session_id, &path)
            }
            CoreCommand::StepImageSibling {
                session_id,
                current_path,
                direction,
            } => self.handle_step_image_sibling(session_id, &current_path, direction),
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

    pub fn begin_entry_inspection(
        &mut self,
        session_id: SessionId,
        tab_id: TabId,
        paths: Vec<String>,
    ) -> Result<EntryInspectionJob, ZeexError> {
        self.ensure_session(&session_id)?;
        if paths.len() > MAX_INSPECT_ENTRIES_BATCH {
            return Err(ZeexError::ResourceLimitExceeded {
                resource: String::from("inspect_directory_entries"),
                limit_bytes: count_as_u64(MAX_INSPECT_ENTRIES_BATCH),
                reason: format!(
                    "requested {} paths, maximum is {MAX_INSPECT_ENTRIES_BATCH}",
                    paths.len()
                ),
            });
        }
        let volume_id = self.sessions.tab_volume_id(&session_id, &tab_id)?;
        let root = self.sessions.root_for_volume(&volume_id)?.clone();
        let mut normalized = Vec::with_capacity(paths.len());
        for raw in paths {
            let validated = root.resolve_non_root(&raw)?;
            normalized.push(validated.relative_path().to_owned());
        }
        let cached = self.image_dimensions_cache.lock().map_or_else(
            |_| std::collections::HashMap::new(),
            |cache| cache.peek_for_paths(&volume_id, &normalized),
        );
        Ok(EntryInspectionJob::new(
            session_id,
            tab_id,
            volume_id,
            root,
            self.image_engine.config(),
            self.image_engine.video_thumbnail_provider(),
            normalized,
            cached,
        ))
    }

    pub fn finish_entry_inspection(
        &mut self,
        result: EntryInspectionResult,
    ) -> Result<CoreEvent, ZeexError> {
        let mut cache = self
            .image_dimensions_cache
            .lock()
            .map_err(|_| ZeexError::Internal {
                detail: String::from("image dimensions cache lock poisoned"),
            })?;
        Ok(result.into_event(&mut cache))
    }

    pub fn begin_entry_thumbnail(
        &mut self,
        session_id: SessionId,
        tab_id: TabId,
        path: &str,
        max_size: u32,
    ) -> Result<EntryThumbnailJob, ZeexError> {
        self.ensure_session(&session_id)?;
        let volume_id = self.sessions.tab_volume_id(&session_id, &tab_id)?;
        let root = self.sessions.root_for_volume(&volume_id)?.clone();
        let validated = root.resolve_non_root(path)?;
        Ok(EntryThumbnailJob::new(
            session_id,
            tab_id,
            volume_id,
            root,
            Arc::clone(&self.image_engine),
            validated.relative_path().to_owned(),
            max_size,
        ))
    }

    pub(super) fn invalidate_image_dimensions_for_paths_in_volume(
        &self,
        volume_id: &VolumeId,
        paths: &[String],
    ) {
        if let Ok(mut cache) = self.image_dimensions_cache.lock() {
            for path in paths {
                cache.invalidate_path_or_prefix(volume_id, path);
            }
        }
    }

    pub(super) fn invalidate_image_cache_for_paths_in_volume(
        &self,
        volume_id: &VolumeId,
        paths: &[String],
    ) {
        for path in paths {
            let _ = self
                .image_engine
                .invalidate_path_or_prefix_in_volume(volume_id, path);
        }
        self.invalidate_image_dimensions_for_paths_in_volume(volume_id, paths);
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

    fn handle_list_volumes(&mut self, session_id: SessionId) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let active_volume_id = self.sessions.active_volume_id(&session_id)?;
        let volumes = self.sessions.list_volumes();
        Ok(CoreEvent::VolumesListed {
            session_id,
            volumes,
            active_volume_id,
        })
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
        self.handle_close_tab_action(session_id, tab_id)
    }

    fn handle_list_directory(
        &mut self,
        session_id: SessionId,
        tab_id: TabId,
        path: &str,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        self.sessions.verify_tab_in_session(&session_id, &tab_id)?;
        let root = self.sessions.tab_root(&session_id, &tab_id)?.clone();
        let validated_dir = root.resolve(path)?;
        let normalized_path = validated_dir.relative_path().to_owned();
        let entries = root.list_directory(&normalized_path)?;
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
        let volume_id = self.sessions.active_volume_id(&session_id)?;
        let entry = self
            .sessions
            .root_for_volume(&volume_id)?
            .create_file(path)?;
        let affected_paths = vec![entry.relative_path.clone()];
        self.invalidate_image_cache_for_paths_in_volume(&volume_id, &affected_paths);
        let parent_dirs = collect_parent_directories(&affected_paths);
        self.sessions.publish_fs_change_in_volume(
            &session_id,
            &volume_id,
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
        let volume_id = self.sessions.active_volume_id(&session_id)?;
        let entry = self
            .sessions
            .root_for_volume(&volume_id)?
            .create_directory(path)?;
        let affected_paths = vec![entry.relative_path.clone()];
        self.invalidate_image_cache_for_paths_in_volume(&volume_id, &affected_paths);
        let parent_dirs = collect_parent_directories(&affected_paths);
        self.sessions.publish_fs_change_in_volume(
            &session_id,
            &volume_id,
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
        let volume_id = self.sessions.active_volume_id(&session_id)?;
        let root = self.sessions.root_for_volume(&volume_id)?.clone();
        let validated_from = root.resolve_non_root(from_path)?;
        let normalized_from = validated_from.relative_path().to_owned();
        let entry = root.rename_entry(&normalized_from, to_path)?;
        let affected_paths = vec![normalized_from.clone(), entry.relative_path.clone()];
        self.invalidate_image_cache_for_paths_in_volume(&volume_id, &affected_paths);
        let parent_dirs = collect_parent_directories(&affected_paths);
        self.sessions.publish_fs_change_in_volume(
            &session_id,
            &volume_id,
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
        let source_volume_id = clipboard.effective_volume_id(self.sessions.volumes().primary_id());
        let destination_volume_id = self.sessions.active_volume_id(&session_id)?;
        let (operation, clear_clipboard_on_complete) = match clipboard.mode {
            ClipboardMode::Copy => (ConflictOperation::Copy, false),
            ClipboardMode::Cut => (ConflictOperation::Move, true),
        };
        let context = TransferBatchContext {
            session_id,
            operation,
            source_volume_id,
            destination_volume_id,
            clear_clipboard_on_complete,
        };
        self.handle_transfer_entries_in_context(
            context,
            &clipboard.entries,
            destination_dir,
            conflict_resolution,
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
        let volume_id = self.sessions.active_volume_id(&session_id)?;
        let context = TransferBatchContext {
            session_id,
            operation,
            source_volume_id: volume_id.clone(),
            destination_volume_id: volume_id,
            clear_clipboard_on_complete,
        };
        self.handle_transfer_entries_in_context(
            context,
            sources,
            destination_dir,
            conflict_resolution,
        )
    }

    fn handle_transfer_entries_in_context(
        &mut self,
        context: TransferBatchContext,
        sources: &[String],
        destination_dir: &str,
        conflict_resolution: Option<ConflictResolution>,
    ) -> Result<CoreEvent, ZeexError> {
        let source_root = self
            .sessions
            .root_for_volume(&context.source_volume_id)?
            .clone();
        let dest_root = self
            .sessions
            .root_for_volume(&context.destination_volume_id)?
            .clone();
        let validated_dest_dir = validate_existing_directory(&dest_root, destination_dir)?;
        if dest_root.is_path_read_only(&validated_dest_dir) {
            return Err(ZeexError::ReadOnlyPath {
                path: validated_dest_dir,
                reason: String::from("cannot write into read-only folder"),
            });
        }
        let mut items = Vec::with_capacity(sources.len());
        for source in sources {
            let validated_source = source_root.resolve_non_root(source)?;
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
        self.run_transfer_batch(context, Vec::new(), &items, input)
    }

    fn publish_transfer_effects(
        &mut self,
        context: &TransferBatchContext,
        entries: &[TransferEntryOutcome],
    ) {
        let change_kind = match context.operation {
            ConflictOperation::Copy => FsChangeKind::Copied,
            ConflictOperation::Move => FsChangeKind::Moved,
            ConflictOperation::Restore => FsChangeKind::RestoredFromTrash,
        };
        if context.source_volume_id == context.destination_volume_id {
            let (affected_paths, parent_dirs) = collect_transfer_mutation_paths(entries);
            self.invalidate_image_cache_for_paths_in_volume(
                &context.destination_volume_id,
                &affected_paths,
            );
            self.sessions.publish_fs_change_in_volume(
                &context.session_id,
                &context.destination_volume_id,
                change_kind,
                affected_paths,
                parent_dirs,
            );
        } else {
            let mutations = collect_transfer_mutation_paths_by_side(entries);
            self.invalidate_image_cache_for_paths_in_volume(
                &context.destination_volume_id,
                &mutations.destination_paths,
            );
            self.sessions.publish_fs_change_in_volume(
                &context.session_id,
                &context.destination_volume_id,
                change_kind,
                mutations.destination_paths,
                mutations.destination_parents,
            );
            self.invalidate_image_cache_for_paths_in_volume(
                &context.source_volume_id,
                &mutations.source_paths,
            );
            self.sessions.publish_fs_change_in_volume(
                &context.session_id,
                &context.source_volume_id,
                change_kind,
                mutations.source_paths,
                mutations.source_parents,
            );
        }
    }

    fn execute_transfer_batch(
        &self,
        context: &TransferBatchContext,
        items: &[TransferItem],
        input: ConflictActionInput,
    ) -> Result<BatchTransferOutcome, ZeexError> {
        let source_root = self
            .sessions
            .root_for_volume(&context.source_volume_id)?
            .clone();
        let dest_root = self
            .sessions
            .root_for_volume(&context.destination_volume_id)?
            .clone();
        if context.source_volume_id == context.destination_volume_id {
            match context.operation {
                ConflictOperation::Copy => dest_root.copy_entries_with_conflicts(items, input),
                ConflictOperation::Move => dest_root.move_entries_with_conflicts(items, input),
                ConflictOperation::Restore => Err(ZeexError::Internal {
                    detail: String::from("restore operation cannot execute as a transfer batch"),
                }),
            }
        } else {
            match context.operation {
                ConflictOperation::Copy => {
                    copy_entries_across_volumes(&source_root, &dest_root, items, input)
                }
                ConflictOperation::Move => {
                    move_entries_across_volumes(&source_root, &dest_root, items, input)
                }
                ConflictOperation::Restore => Err(ZeexError::Internal {
                    detail: String::from("restore operation cannot execute as a transfer batch"),
                }),
            }
        }
    }

    fn run_transfer_batch(
        &mut self,
        context: TransferBatchContext,
        mut prior_completed: Vec<TransferEntryOutcome>,
        items: &[TransferItem],
        input: ConflictActionInput,
    ) -> Result<CoreEvent, ZeexError> {
        let outcome = self.execute_transfer_batch(&context, items, input)?;

        match outcome {
            BatchTransferOutcome::Completed(report) => {
                self.publish_transfer_effects(&context, &report.entries);
                if context.clear_clipboard_on_complete {
                    self.sessions.clear_clipboard(&context.session_id)?;
                }
                prior_completed.extend(report.entries);
                Ok(CoreEvent::TransferCompleted {
                    session_id: context.session_id,
                    operation: context.operation,
                    entries: prior_completed,
                    applied_to_all_policy: report.applied_to_all_policy,
                })
            }
            BatchTransferOutcome::PendingConflict {
                completed,
                conflict,
                remaining,
            } => {
                self.publish_transfer_effects(&context, &completed);
                if context.clear_clipboard_on_complete {
                    let remaining_sources: Vec<String> = remaining
                        .iter()
                        .map(|item| item.source_relative_path.clone())
                        .collect();
                    let clip_volume = self
                        .sessions
                        .volumes()
                        .persisted_volume_id(&context.source_volume_id);
                    let next_clipboard = if remaining_sources.is_empty() {
                        None
                    } else {
                        Some(SessionClipboard {
                            mode: ClipboardMode::Cut,
                            volume_id: clip_volume,
                            entries: remaining_sources,
                        })
                    };
                    self.sessions
                        .replace_clipboard_raw(&context.session_id, next_clipboard)?;
                }
                prior_completed.extend(completed);
                let completed_count = count_as_u64(prior_completed.len());
                let remaining_items = count_as_u64(remaining.len());
                let conflict_id = self.allocate_conflict_id();
                let persisted_src = self
                    .sessions
                    .volumes()
                    .persisted_volume_id(&context.source_volume_id);
                let persisted_dst = self
                    .sessions
                    .volumes()
                    .persisted_volume_id(&context.destination_volume_id);
                self.pending_conflicts.insert(
                    conflict_id.clone(),
                    PendingConflict {
                        session_id: context.session_id.clone(),
                        kind: PendingConflictKind::Transfer(PendingTransferBatch {
                            operation: context.operation,
                            clear_clipboard_on_complete: context.clear_clipboard_on_complete,
                            source_volume_id: persisted_src,
                            destination_volume_id: persisted_dst,
                            completed: prior_completed,
                            remaining,
                        }),
                    },
                );
                Ok(CoreEvent::ConflictRequired {
                    session_id: context.session_id,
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
        let volume_id = self.sessions.active_volume_id(&session_id)?;
        let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        let items: Vec<TrashItemMetadata> = self
            .sessions
            .root_for_volume(&volume_id)?
            .move_many_to_trash(&path_refs, TrashReason::Deleted)?
            .into_iter()
            .map(|mut item| {
                item.volume_id = volume_id.clone();
                item
            })
            .collect();
        let affected_paths: Vec<String> = items
            .iter()
            .map(|item| item.original_relative_path.clone())
            .collect();
        self.invalidate_image_cache_for_paths_in_volume(&volume_id, &affected_paths);
        let parent_dirs = collect_parent_directories(&affected_paths);
        self.sessions.publish_fs_change_in_volume(
            &session_id,
            &volume_id,
            FsChangeKind::MovedToTrash,
            affected_paths,
            parent_dirs,
        );
        Ok(CoreEvent::TrashItemsMoved { session_id, items })
    }

    fn handle_list_trash(&mut self, session_id: SessionId) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let mut all_items = Vec::new();
        for volume_id in self.sessions.volumes().volume_ids() {
            let root = self.sessions.root_for_volume(&volume_id)?;
            for mut item in root.list_trash()? {
                item.volume_id = volume_id.clone();
                all_items.push(item);
            }
        }
        all_items.sort_by(|left, right| {
            Reverse(left.deleted_unix_secs)
                .cmp(&Reverse(right.deleted_unix_secs))
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(CoreEvent::TrashListed {
            session_id,
            items: all_items,
        })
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

    fn flush_restore_effects(
        &mut self,
        session_id: &SessionId,
        restored_by_volume: BTreeMap<VolumeId, (Vec<String>, BTreeSet<String>)>,
    ) {
        for (volume_id, (paths, parents)) in restored_by_volume {
            self.invalidate_image_cache_for_paths_in_volume(&volume_id, &paths);
            self.sessions.publish_fs_change_in_volume(
                session_id,
                &volume_id,
                FsChangeKind::RestoredFromTrash,
                paths,
                parents.into_iter().collect(),
            );
        }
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
        let mut restored_by_volume: BTreeMap<VolumeId, (Vec<String>, BTreeSet<String>)> =
            BTreeMap::new();

        for (index, item_id) in item_ids.iter().enumerate() {
            let active_resolution = sticky_policy.map_or(next_resolution, |policy| {
                Some(ConflictResolution {
                    policy,
                    apply_to_all: true,
                })
            });

            let volume_id = self.sessions.find_trash_item_volume(item_id)?;
            let root = self.sessions.root_for_volume(&volume_id)?.clone();
            let extra_parents = root.get_trash_item(item_id).map_or_else(
                |_| Vec::new(),
                |item| missing_ancestor_parents_for_restore(&root, &item.original_relative_path),
            );

            match root.restore_from_trash(item_id, active_resolution)? {
                RestoreOutcome::Restored {
                    mut item,
                    restored_relative_path,
                    applied_policy,
                    overwritten_trash_item_id,
                } => {
                    item.volume_id = volume_id.clone();
                    if applied_policy.is_some()
                        && let Some(consumed) = next_resolution.take()
                        && consumed.apply_to_all
                    {
                        sticky_policy = Some(consumed.policy);
                    }
                    let entry = restored_by_volume.entry(volume_id).or_default();
                    entry
                        .1
                        .insert(parent_of_relative_path(&restored_relative_path));
                    for extra_parent in extra_parents {
                        entry.1.insert(extra_parent);
                    }
                    entry.0.push(restored_relative_path.clone());
                    prior_completed.push(RestoreEntryOutcome::Restored {
                        item,
                        restored_relative_path,
                        applied_policy,
                        overwritten_trash_item_id,
                    });
                }
                RestoreOutcome::Skipped {
                    mut item,
                    existing_relative_path,
                } => {
                    item.volume_id = volume_id;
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
                    self.flush_restore_effects(&session_id, restored_by_volume);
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

        self.flush_restore_effects(&session_id, restored_by_volume);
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
        let volume_id = self.sessions.find_trash_item_volume(&item_id)?;
        let original_path = self
            .sessions
            .root_for_volume(&volume_id)?
            .get_trash_item(&item_id)
            .ok()
            .map(|item| item.original_relative_path);
        self.sessions
            .root_for_volume(&volume_id)?
            .delete_trash_item_permanently(&item_id)?;
        if let Some(path) = original_path {
            self.invalidate_image_cache_for_paths_in_volume(&volume_id, &[path]);
        }
        Ok(CoreEvent::TrashItemDeletedPermanently {
            session_id,
            item_id,
        })
    }

    fn handle_empty_trash(&mut self, session_id: SessionId) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let mut removed_count: u64 = 0;
        let mut invalidated_by_volume: Vec<(VolumeId, Vec<String>)> = Vec::new();
        for volume_id in self.sessions.volumes().volume_ids() {
            let root = self.sessions.root_for_volume(&volume_id)?;
            if root.is_path_read_only("") {
                continue;
            }
            let paths: Vec<String> = root
                .list_trash()
                .unwrap_or_default()
                .into_iter()
                .map(|item| item.original_relative_path)
                .collect();
            removed_count = removed_count.saturating_add(root.empty_trash()?);
            if !paths.is_empty() {
                invalidated_by_volume.push((volume_id, paths));
            }
        }
        for (volume_id, paths) in invalidated_by_volume {
            self.invalidate_image_cache_for_paths_in_volume(&volume_id, &paths);
        }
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
            PendingConflictKind::Transfer(batch) => {
                let source_volume_id = self
                    .sessions
                    .volumes()
                    .resolve_volume_id(batch.source_volume_id.as_ref());
                let destination_volume_id = self
                    .sessions
                    .volumes()
                    .resolve_volume_id(batch.destination_volume_id.as_ref());
                let context = TransferBatchContext {
                    session_id,
                    operation: batch.operation,
                    source_volume_id,
                    destination_volume_id,
                    clear_clipboard_on_complete: batch.clear_clipboard_on_complete,
                };
                self.run_transfer_batch(
                    context,
                    batch.completed,
                    &batch.remaining,
                    ConflictActionInput::Single(resolution),
                )
            }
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

struct TransferMutationPaths {
    source_paths: Vec<String>,
    source_parents: Vec<String>,
    destination_paths: Vec<String>,
    destination_parents: Vec<String>,
}

fn collect_transfer_mutation_paths_by_side(
    entries: &[TransferEntryOutcome],
) -> TransferMutationPaths {
    let mut source_paths = Vec::new();
    let mut source_parents = BTreeSet::new();
    let mut dest_paths = Vec::new();
    let mut dest_parents = BTreeSet::new();

    for entry in entries {
        match entry {
            TransferEntryOutcome::Copied { report, .. } => {
                dest_parents.insert(parent_of_relative_path(&report.destination_relative_path));
                dest_paths.push(report.destination_relative_path.clone());
            }
            TransferEntryOutcome::Moved { report, .. } => {
                source_parents.insert(parent_of_relative_path(&report.source_relative_path));
                source_paths.push(report.source_relative_path.clone());
                dest_parents.insert(parent_of_relative_path(&report.destination_relative_path));
                dest_paths.push(report.destination_relative_path.clone());
            }
            TransferEntryOutcome::Skipped { .. } => {}
        }
    }

    TransferMutationPaths {
        source_paths,
        source_parents: source_parents.into_iter().collect(),
        destination_paths: dest_paths,
        destination_parents: dest_parents.into_iter().collect(),
    }
}

fn collect_transfer_mutation_paths(entries: &[TransferEntryOutcome]) -> (Vec<String>, Vec<String>) {
    let mutations = collect_transfer_mutation_paths_by_side(entries);
    let mut affected_paths =
        Vec::with_capacity(mutations.source_paths.len() + mutations.destination_paths.len());
    affected_paths.extend(mutations.source_paths);
    affected_paths.extend(mutations.destination_paths);
    let mut parents = BTreeSet::new();
    parents.extend(mutations.source_parents);
    parents.extend(mutations.destination_parents);
    (affected_paths, parents.into_iter().collect())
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
