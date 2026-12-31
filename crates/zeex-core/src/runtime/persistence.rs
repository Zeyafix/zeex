use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::contracts::{PcAccessTransportSettings, SessionId, ZeexError};
use crate::fs::atomic::PublishMode;
use crate::fs::confined::{
    is_symlink_or_reparse_point, open_regular_file_read, open_regular_subdir, sync_dir_handle,
};
use crate::fs::error::map_io_error;
use crate::fs::{
    INTERNAL_TEMP_DIR_NAME, MountedVolumeSpec, STREAM_COPY_BUFFER_BYTES, StorageRoot, VolumeId,
    VolumeRegistry,
};
use crate::image::ThumbnailDiskCacheSettings;
use crate::runtime::CoreRuntime;
use crate::runtime::pending::{
    PendingConflict, PendingConflictKind, PendingRestoreBatch, PendingTransferBatch,
};
use crate::runtime::text::{
    PersistedOpenTextDocument, export_open_text_documents, validate_open_text_documents,
};
use crate::session::{PersistedSessionManagerState, ValidatedSessionManagerState};
use crate::trash::{
    ConflictOperation, RestoreEntryOutcome, TransferEntryOutcome, TransferItem, TrashItemId,
};

pub const LOCAL_RUNTIME_STATE_FILE_NAME: &str = "local-runtime-state.json";
const RUNTIME_STATE_SCHEMA_VERSION: u32 = 1;
pub const MAX_RUNTIME_STATE_BYTES: u64 = 16 * 1024 * 1024;
const LOCAL_RUNTIME_STATE_REPORTED_PATH: &str = ".zeex-temp/local-runtime-state.json";
static EXTERNAL_STATE_TMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedRuntimeState {
    schema_version: u32,
    sessions: PersistedSessionManagerState,
    transport_settings: PcAccessTransportSettings,
    pending_conflicts: BTreeMap<String, PendingConflict>,
    next_conflict_sequence: u64,
    #[serde(default)]
    open_text_documents: BTreeMap<String, PersistedOpenTextDocument>,
    #[serde(default)]
    next_text_document_sequence: u64,
    #[serde(
        default,
        skip_serializing_if = "ThumbnailDiskCacheSettings::is_default"
    )]
    thumbnail_disk_cache_settings: ThumbnailDiskCacheSettings,
}

fn parse_conflict_sequence(conflict_id: &str) -> Option<u64> {
    conflict_id.strip_prefix("conflict-")?.parse::<u64>().ok()
}

fn validate_optional_trash_id(item_id: Option<&TrashItemId>) -> Result<(), ZeexError> {
    if let Some(id) = item_id {
        let _ = TrashItemId::new(id.as_str())?;
    }
    Ok(())
}

fn validate_transfer_outcome(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    outcome: &TransferEntryOutcome,
) -> Result<(), ZeexError> {
    match outcome {
        TransferEntryOutcome::Copied {
            report,
            overwritten_trash_item_id,
            ..
        } => {
            let _ = source_root.resolve_non_root(&report.source_relative_path)?;
            let _ = dest_root.resolve_non_root(&report.destination_relative_path)?;
            validate_optional_trash_id(overwritten_trash_item_id.as_ref())?;
        }
        TransferEntryOutcome::Moved {
            report,
            overwritten_trash_item_id,
            ..
        } => {
            let _ = source_root.resolve_non_root(&report.source_relative_path)?;
            let _ = dest_root.resolve_non_root(&report.destination_relative_path)?;
            validate_optional_trash_id(overwritten_trash_item_id.as_ref())?;
        }
        TransferEntryOutcome::Skipped {
            source_relative_path,
            destination_relative_path,
        } => {
            let _ = source_root.resolve_non_root(source_relative_path)?;
            let _ = dest_root.resolve_non_root(destination_relative_path)?;
        }
    }
    Ok(())
}

fn validate_restore_outcome(
    volumes: &VolumeRegistry,
    outcome: &RestoreEntryOutcome,
) -> Result<(), ZeexError> {
    match outcome {
        RestoreEntryOutcome::Restored {
            item,
            restored_relative_path,
            overwritten_trash_item_id,
            ..
        } => {
            let _ = TrashItemId::new(item.id.as_str())?;
            VolumeId::validate_str(item.volume_id.as_str())?;
            let root = volumes
                .require_root(&item.volume_id)
                .unwrap_or_else(|_| volumes.primary_root());
            let _ = root.resolve_non_root(&item.original_relative_path)?;
            let _ = root.resolve_non_root(restored_relative_path)?;
            validate_optional_trash_id(overwritten_trash_item_id.as_ref())?;
        }
        RestoreEntryOutcome::Skipped {
            item,
            existing_relative_path,
        } => {
            let _ = TrashItemId::new(item.id.as_str())?;
            VolumeId::validate_str(item.volume_id.as_str())?;
            let root = volumes
                .require_root(&item.volume_id)
                .unwrap_or_else(|_| volumes.primary_root());
            let _ = root.resolve_non_root(&item.original_relative_path)?;
            let _ = root.resolve_non_root(existing_relative_path)?;
        }
    }
    Ok(())
}

fn validate_pending_transfer_batch(
    volumes: &VolumeRegistry,
    conflict_id: &str,
    batch: PendingTransferBatch,
) -> Result<Option<PendingTransferBatch>, ZeexError> {
    if batch.operation == ConflictOperation::Restore {
        return Err(ZeexError::Internal {
            detail: format!("persisted transfer conflict {conflict_id} has restore operation"),
        });
    }
    if batch.remaining.is_empty() {
        return Err(ZeexError::Internal {
            detail: format!("persisted transfer conflict {conflict_id} has no remaining items"),
        });
    }
    if let Some(vid) = &batch.source_volume_id {
        VolumeId::validate_str(vid.as_str())?;
    }
    if let Some(vid) = &batch.destination_volume_id {
        VolumeId::validate_str(vid.as_str())?;
    }
    let source_volume_id = volumes.resolve_volume_id(batch.source_volume_id.as_ref());
    let dest_volume_id = volumes.resolve_volume_id(batch.destination_volume_id.as_ref());
    let (Ok(source_root), Ok(dest_root)) = (
        volumes.require_root(&source_volume_id),
        volumes.require_root(&dest_volume_id),
    ) else {
        return Ok(None);
    };
    for outcome in &batch.completed {
        validate_transfer_outcome(source_root, dest_root, outcome)?;
    }
    let mut normalized_remaining = Vec::with_capacity(batch.remaining.len());
    for item in batch.remaining {
        let source = source_root.resolve_non_root(&item.source_relative_path)?;
        let destination = dest_root.resolve_non_root(&item.destination_relative_path)?;
        normalized_remaining.push(TransferItem::new(
            source.relative_path().to_owned(),
            destination.relative_path().to_owned(),
        ));
    }
    let mut normalized_deferred = Vec::with_capacity(batch.deferred_source_removals.len());
    for deferred in batch.deferred_source_removals {
        let source = source_root.resolve_non_root(&deferred)?;
        normalized_deferred.push(source.relative_path().to_owned());
    }
    Ok(Some(PendingTransferBatch {
        operation: batch.operation,
        clear_clipboard_on_complete: batch.clear_clipboard_on_complete,
        source_volume_id: volumes.persisted_volume_id(&source_volume_id),
        destination_volume_id: volumes.persisted_volume_id(&dest_volume_id),
        completed: batch.completed,
        remaining: normalized_remaining,
        deferred_source_removals: normalized_deferred,
    }))
}

fn validate_pending_restore_batch(
    volumes: &VolumeRegistry,
    conflict_id: &str,
    batch: PendingRestoreBatch,
) -> Result<PendingRestoreBatch, ZeexError> {
    if batch.remaining_item_ids.is_empty() {
        return Err(ZeexError::Internal {
            detail: format!("persisted restore conflict {conflict_id} has no remaining items"),
        });
    }
    for outcome in &batch.completed {
        validate_restore_outcome(volumes, outcome)?;
    }
    let mut seen = BTreeSet::new();
    for item_id in &batch.remaining_item_ids {
        let _ = TrashItemId::new(item_id.as_str())?;
        if !seen.insert(item_id.as_str().to_owned()) {
            return Err(ZeexError::Internal {
                detail: format!(
                    "persisted restore conflict {conflict_id} contains duplicate trash item {}",
                    item_id.as_str()
                ),
            });
        }
    }
    Ok(batch)
}

fn validate_pending_conflicts(
    volumes: &VolumeRegistry,
    validated_sessions: &ValidatedSessionManagerState,
    raw_conflicts: BTreeMap<String, PendingConflict>,
    initial_sequence: u64,
) -> Result<(BTreeMap<String, PendingConflict>, u64), ZeexError> {
    let mut max_sequence = initial_sequence;
    let mut validated = BTreeMap::new();

    for (conflict_id, pending) in raw_conflicts {
        if conflict_id.trim().is_empty() {
            return Err(ZeexError::Internal {
                detail: String::from("persisted conflict identifier must not be empty"),
            });
        }
        let _ = SessionId::new(pending.session_id.as_str())?;
        if !validated_sessions.contains_session(&pending.session_id) {
            return Err(ZeexError::Internal {
                detail: format!(
                    "persisted conflict {conflict_id} references unknown session {}",
                    pending.session_id
                ),
            });
        }
        if let Some(seq) = parse_conflict_sequence(&conflict_id) {
            max_sequence = max_sequence.max(seq);
        }

        let validated_kind = match pending.kind {
            PendingConflictKind::Transfer(batch) => {
                let Some(valid_batch) =
                    validate_pending_transfer_batch(volumes, &conflict_id, batch)?
                else {
                    continue;
                };
                PendingConflictKind::Transfer(valid_batch)
            }
            PendingConflictKind::Restore(batch) => PendingConflictKind::Restore(
                validate_pending_restore_batch(volumes, &conflict_id, batch)?,
            ),
        };
        validated.insert(
            conflict_id,
            PendingConflict {
                session_id: pending.session_id,
                kind: validated_kind,
            },
        );
    }

    Ok((validated, max_sequence))
}

fn open_existing_internal_temp_dir(
    root: &StorageRoot,
) -> Result<Option<cap_std::fs::Dir>, ZeexError> {
    match root.root_dir().symlink_metadata(INTERNAL_TEMP_DIR_NAME) {
        Ok(meta) => {
            if is_symlink_or_reparse_point(&meta) || !meta.is_dir() {
                return Err(ZeexError::InvalidPath {
                    path: INTERNAL_TEMP_DIR_NAME.to_owned(),
                    reason: String::from("internal temp path is not a regular directory"),
                });
            }
            let dir = open_regular_subdir(
                root.root_dir(),
                INTERNAL_TEMP_DIR_NAME,
                INTERNAL_TEMP_DIR_NAME,
                "internal temp path is not a regular directory",
            )?;
            Ok(Some(dir))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(map_io_error(INTERNAL_TEMP_DIR_NAME, &error)),
    }
}

fn read_persisted_state_bytes(root: &StorageRoot) -> Result<Option<Vec<u8>>, ZeexError> {
    let Some(temp_dir) = open_existing_internal_temp_dir(root)? else {
        return Ok(None);
    };
    match temp_dir.symlink_metadata(LOCAL_RUNTIME_STATE_FILE_NAME) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(map_io_error(LOCAL_RUNTIME_STATE_REPORTED_PATH, &error)),
    }

    let file = open_regular_file_read(
        &temp_dir,
        LOCAL_RUNTIME_STATE_FILE_NAME,
        LOCAL_RUNTIME_STATE_REPORTED_PATH,
    )?;
    let mut bytes = Vec::new();
    let mut limited = file.take(MAX_RUNTIME_STATE_BYTES.saturating_add(1));
    limited
        .read_to_end(&mut bytes)
        .map_err(|error| map_io_error(LOCAL_RUNTIME_STATE_REPORTED_PATH, &error))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_RUNTIME_STATE_BYTES {
        return Err(ZeexError::Internal {
            detail: String::from("persisted runtime state exceeds maximum allowed size"),
        });
    }
    Ok(Some(bytes))
}

fn write_persisted_state_bytes(root: &StorageRoot, bytes: &[u8]) -> Result<(), ZeexError> {
    let temp_dir = root.ensure_internal_temp_dir_handle()?;
    let mut cursor = bytes;
    let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];
    let _ = root.atomic_write_into_dir(
        &temp_dir,
        LOCAL_RUNTIME_STATE_FILE_NAME,
        LOCAL_RUNTIME_STATE_REPORTED_PATH,
        &mut cursor,
        &mut buffer,
        PublishMode::ReplaceExisting,
    )?;
    Ok(())
}

fn remove_persisted_state_file(root: &StorageRoot) -> Result<(), ZeexError> {
    let Some(temp_dir) = open_existing_internal_temp_dir(root)? else {
        return Ok(());
    };
    match temp_dir.symlink_metadata(LOCAL_RUNTIME_STATE_FILE_NAME) {
        Ok(meta) => {
            if is_symlink_or_reparse_point(&meta) || meta.is_dir() {
                return Err(ZeexError::InvalidPath {
                    path: LOCAL_RUNTIME_STATE_REPORTED_PATH.to_owned(),
                    reason: String::from("persisted runtime state path is not a regular file"),
                });
            }
            temp_dir
                .remove_file(LOCAL_RUNTIME_STATE_FILE_NAME)
                .map_err(|error| map_io_error(LOCAL_RUNTIME_STATE_REPORTED_PATH, &error))?;
            sync_dir_handle(&temp_dir, LOCAL_RUNTIME_STATE_REPORTED_PATH)?;
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(map_io_error(LOCAL_RUNTIME_STATE_REPORTED_PATH, &error)),
    }
}

fn read_external_state_bytes(state_dir: &Path) -> Result<Option<Vec<u8>>, ZeexError> {
    let state_path = state_dir.join(LOCAL_RUNTIME_STATE_FILE_NAME);
    let reported = state_path.display().to_string();
    let meta = match fs::symlink_metadata(&state_path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(map_io_error(&reported, &error)),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(ZeexError::InvalidPath {
            path: reported,
            reason: String::from("persisted runtime state path is not a regular file"),
        });
    }
    let file = File::open(&state_path).map_err(|error| map_io_error(&reported, &error))?;
    let mut bytes = Vec::new();
    file.take(MAX_RUNTIME_STATE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| map_io_error(&reported, &error))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_RUNTIME_STATE_BYTES {
        return Err(ZeexError::Internal {
            detail: String::from("persisted runtime state exceeds maximum allowed size"),
        });
    }
    Ok(Some(bytes))
}

fn write_external_state_bytes(state_dir: &Path, bytes: &[u8]) -> Result<(), ZeexError> {
    let reported_dir = state_dir.display().to_string();
    fs::create_dir_all(state_dir).map_err(|error| map_io_error(&reported_dir, &error))?;
    let seq = EXTERNAL_STATE_TMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        "{LOCAL_RUNTIME_STATE_FILE_NAME}.tmp.{}-{seq}",
        std::process::id()
    );
    let tmp_path = state_dir.join(tmp_name);
    let final_path = state_dir.join(LOCAL_RUNTIME_STATE_FILE_NAME);
    let reported = final_path.display().to_string();
    let write_res = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(map_io_error(&reported, &error));
    }
    if let Err(error) = fs::rename(&tmp_path, &final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(map_io_error(&reported, &error));
    }
    if let Ok(dir_handle) = File::open(state_dir) {
        let _ = dir_handle.sync_all();
    }
    Ok(())
}

fn remove_external_state_file(state_dir: &Path) -> Result<(), ZeexError> {
    let state_path = state_dir.join(LOCAL_RUNTIME_STATE_FILE_NAME);
    let reported = state_path.display().to_string();
    match fs::symlink_metadata(&state_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || meta.is_dir() {
                return Err(ZeexError::InvalidPath {
                    path: reported,
                    reason: String::from("persisted runtime state path is not a regular file"),
                });
            }
            fs::remove_file(&state_path).map_err(|error| map_io_error(&reported, &error))?;
            if let Ok(dir_handle) = File::open(state_dir) {
                let _ = dir_handle.sync_all();
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(map_io_error(&reported, &error)),
    }
}

impl CoreRuntime {
    pub fn open_with_state_dir(
        storage_root: impl AsRef<Path>,
        state_dir: impl Into<PathBuf>,
    ) -> Result<Self, ZeexError> {
        let mut runtime = Self::open(storage_root)?;
        runtime.state_dir = Some(state_dir.into());
        Ok(runtime)
    }

    pub fn open_volumes_with_state_dir(
        specs: Vec<MountedVolumeSpec>,
        state_dir: impl Into<PathBuf>,
    ) -> Result<Self, ZeexError> {
        let mut runtime = Self::open_volumes(specs)?;
        runtime.state_dir = Some(state_dir.into());
        Ok(runtime)
    }

    #[must_use]
    pub const fn has_state_dir(&self) -> bool {
        self.state_dir.is_some()
    }

    pub fn persist_if_configured(&self) -> Result<(), ZeexError> {
        if self.state_dir.is_some() {
            self.save_persisted_state()?;
        }
        Ok(())
    }

    pub fn load_persisted_state_or_recover(&mut self) -> Result<bool, ZeexError> {
        if let Ok(loaded) = self.load_persisted_state() {
            Ok(loaded)
        } else {
            let _ = self.clear_persisted_state();
            Ok(false)
        }
    }

    pub fn try_open_exclusive(storage_root: impl AsRef<Path>) -> Result<Option<Self>, ZeexError> {
        let mut runtime = Self::open(storage_root)?;
        let dir = runtime.root().ensure_internal_temp_dir_handle()?;
        let path = ".zeex-temp/local-runtime.lock";
        let Some(lock) =
            crate::fs::lock::FileLock::try_acquire(&dir, "local-runtime.lock", path, true)?
        else {
            return Ok(None);
        };
        runtime.state_lock = Some(lock);
        runtime.load_persisted_state()?;
        Ok(Some(runtime))
    }

    pub fn try_open_volumes_exclusive(
        specs: Vec<MountedVolumeSpec>,
    ) -> Result<Option<Self>, ZeexError> {
        let mut runtime = Self::open_volumes(specs)?;
        let dir = runtime.root().ensure_internal_temp_dir_handle()?;
        let path = ".zeex-temp/local-runtime.lock";
        let Some(lock) =
            crate::fs::lock::FileLock::try_acquire(&dir, "local-runtime.lock", path, true)?
        else {
            return Ok(None);
        };
        runtime.state_lock = Some(lock);
        runtime.load_persisted_state()?;
        Ok(Some(runtime))
    }

    pub fn open_persisted(storage_root: impl AsRef<Path>) -> Result<Self, ZeexError> {
        let mut runtime = Self::open(storage_root)?;
        let _ = runtime.load_persisted_state()?;
        Ok(runtime)
    }

    pub fn open_volumes_persisted(specs: Vec<MountedVolumeSpec>) -> Result<Self, ZeexError> {
        let mut runtime = Self::open_volumes(specs)?;
        let _ = runtime.load_persisted_state()?;
        Ok(runtime)
    }

    pub fn load_persisted_state(&mut self) -> Result<bool, ZeexError> {
        let raw_bytes = match &self.state_dir {
            Some(dir) => read_external_state_bytes(dir)?,
            None => read_persisted_state_bytes(self.root())?,
        };
        let Some(bytes) = raw_bytes else {
            return Ok(false);
        };
        let parsed: PersistedRuntimeState =
            serde_json::from_slice(&bytes).map_err(|error| ZeexError::Internal {
                detail: format!("failed to parse persisted runtime state: {error}"),
            })?;
        if parsed.schema_version != RUNTIME_STATE_SCHEMA_VERSION {
            return Err(ZeexError::Internal {
                detail: format!(
                    "unsupported persisted runtime state schema version: {}",
                    parsed.schema_version
                ),
            });
        }
        parsed.transport_settings.validate()?;
        parsed.thumbnail_disk_cache_settings.validate()?;
        let validated_sessions = self.sessions.validate_persisted_state(parsed.sessions)?;
        let (validated_conflicts, next_conflict_sequence) = validate_pending_conflicts(
            self.sessions.volumes(),
            &validated_sessions,
            parsed.pending_conflicts,
            parsed.next_conflict_sequence,
        )?;
        let (validated_text_documents, next_text_document_sequence) = validate_open_text_documents(
            self.sessions.volumes(),
            &validated_sessions,
            parsed.open_text_documents,
            parsed.next_text_document_sequence,
        )?;

        self.sessions.apply_validated_state(validated_sessions);
        let valid_docs: std::collections::BTreeSet<(String, String)> = validated_text_documents
            .iter()
            .map(|(doc_id, entry)| (entry.session_id.as_str().to_owned(), doc_id.clone()))
            .collect();
        self.sessions.reconcile_open_text_documents(&valid_docs);
        self.transport_settings = parsed.transport_settings;
        self.thumbnail_disk_cache_settings = parsed.thumbnail_disk_cache_settings;
        let _ = self
            .image_engine
            .update_thumbnail_disk_cache_settings(parsed.thumbnail_disk_cache_settings);
        self.pending_conflicts = validated_conflicts;
        self.next_conflict_sequence = next_conflict_sequence;
        self.open_text_documents = validated_text_documents;
        self.next_text_document_sequence = next_text_document_sequence;
        Ok(true)
    }

    pub fn prepare_persisted_state_write(&self) -> Result<Option<PersistedStateWrite>, ZeexError> {
        if self.state_dir.is_none() {
            return Ok(None);
        }
        let encoded = self.encode_persisted_state_bytes()?;
        Ok(Some(PersistedStateWrite {
            state_dir: self.state_dir.clone(),
            root: self.root().clone(),
            bytes: encoded,
        }))
    }

    fn encode_persisted_state_bytes(&self) -> Result<Vec<u8>, ZeexError> {
        let state = PersistedRuntimeState {
            schema_version: RUNTIME_STATE_SCHEMA_VERSION,
            sessions: self.sessions.export_persisted_state(),
            transport_settings: self.transport_settings.clone(),
            pending_conflicts: self.pending_conflicts.clone(),
            next_conflict_sequence: self.next_conflict_sequence,
            open_text_documents: export_open_text_documents(
                self.sessions.volumes(),
                &self.open_text_documents,
            ),
            next_text_document_sequence: self.next_text_document_sequence,
            thumbnail_disk_cache_settings: self.thumbnail_disk_cache_settings,
        };
        let encoded = serde_json::to_vec_pretty(&state).map_err(|error| ZeexError::Internal {
            detail: format!("failed to serialize persisted runtime state: {error}"),
        })?;
        if u64::try_from(encoded.len()).unwrap_or(u64::MAX) > MAX_RUNTIME_STATE_BYTES {
            return Err(ZeexError::ResourceLimitExceeded {
                resource: String::from("persistedRuntimeState"),
                limit_bytes: MAX_RUNTIME_STATE_BYTES,
                reason: format!(
                    "persisted runtime state size ({} bytes) exceeds maximum allowed size of {MAX_RUNTIME_STATE_BYTES} bytes; close open text documents first",
                    encoded.len()
                ),
            });
        }
        Ok(encoded)
    }

    pub fn save_persisted_state(&self) -> Result<(), ZeexError> {
        let encoded = self.encode_persisted_state_bytes()?;
        match &self.state_dir {
            Some(dir) => write_external_state_bytes(dir, &encoded),
            None => write_persisted_state_bytes(self.root(), &encoded),
        }
    }

    pub fn clear_persisted_state(&self) -> Result<(), ZeexError> {
        match &self.state_dir {
            Some(dir) => remove_external_state_file(dir),
            None => remove_persisted_state_file(self.root()),
        }
    }
}

#[derive(Debug)]
pub struct PersistedStateWrite {
    state_dir: Option<PathBuf>,
    root: StorageRoot,
    bytes: Vec<u8>,
}

impl PersistedStateWrite {
    pub fn commit(self) -> Result<(), ZeexError> {
        match &self.state_dir {
            Some(dir) => write_external_state_bytes(dir, &self.bytes),
            None => write_persisted_state_bytes(&self.root, &self.bytes),
        }
    }
}
