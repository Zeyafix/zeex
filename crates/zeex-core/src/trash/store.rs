use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use cap_std::fs::{Dir, Metadata as CapMetadata};

use crate::contracts::{ConflictPolicy, ConflictResolution, ZeexError};
use crate::fs::atomic::PublishMode;
use crate::fs::confined::{
    clone_dir, ensure_regular_subdir, inspect_regular_subdir, is_segment_path_same_or_descendant,
    is_symlink_or_reparse_point, open_confined_dir, open_confined_dir_owned,
    open_parent_for_segments, open_regular_file_read, open_regular_subdir,
    remove_regular_entry_in_dir, sync_dir_handle,
};
use crate::fs::error::map_io_error;
use crate::fs::metadata::kind_from_cap_metadata;
use crate::fs::operations::{ConfinedEntryTarget, ConfinedMoveError};
use crate::fs::path::{StorageRoot, ValidatedPath, parse_non_root_segments};
use crate::fs::{INTERNAL_TRASH_DIR_NAME, STREAM_COPY_BUFFER_BYTES};
use crate::trash::types::{
    ConflictOperation, ConflictPrompt, RestoreOutcome, TrashItemId, TrashItemMetadata, TrashReason,
};

const TRASH_ITEMS_SUBDIR: &str = "items";
const TRASH_META_SUBDIR: &str = "meta";
const MAX_TRASH_ID_ATTEMPTS: usize = 64;
const MAX_TRASH_METADATA_BYTES: u64 = 1024 * 1024;

static TRASH_ITEM_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static TRASH_COORDINATORS: OnceLock<Mutex<HashMap<PathBuf, Weak<TrashStoreCoordinator>>>> =
    OnceLock::new();

#[derive(Debug, Default)]
pub(crate) struct TrashCoordinatorState {
    active_transactions: HashSet<String>,
}

#[derive(Debug, Default)]
pub(crate) struct TrashStoreCoordinator {
    state: Mutex<TrashCoordinatorState>,
}

impl TrashStoreCoordinator {
    pub(crate) fn for_root(canonical_root: &Path) -> Arc<Self> {
        let registry = TRASH_COORDINATORS.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = match registry.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = guard.get(canonical_root).and_then(Weak::upgrade) {
            return existing;
        }
        let coordinator = Arc::new(Self::default());
        guard.insert(canonical_root.to_path_buf(), Arc::downgrade(&coordinator));
        coordinator
    }

    fn lock_state(&self) -> MutexGuard<'_, TrashCoordinatorState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

#[derive(Debug)]
struct ActiveTrashTransaction {
    coordinator: Arc<TrashStoreCoordinator>,
    item_id: String,
}

impl Drop for ActiveTrashTransaction {
    fn drop(&mut self) {
        let mut state = self.coordinator.lock_state();
        state.active_transactions.remove(&self.item_id);
    }
}

enum TrashPayloadStatus {
    Committed(CapMetadata),
    InFlight,
    OrphanRemoved,
}

#[cfg(test)]
type ReconcileHook = Box<dyn FnMut(&str)>;

#[cfg(test)]
type SweepHook = Box<dyn FnMut()>;

#[cfg(test)]
thread_local! {
    static BEFORE_RECONCILE_LOCK_HOOK: std::cell::RefCell<Option<ReconcileHook>> =
        std::cell::RefCell::new(None);
    static BEFORE_EMPTY_TRASH_SWEEP_HOOK: std::cell::RefCell<Option<SweepHook>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
#[derive(Debug)]
struct ScopedReconcileHookGuard;

#[cfg(test)]
impl ScopedReconcileHookGuard {
    fn install<F>(hook: F) -> Self
    where
        F: FnMut(&str) + 'static,
    {
        BEFORE_RECONCILE_LOCK_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(hook));
        });
        Self
    }
}

#[cfg(test)]
impl Drop for ScopedReconcileHookGuard {
    fn drop(&mut self) {
        BEFORE_RECONCILE_LOCK_HOOK.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

#[cfg(test)]
#[derive(Debug)]
struct ScopedEmptyTrashSweepHookGuard;

#[cfg(test)]
impl ScopedEmptyTrashSweepHookGuard {
    fn install<F>(hook: F) -> Self
    where
        F: FnMut() + 'static,
    {
        BEFORE_EMPTY_TRASH_SWEEP_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(hook));
        });
        Self
    }
}

#[cfg(test)]
impl Drop for ScopedEmptyTrashSweepHookGuard {
    fn drop(&mut self) {
        BEFORE_EMPTY_TRASH_SWEEP_HOOK.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

#[cfg(test)]
fn notify_before_reconcile_lock(item_id: &str) {
    BEFORE_RECONCILE_LOCK_HOOK.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(hook) = guard.as_mut() {
            hook(item_id);
        }
    });
}

#[cfg(test)]
fn notify_before_empty_trash_leftover_sweep() {
    BEFORE_EMPTY_TRASH_SWEEP_HOOK.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(hook) = guard.as_mut() {
            hook();
        }
    });
}

struct PreparedTrashMove {
    tx_guard: ActiveTrashTransaction,
    dirs: TrashDirectories,
    from_parent: Dir,
    from_leaf: String,
    from_owned: Vec<String>,
    from_relative: String,
    meta_file_name: String,
    metadata: TrashItemMetadata,
}

fn cleanup_uncommitted_trash_move(
    dirs: &TrashDirectories,
    from_parent: &Dir,
    from_leaf: &str,
    id: &TrashItemId,
    meta_file_name: &str,
) {
    match dirs.items_dir.symlink_metadata(id.as_str()) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let _ = remove_regular_entry_in_dir(&dirs.meta_dir, meta_file_name, id.as_str());
            let _ = sync_dir_handle(&dirs.meta_dir, id.as_str());
        }
        Ok(_) => {
            if from_parent.symlink_metadata(from_leaf).is_ok()
                && remove_regular_entry_in_dir(&dirs.items_dir, id.as_str(), id.as_str()).is_ok()
            {
                let _ = sync_dir_handle(&dirs.items_dir, id.as_str());
                let _ = remove_regular_entry_in_dir(&dirs.meta_dir, meta_file_name, id.as_str());
                let _ = sync_dir_handle(&dirs.meta_dir, id.as_str());
            }
        }
        Err(_) => {}
    }
}

#[derive(Debug)]
pub(crate) struct TrashDirectories {
    items_dir: Dir,
    meta_dir: Dir,
}

struct CreatedParentDir {
    parent_dir: Dir,
    name: String,
}

struct RestoreConflictContext<'a> {
    dirs: &'a TrashDirectories,
    meta_file_name: &'a str,
    payload_meta: &'a CapMetadata,
    target: &'a ValidatedPath,
    target_leaf: &'a str,
    existing_meta: &'a CapMetadata,
}

impl TrashDirectories {
    fn meta_file_name(id: &TrashItemId) -> String {
        format!("{}.json", id.as_str())
    }

    fn item_segments(id: &TrashItemId) -> Vec<String> {
        vec![
            INTERNAL_TRASH_DIR_NAME.to_owned(),
            TRASH_ITEMS_SUBDIR.to_owned(),
            id.as_str().to_owned(),
        ]
    }
}

fn owned_segments(segments: &[&str]) -> Vec<String> {
    segments
        .iter()
        .map(|segment| (*segment).to_owned())
        .collect()
}

fn compute_entry_size_bytes_confined(
    parent_dir: &Dir,
    leaf: &str,
    metadata: &CapMetadata,
    reported_path: &str,
) -> Result<u64, ZeexError> {
    if is_symlink_or_reparse_point(metadata) {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("path escapes storage root through symlink or mount"),
        });
    }
    if !metadata.is_dir() {
        return Ok(metadata.len());
    }

    let root_dir = open_regular_subdir(
        parent_dir,
        leaf,
        reported_path,
        "target path is not a directory",
    )?;
    let mut total_bytes: u64 = 0;
    let mut stack: Vec<Vec<String>> = vec![Vec::new()];

    while let Some(sub_segments) = stack.pop() {
        let current_dir = open_confined_dir_owned(
            &root_dir,
            &sub_segments,
            reported_path,
            "target path is not a directory",
        )?;
        let entries = current_dir
            .entries()
            .map_err(|error| map_io_error(reported_path, &error))?;
        for entry_result in entries {
            let entry = entry_result.map_err(|error| map_io_error(reported_path, &error))?;
            let entry_name =
                entry
                    .file_name()
                    .into_string()
                    .map_err(|_| ZeexError::InvalidPath {
                        path: reported_path.to_owned(),
                        reason: String::from("directory contains an entry with a non-UTF-8 name"),
                    })?;
            let entry_meta = current_dir
                .symlink_metadata(&entry_name)
                .map_err(|error| map_io_error(reported_path, &error))?;
            if is_symlink_or_reparse_point(&entry_meta) {
                return Err(ZeexError::InvalidPath {
                    path: reported_path.to_owned(),
                    reason: String::from("path escapes storage root through symlink or mount"),
                });
            }
            if entry_meta.is_dir() {
                let mut child_segments = sub_segments.clone();
                child_segments.push(entry_name);
                stack.push(child_segments);
            } else if entry_meta.is_file() {
                total_bytes = total_bytes.saturating_add(entry_meta.len());
            }
        }
    }

    Ok(total_bytes)
}

fn read_trash_metadata_file(
    meta_dir: &Dir,
    file_name: &str,
    expected_id: &str,
) -> Result<TrashItemMetadata, ZeexError> {
    let file = open_regular_file_read(meta_dir, file_name, expected_id)?;
    let mut raw_bytes = Vec::new();
    file.take(MAX_TRASH_METADATA_BYTES.saturating_add(1))
        .read_to_end(&mut raw_bytes)
        .map_err(|error| map_io_error(expected_id, &error))?;
    if u64::try_from(raw_bytes.len()).is_ok_and(|len| len > MAX_TRASH_METADATA_BYTES) {
        return Err(ZeexError::Internal {
            detail: format!("trash metadata file exceeds size limit for {expected_id}"),
        });
    }
    let metadata: TrashItemMetadata =
        serde_json::from_slice(&raw_bytes).map_err(|error| ZeexError::Internal {
            detail: format!("failed to parse trash metadata for {expected_id}: {error}"),
        })?;
    TrashItemId::validate_str(metadata.id.as_str())?;
    if metadata.id.as_str() != expected_id {
        return Err(ZeexError::Internal {
            detail: format!(
                "trash metadata identifier mismatch: expected {expected_id}, found {}",
                metadata.id
            ),
        });
    }
    Ok(metadata)
}

fn cleanup_created_parents(created_parents: &[CreatedParentDir]) {
    for created in created_parents.iter().rev() {
        let _ = created.parent_dir.remove_dir(&created.name);
    }
}

fn reserve_trash_item_id(
    coordinator: &Arc<TrashStoreCoordinator>,
    dirs: &TrashDirectories,
) -> Result<(TrashItemId, u64, ActiveTrashTransaction), ZeexError> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = duration.as_secs();
    let nanos = duration.subsec_nanos();
    let pid = process::id();

    let mut state = coordinator.lock_state();
    for _ in 0..MAX_TRASH_ID_ATTEMPTS {
        let sequence = TRASH_ITEM_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let raw_id = format!("trash-{secs:016x}-{nanos:08x}-{sequence:016x}-{pid:08x}");
        let id = TrashItemId::new(raw_id)?;
        if state.active_transactions.contains(id.as_str()) {
            continue;
        }
        let item_missing = matches!(
            dirs.items_dir.symlink_metadata(id.as_str()),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        );
        let meta_file_name = TrashDirectories::meta_file_name(&id);
        let meta_missing = matches!(
            dirs.meta_dir.symlink_metadata(&meta_file_name),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        );
        if item_missing && meta_missing {
            state.active_transactions.insert(id.as_str().to_owned());
            let tx_guard = ActiveTrashTransaction {
                coordinator: Arc::clone(coordinator),
                item_id: id.as_str().to_owned(),
            };
            return Ok((id, secs, tx_guard));
        }
    }

    Err(ZeexError::Internal {
        detail: String::from("exhausted attempts to allocate unique trash item identifier"),
    })
}

impl StorageRoot {
    fn ensure_trash_directories(&self) -> Result<TrashDirectories, ZeexError> {
        let trash_root = ensure_regular_subdir(
            self.root_dir(),
            INTERNAL_TRASH_DIR_NAME,
            INTERNAL_TRASH_DIR_NAME,
            "internal trash path is not a regular directory",
        )?;
        let items_reported = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_ITEMS_SUBDIR}");
        let meta_reported = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_META_SUBDIR}");
        let items_dir = ensure_regular_subdir(
            &trash_root,
            TRASH_ITEMS_SUBDIR,
            &items_reported,
            "internal trash path is not a regular directory",
        )?;
        let meta_dir = ensure_regular_subdir(
            &trash_root,
            TRASH_META_SUBDIR,
            &meta_reported,
            "internal trash path is not a regular directory",
        )?;
        Ok(TrashDirectories {
            items_dir,
            meta_dir,
        })
    }

    fn existing_trash_directories(&self) -> Result<Option<TrashDirectories>, ZeexError> {
        let Some(trash_root) = inspect_regular_subdir(
            self.root_dir(),
            INTERNAL_TRASH_DIR_NAME,
            INTERNAL_TRASH_DIR_NAME,
            "internal trash path is not a regular directory",
        )?
        else {
            return Ok(None);
        };
        let items_reported = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_ITEMS_SUBDIR}");
        let meta_reported = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_META_SUBDIR}");
        let Some(items_dir) = inspect_regular_subdir(
            &trash_root,
            TRASH_ITEMS_SUBDIR,
            &items_reported,
            "internal trash path is not a regular directory",
        )?
        else {
            return Ok(None);
        };
        let Some(meta_dir) = inspect_regular_subdir(
            &trash_root,
            TRASH_META_SUBDIR,
            &meta_reported,
            "internal trash path is not a regular directory",
        )?
        else {
            return Ok(None);
        };
        Ok(Some(TrashDirectories {
            items_dir,
            meta_dir,
        }))
    }

    fn write_trash_metadata_atomically(
        &self,
        meta_dir: &Dir,
        meta_file_name: &str,
        metadata: &TrashItemMetadata,
    ) -> Result<(), ZeexError> {
        let encoded = serde_json::to_vec_pretty(metadata).map_err(|error| ZeexError::Internal {
            detail: format!("failed to serialize trash metadata: {error}"),
        })?;
        let mut cursor = encoded.as_slice();
        let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];
        let _ = self.atomic_write_into_dir(
            meta_dir,
            meta_file_name,
            metadata.id.as_str(),
            &mut cursor,
            &mut buffer,
            PublishMode::CreateNewOnly,
        )?;
        Ok(())
    }

    fn prepare_trash_metadata(
        &self,
        validated: &ValidatedPath,
        reason: TrashReason,
    ) -> Result<PreparedTrashMove, ZeexError> {
        let fresh = self.ensure_owned_non_root(validated)?;
        let from_segments = parse_non_root_segments(fresh.relative_path())?;
        let (from_parent, from_leaf) =
            open_parent_for_segments(self.root_dir(), &from_segments, fresh.relative_path())?;
        let source_meta = from_parent
            .symlink_metadata(&from_leaf)
            .map_err(|error| map_io_error(fresh.relative_path(), &error))?;
        if is_symlink_or_reparse_point(&source_meta) {
            return Err(ZeexError::InvalidPath {
                path: fresh.relative_path().to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }
        let original_name = from_leaf.clone();
        let kind = kind_from_cap_metadata(&source_meta);
        let size_bytes = compute_entry_size_bytes_confined(
            &from_parent,
            &from_leaf,
            &source_meta,
            fresh.relative_path(),
        )?;

        let dirs = self.ensure_trash_directories()?;
        let (id, deleted_unix_secs, tx_guard) =
            reserve_trash_item_id(self.trash_coordinator(), &dirs)?;
        let meta_file_name = TrashDirectories::meta_file_name(&id);
        let from_owned = owned_segments(&from_segments);

        let metadata = TrashItemMetadata {
            id: id.clone(),
            original_relative_path: fresh.relative_path().to_owned(),
            original_name,
            kind,
            size_bytes,
            deleted_unix_secs,
            reason,
        };

        if let Err(error) =
            self.write_trash_metadata_atomically(&dirs.meta_dir, &meta_file_name, &metadata)
        {
            let _ = remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, id.as_str());
            let _ = sync_dir_handle(&dirs.meta_dir, id.as_str());
            return Err(error);
        }

        Ok(PreparedTrashMove {
            tx_guard,
            dirs,
            from_parent,
            from_leaf,
            from_owned,
            from_relative: fresh.relative_path().to_owned(),
            meta_file_name,
            metadata,
        })
    }

    fn commit_trash_move(
        &self,
        prepared: PreparedTrashMove,
    ) -> Result<TrashItemMetadata, ZeexError> {
        let PreparedTrashMove {
            tx_guard,
            dirs,
            from_parent,
            from_leaf,
            from_owned,
            from_relative,
            meta_file_name,
            metadata,
        } = prepared;

        let to_owned = TrashDirectories::item_segments(&metadata.id);
        let from_target = ConfinedEntryTarget {
            parent_dir: &from_parent,
            leaf: &from_leaf,
            segments: &from_owned,
            reported_path: &from_relative,
        };
        let to_target = ConfinedEntryTarget {
            parent_dir: &dirs.items_dir,
            leaf: metadata.id.as_str(),
            segments: &to_owned,
            reported_path: metadata.id.as_str(),
        };

        let result = match self.move_entry_between_dirs(&from_target, &to_target) {
            Ok(()) => Ok(metadata),
            Err(ConfinedMoveError::SourceIntact(move_error)) => {
                cleanup_uncommitted_trash_move(
                    &dirs,
                    &from_parent,
                    &from_leaf,
                    &metadata.id,
                    &meta_file_name,
                );
                Err(move_error)
            }
            Err(ConfinedMoveError::DestinationPublished(move_error)) => Err(move_error),
        };
        drop(tx_guard);
        result
    }

    fn move_validated_to_trash(
        &self,
        validated: &ValidatedPath,
        reason: TrashReason,
    ) -> Result<TrashItemMetadata, ZeexError> {
        let prepared = self.prepare_trash_metadata(validated, reason)?;
        self.commit_trash_move(prepared)
    }

    pub(crate) fn rollback_trashed_entry(
        &self,
        trashed: &TrashItemMetadata,
    ) -> Result<(), ZeexError> {
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: trashed.id.as_str().to_owned(),
            });
        };
        let target = self.resolve_non_root(&trashed.original_relative_path)?;
        let to_segments = parse_non_root_segments(target.relative_path())?;
        let (to_parent, to_leaf) =
            open_parent_for_segments(self.root_dir(), &to_segments, target.relative_path())?;
        match to_parent.symlink_metadata(&to_leaf) {
            Ok(meta) => {
                if is_symlink_or_reparse_point(&meta) {
                    return Err(ZeexError::InvalidPath {
                        path: target.relative_path().to_owned(),
                        reason: String::from("path escapes storage root through symlink or mount"),
                    });
                }
                return Err(ZeexError::AlreadyExists {
                    path: target.relative_path().to_owned(),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(map_io_error(target.relative_path(), &error)),
        }

        let from_owned = TrashDirectories::item_segments(&trashed.id);
        let to_owned = owned_segments(&to_segments);
        let from_target = ConfinedEntryTarget {
            parent_dir: &dirs.items_dir,
            leaf: trashed.id.as_str(),
            segments: &from_owned,
            reported_path: trashed.id.as_str(),
        };
        let to_target = ConfinedEntryTarget {
            parent_dir: &to_parent,
            leaf: &to_leaf,
            segments: &to_owned,
            reported_path: target.relative_path(),
        };

        self.move_entry_between_dirs(&from_target, &to_target)
            .map_err(ConfinedMoveError::into_error)?;
        let _ = dirs
            .meta_dir
            .remove_file(TrashDirectories::meta_file_name(&trashed.id));
        sync_dir_handle(&dirs.meta_dir, trashed.id.as_str())?;
        Ok(())
    }

    fn ensure_missing_parents_for_restore(
        &self,
        parent_segments: &[&str],
        reported_target: &str,
    ) -> Result<(Dir, Vec<CreatedParentDir>), ZeexError> {
        let mut current_dir = clone_dir(self.root_dir(), reported_target)?;
        let mut created_parents = Vec::new();

        for segment in parent_segments {
            match current_dir.symlink_metadata(segment) {
                Ok(meta) => {
                    if is_symlink_or_reparse_point(&meta) {
                        cleanup_created_parents(&created_parents);
                        return Err(ZeexError::InvalidPath {
                            path: reported_target.to_owned(),
                            reason: String::from(
                                "path escapes storage root through symlink or mount",
                            ),
                        });
                    }
                    if !meta.is_dir() {
                        cleanup_created_parents(&created_parents);
                        return Err(ZeexError::InvalidPath {
                            path: reported_target.to_owned(),
                            reason: String::from("parent path component is not a directory"),
                        });
                    }
                    current_dir = match open_regular_subdir(
                        &current_dir,
                        segment,
                        reported_target,
                        "parent path component is not a directory",
                    ) {
                        Ok(dir) => dir,
                        Err(error) => {
                            cleanup_created_parents(&created_parents);
                            return Err(error);
                        }
                    };
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    if let Err(create_error) = current_dir.create_dir(segment) {
                        cleanup_created_parents(&created_parents);
                        return Err(map_io_error(reported_target, &create_error));
                    }
                    if let Err(sync_error) = sync_dir_handle(&current_dir, reported_target) {
                        let _ = current_dir.remove_dir(segment);
                        cleanup_created_parents(&created_parents);
                        return Err(sync_error);
                    }
                    let cleanup_parent = match clone_dir(&current_dir, reported_target) {
                        Ok(dir) => dir,
                        Err(clone_error) => {
                            let _ = current_dir.remove_dir(segment);
                            cleanup_created_parents(&created_parents);
                            return Err(clone_error);
                        }
                    };
                    let next_dir = match open_regular_subdir(
                        &current_dir,
                        segment,
                        reported_target,
                        "parent path component is not a directory",
                    ) {
                        Ok(dir) => dir,
                        Err(open_error) => {
                            let _ = current_dir.remove_dir(segment);
                            cleanup_created_parents(&created_parents);
                            return Err(open_error);
                        }
                    };
                    created_parents.push(CreatedParentDir {
                        parent_dir: cleanup_parent,
                        name: (*segment).to_owned(),
                    });
                    current_dir = next_dir;
                }
                Err(error) => {
                    cleanup_created_parents(&created_parents);
                    return Err(map_io_error(reported_target, &error));
                }
            }
        }

        Ok((current_dir, created_parents))
    }

    pub fn move_to_trash(
        &self,
        relative_path: &str,
        reason: TrashReason,
    ) -> Result<TrashItemMetadata, ZeexError> {
        let validated = self.resolve_non_root(relative_path)?;
        self.move_validated_to_trash(&validated, reason)
    }

    pub fn move_many_to_trash(
        &self,
        relative_paths: &[&str],
        reason: TrashReason,
    ) -> Result<Vec<TrashItemMetadata>, ZeexError> {
        if relative_paths.is_empty() {
            return Ok(Vec::new());
        }

        let mut validated_items: Vec<(ValidatedPath, Vec<String>)> =
            Vec::with_capacity(relative_paths.len());
        let mut seen_relative: HashSet<String> = HashSet::with_capacity(relative_paths.len());

        for raw_path in relative_paths {
            let validated = self.resolve_non_root(raw_path)?;
            let segments = parse_non_root_segments(validated.relative_path())?;
            let (parent_dir, leaf) =
                open_parent_for_segments(self.root_dir(), &segments, validated.relative_path())?;
            let meta = parent_dir
                .symlink_metadata(&leaf)
                .map_err(|error| map_io_error(validated.relative_path(), &error))?;
            if is_symlink_or_reparse_point(&meta) {
                return Err(ZeexError::InvalidPath {
                    path: validated.relative_path().to_owned(),
                    reason: String::from("path escapes storage root through symlink or mount"),
                });
            }

            if !seen_relative.insert(validated.relative_path().to_owned()) {
                return Err(ZeexError::InvalidPath {
                    path: validated.relative_path().to_owned(),
                    reason: String::from("duplicate path in batch trash operation"),
                });
            }

            for (existing, existing_owned) in &validated_items {
                let existing_refs: Vec<&str> = existing_owned.iter().map(String::as_str).collect();
                let existing_is_ancestor = is_segment_path_same_or_descendant(
                    self.root_dir(),
                    &existing_refs,
                    &segments,
                    validated.relative_path(),
                )?;
                let candidate_is_ancestor = is_segment_path_same_or_descendant(
                    self.root_dir(),
                    &segments,
                    &existing_refs,
                    existing.relative_path(),
                )?;
                if existing_is_ancestor && candidate_is_ancestor {
                    return Err(ZeexError::InvalidPath {
                        path: validated.relative_path().to_owned(),
                        reason: String::from("duplicate path in batch trash operation"),
                    });
                }
                if existing_is_ancestor || candidate_is_ancestor {
                    return Err(ZeexError::InvalidPath {
                        path: validated.relative_path().to_owned(),
                        reason: String::from(
                            "overlapping ancestor and descendant paths in batch trash operation",
                        ),
                    });
                }
            }

            let candidate_owned = owned_segments(&segments);
            validated_items.push((validated, candidate_owned));
        }

        let mut trashed_items = Vec::with_capacity(validated_items.len());
        for (validated, _) in &validated_items {
            match self.move_validated_to_trash(validated, reason) {
                Ok(metadata) => trashed_items.push(metadata),
                Err(error) => {
                    for moved in trashed_items.iter().rev() {
                        let _ = self.rollback_trashed_entry(moved);
                    }
                    return Err(error);
                }
            }
        }

        Ok(trashed_items)
    }

    fn inspect_or_reconcile_trash_payload(
        &self,
        dirs: &TrashDirectories,
        item_id: &str,
        meta_file_name: &str,
        payload_reported_path: &str,
        propagate_orphan_remove_error: bool,
    ) -> Result<TrashPayloadStatus, ZeexError> {
        #[cfg(test)]
        notify_before_reconcile_lock(item_id);

        let state = self.trash_coordinator().lock_state();
        if state.active_transactions.contains(item_id) {
            return Ok(TrashPayloadStatus::InFlight);
        }
        match dirs.items_dir.symlink_metadata(item_id) {
            Ok(payload_meta) => {
                if is_symlink_or_reparse_point(&payload_meta) {
                    return Err(ZeexError::InvalidPath {
                        path: payload_reported_path.to_owned(),
                        reason: String::from(
                            "internal trash path escapes storage root through symlink or mount",
                        ),
                    });
                }
                Ok(TrashPayloadStatus::Committed(payload_meta))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let remove_result =
                    remove_regular_entry_in_dir(&dirs.meta_dir, meta_file_name, item_id);
                if propagate_orphan_remove_error {
                    remove_result?;
                    sync_dir_handle(&dirs.meta_dir, item_id)?;
                } else if remove_result.is_ok() {
                    let _ = sync_dir_handle(&dirs.meta_dir, item_id);
                }
                Ok(TrashPayloadStatus::OrphanRemoved)
            }
            Err(error) => Err(map_io_error(item_id, &error)),
        }
    }

    pub fn get_trash_item(&self, item_id: &TrashItemId) -> Result<TrashItemMetadata, ZeexError> {
        TrashItemId::validate_str(item_id.as_str())?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        };
        let meta_file_name = TrashDirectories::meta_file_name(item_id);
        let metadata = read_trash_metadata_file(&dirs.meta_dir, &meta_file_name, item_id.as_str())?;
        match self.inspect_or_reconcile_trash_payload(
            &dirs,
            item_id.as_str(),
            &meta_file_name,
            item_id.as_str(),
            false,
        )? {
            TrashPayloadStatus::Committed(_) => Ok(metadata),
            TrashPayloadStatus::InFlight | TrashPayloadStatus::OrphanRemoved => {
                Err(ZeexError::NotFound {
                    path: item_id.as_str().to_owned(),
                })
            }
        }
    }

    pub fn list_trash(&self) -> Result<Vec<TrashItemMetadata>, ZeexError> {
        let Some(dirs) = self.existing_trash_directories()? else {
            return Ok(Vec::new());
        };

        let mut candidate_meta_files: Vec<(String, String)> = Vec::new();
        {
            let meta_entries = dirs
                .meta_dir
                .entries()
                .map_err(|error| map_io_error(INTERNAL_TRASH_DIR_NAME, &error))?;

            for entry_result in meta_entries {
                let entry =
                    entry_result.map_err(|error| map_io_error(INTERNAL_TRASH_DIR_NAME, &error))?;
                let file_name =
                    entry
                        .file_name()
                        .into_string()
                        .map_err(|_| ZeexError::InvalidPath {
                            path: INTERNAL_TRASH_DIR_NAME.to_owned(),
                            reason: String::from(
                                "trash metadata directory contains a non-UTF-8 file name",
                            ),
                        })?;
                let entry_meta = match dirs.meta_dir.symlink_metadata(&file_name) {
                    Ok(meta) => meta,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(map_io_error(INTERNAL_TRASH_DIR_NAME, &error)),
                };
                if is_symlink_or_reparse_point(&entry_meta) {
                    return Err(ZeexError::InvalidPath {
                        path: format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_META_SUBDIR}/{file_name}"),
                        reason: String::from(
                            "internal trash path escapes storage root through symlink or mount",
                        ),
                    });
                }
                if !entry_meta.is_file() {
                    continue;
                }
                let Some(expected_id) = file_name.strip_suffix(".json") else {
                    continue;
                };
                TrashItemId::validate_str(expected_id)?;
                let owned_id = expected_id.to_owned();
                candidate_meta_files.push((file_name, owned_id));
            }
        }

        let mut items = Vec::new();
        for (file_name, expected_id) in candidate_meta_files {
            let metadata = match read_trash_metadata_file(&dirs.meta_dir, &file_name, &expected_id)
            {
                Ok(metadata) => metadata,
                Err(ZeexError::NotFound { .. }) => continue,
                Err(error) => return Err(error),
            };
            let payload_reported =
                format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_ITEMS_SUBDIR}/{expected_id}");
            if let TrashPayloadStatus::Committed(_) = self.inspect_or_reconcile_trash_payload(
                &dirs,
                &expected_id,
                &file_name,
                &payload_reported,
                false,
            )? {
                items.push(metadata);
            }
        }

        items.sort_by(|left, right| {
            right
                .deleted_unix_secs
                .cmp(&left.deleted_unix_secs)
                .then_with(|| right.id.as_str().cmp(left.id.as_str()))
        });

        Ok(items)
    }

    fn move_trash_payload_and_delete_meta(
        &self,
        dirs: &TrashDirectories,
        item_id: &TrashItemId,
        meta_file_name: &str,
        to_target: &ConfinedEntryTarget<'_>,
    ) -> Result<(), ZeexError> {
        let from_owned = TrashDirectories::item_segments(item_id);
        let from_target = ConfinedEntryTarget {
            parent_dir: &dirs.items_dir,
            leaf: item_id.as_str(),
            segments: &from_owned,
            reported_path: item_id.as_str(),
        };
        self.move_entry_between_dirs(&from_target, to_target)
            .map_err(ConfinedMoveError::into_error)?;
        match dirs.meta_dir.remove_file(meta_file_name) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(meta_error) => return Err(map_io_error(item_id.as_str(), &meta_error)),
        }
        sync_dir_handle(&dirs.meta_dir, item_id.as_str())?;
        Ok(())
    }

    fn restore_item_into_parent(
        &self,
        dirs: &TrashDirectories,
        item: TrashItemMetadata,
        meta_file_name: &str,
        target_parent: &Dir,
        target_segments: &[&str],
        reported_target: &str,
    ) -> Result<RestoreOutcome, ZeexError> {
        let target_leaf =
            target_segments
                .last()
                .copied()
                .ok_or_else(|| ZeexError::InvalidPath {
                    path: reported_target.to_owned(),
                    reason: String::from("restore target path does not have an entry name"),
                })?;
        let to_owned = owned_segments(target_segments);
        let to_target = ConfinedEntryTarget {
            parent_dir: target_parent,
            leaf: target_leaf,
            segments: &to_owned,
            reported_path: reported_target,
        };
        self.move_trash_payload_and_delete_meta(dirs, &item.id, meta_file_name, &to_target)?;
        Ok(RestoreOutcome::Restored {
            restored_relative_path: reported_target.to_owned(),
            item,
            applied_policy: None,
            overwritten_trash_item_id: None,
        })
    }

    pub fn restore_from_trash(
        &self,
        item_id: &TrashItemId,
        resolution: Option<ConflictResolution>,
    ) -> Result<RestoreOutcome, ZeexError> {
        TrashItemId::validate_str(item_id.as_str())?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        };

        let meta_file_name = TrashDirectories::meta_file_name(item_id);
        let item = read_trash_metadata_file(&dirs.meta_dir, &meta_file_name, item_id.as_str())?;
        let payload_meta = match self.inspect_or_reconcile_trash_payload(
            &dirs,
            item_id.as_str(),
            &meta_file_name,
            item_id.as_str(),
            false,
        )? {
            TrashPayloadStatus::Committed(meta) => meta,
            TrashPayloadStatus::InFlight | TrashPayloadStatus::OrphanRemoved => {
                return Err(ZeexError::NotFound {
                    path: item_id.as_str().to_owned(),
                });
            }
        };

        let target = self.resolve_non_root(&item.original_relative_path)?;
        let target_segments = parse_non_root_segments(target.relative_path())?;
        let (target_leaf, parent_segments) =
            target_segments
                .split_last()
                .ok_or_else(|| ZeexError::InvalidPath {
                    path: target.relative_path().to_owned(),
                    reason: String::from("restore target path does not have an entry name"),
                })?;

        match open_confined_dir(
            self.root_dir(),
            parent_segments,
            target.relative_path(),
            "parent path component is not a directory",
        ) {
            Ok(target_parent) => match target_parent.symlink_metadata(target_leaf) {
                Ok(existing_meta) => {
                    if is_symlink_or_reparse_point(&existing_meta) {
                        return Err(ZeexError::InvalidPath {
                            path: target.relative_path().to_owned(),
                            reason: String::from(
                                "path escapes storage root through symlink or mount",
                            ),
                        });
                    }
                    let context = RestoreConflictContext {
                        dirs: &dirs,
                        meta_file_name: &meta_file_name,
                        payload_meta: &payload_meta,
                        target: &target,
                        target_leaf,
                        existing_meta: &existing_meta,
                    };
                    self.restore_conflicting_trash_item(item, &context, resolution)
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => self
                    .restore_item_into_parent(
                        &dirs,
                        item,
                        &meta_file_name,
                        &target_parent,
                        &target_segments,
                        target.relative_path(),
                    ),
                Err(error) => Err(map_io_error(target.relative_path(), &error)),
            },
            Err(ZeexError::NotFound { .. }) => {
                let (target_parent, created_parents) = self
                    .ensure_missing_parents_for_restore(parent_segments, target.relative_path())?;
                match self.restore_item_into_parent(
                    &dirs,
                    item,
                    &meta_file_name,
                    &target_parent,
                    &target_segments,
                    target.relative_path(),
                ) {
                    Ok(outcome) => Ok(outcome),
                    Err(move_error) => {
                        cleanup_created_parents(&created_parents);
                        Err(move_error)
                    }
                }
            }
            Err(other_error) => Err(other_error),
        }
    }

    fn restore_conflicting_trash_item(
        &self,
        item: TrashItemMetadata,
        context: &RestoreConflictContext<'_>,
        resolution: Option<ConflictResolution>,
    ) -> Result<RestoreOutcome, ZeexError> {
        let source_kind = kind_from_cap_metadata(context.payload_meta);
        let existing_kind = kind_from_cap_metadata(context.existing_meta);
        let parent_relative = context.target.parent_relative_path().unwrap_or_default();

        let Some(chosen) = resolution else {
            let suggested_rename_relative_path = self.generate_non_conflicting_relative_path(
                parent_relative,
                context.target_leaf,
                source_kind,
            )?;
            return Ok(RestoreOutcome::Conflict {
                prompt: ConflictPrompt {
                    operation: ConflictOperation::Restore,
                    source_relative_path: item.original_relative_path,
                    destination_relative_path: context.target.relative_path().to_owned(),
                    source_kind,
                    existing_kind,
                    suggested_rename_relative_path,
                    trash_item_id: Some(item.id),
                },
            });
        };

        match chosen.policy {
            ConflictPolicy::Skip => Ok(RestoreOutcome::Skipped {
                item,
                existing_relative_path: context.target.relative_path().to_owned(),
            }),
            ConflictPolicy::Overwrite => {
                let replaced = self.move_to_trash(
                    context.target.relative_path(),
                    TrashReason::OverwrittenByRestore,
                )?;
                let fresh_segments = parse_non_root_segments(context.target.relative_path())?;
                let (fresh_parent, fresh_leaf) = match open_parent_for_segments(
                    self.root_dir(),
                    &fresh_segments,
                    context.target.relative_path(),
                ) {
                    Ok(opened) => opened,
                    Err(error) => {
                        let _ = self.rollback_trashed_entry(&replaced);
                        return Err(error);
                    }
                };
                let to_owned = owned_segments(&fresh_segments);
                let to_target = ConfinedEntryTarget {
                    parent_dir: &fresh_parent,
                    leaf: &fresh_leaf,
                    segments: &to_owned,
                    reported_path: context.target.relative_path(),
                };
                if let Err(move_error) = self.move_trash_payload_and_delete_meta(
                    context.dirs,
                    &item.id,
                    context.meta_file_name,
                    &to_target,
                ) {
                    let _ = self.rollback_trashed_entry(&replaced);
                    return Err(move_error);
                }
                Ok(RestoreOutcome::Restored {
                    restored_relative_path: context.target.relative_path().to_owned(),
                    item,
                    applied_policy: Some(ConflictPolicy::Overwrite),
                    overwritten_trash_item_id: Some(replaced.id),
                })
            }
            ConflictPolicy::Rename => {
                let renamed_relative = self.generate_non_conflicting_relative_path(
                    parent_relative,
                    context.target_leaf,
                    source_kind,
                )?;
                let renamed_segments = parse_non_root_segments(&renamed_relative)?;
                let (renamed_parent, renamed_leaf) = open_parent_for_segments(
                    self.root_dir(),
                    &renamed_segments,
                    &renamed_relative,
                )?;
                let to_owned = owned_segments(&renamed_segments);
                let to_target = ConfinedEntryTarget {
                    parent_dir: &renamed_parent,
                    leaf: &renamed_leaf,
                    segments: &to_owned,
                    reported_path: &renamed_relative,
                };
                self.move_trash_payload_and_delete_meta(
                    context.dirs,
                    &item.id,
                    context.meta_file_name,
                    &to_target,
                )?;
                Ok(RestoreOutcome::Restored {
                    restored_relative_path: renamed_relative,
                    item,
                    applied_policy: Some(ConflictPolicy::Rename),
                    overwritten_trash_item_id: None,
                })
            }
        }
    }

    pub fn delete_trash_item_permanently(&self, item_id: &TrashItemId) -> Result<(), ZeexError> {
        TrashItemId::validate_str(item_id.as_str())?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        };

        let meta_file_name = TrashDirectories::meta_file_name(item_id);
        let _ = read_trash_metadata_file(&dirs.meta_dir, &meta_file_name, item_id.as_str())?;

        match self.inspect_or_reconcile_trash_payload(
            &dirs,
            item_id.as_str(),
            &meta_file_name,
            item_id.as_str(),
            true,
        )? {
            TrashPayloadStatus::Committed(_) => {
                remove_regular_entry_in_dir(&dirs.items_dir, item_id.as_str(), item_id.as_str())?;
                sync_dir_handle(&dirs.items_dir, item_id.as_str())?;
                remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, item_id.as_str())?;
                sync_dir_handle(&dirs.meta_dir, item_id.as_str())?;
                Ok(())
            }
            TrashPayloadStatus::InFlight => Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            }),
            TrashPayloadStatus::OrphanRemoved => Ok(()),
        }
    }

    pub fn empty_trash(&self) -> Result<u64, ZeexError> {
        let Some(dirs) = self.existing_trash_directories()? else {
            return Ok(0);
        };

        let items = self.list_trash()?;
        let mut removed_count: u64 = 0;

        for item in items {
            let meta_file_name = TrashDirectories::meta_file_name(&item.id);
            remove_regular_entry_in_dir(&dirs.items_dir, item.id.as_str(), item.id.as_str())?;
            sync_dir_handle(&dirs.items_dir, item.id.as_str())?;
            remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, item.id.as_str())?;
            sync_dir_handle(&dirs.meta_dir, item.id.as_str())?;
            removed_count = removed_count.saturating_add(1);
        }

        #[cfg(test)]
        notify_before_empty_trash_leftover_sweep();

        let mut remaining_payload_names = Vec::new();
        {
            let remaining_payloads = dirs
                .items_dir
                .entries()
                .map_err(|error| map_io_error(INTERNAL_TRASH_DIR_NAME, &error))?;
            for entry_result in remaining_payloads {
                let entry =
                    entry_result.map_err(|error| map_io_error(INTERNAL_TRASH_DIR_NAME, &error))?;
                let entry_name =
                    entry
                        .file_name()
                        .into_string()
                        .map_err(|_| ZeexError::InvalidPath {
                            path: INTERNAL_TRASH_DIR_NAME.to_owned(),
                            reason: String::from(
                                "trash items directory contains a non-UTF-8 entry name",
                            ),
                        })?;
                remaining_payload_names.push(entry_name);
            }
        }

        let mut removed_extra_payloads = false;
        for entry_name in remaining_payload_names {
            let should_remove = {
                let state = self.trash_coordinator().lock_state();
                if state.active_transactions.contains(&entry_name) {
                    false
                } else {
                    let meta_file_name = format!("{entry_name}.json");
                    match dirs.meta_dir.symlink_metadata(&meta_file_name) {
                        Ok(_) => false,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
                        Err(error) => return Err(map_io_error(&entry_name, &error)),
                    }
                }
            };
            if should_remove {
                remove_regular_entry_in_dir(&dirs.items_dir, &entry_name, INTERNAL_TRASH_DIR_NAME)?;
                removed_extra_payloads = true;
            }
        }
        if removed_extra_payloads {
            sync_dir_handle(&dirs.items_dir, INTERNAL_TRASH_DIR_NAME)?;
        }

        Ok(removed_count)
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    type TestResult = Result<(), Box<dyn Error>>;
    static TRASH_UNIT_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TrashUnitTempDir {
        path: PathBuf,
    }

    impl TrashUnitTempDir {
        fn create(label: &str) -> Result<Self, Box<dyn Error>> {
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let repo_root = manifest_dir
                .parent()
                .and_then(Path::parent)
                .ok_or("failed to resolve workspace root")?;
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let seq = TRASH_UNIT_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = repo_root.join("temp").join(format!(
                "zeex-trash-unit-{label}-{}-{nanos}-{seq}",
                process::id()
            ));
            fs::create_dir_all(&path)?;
            Ok(Self { path })
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TrashUnitTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn write_ahead_trash_transaction_persists_metadata_before_payload_move_and_cleans_up_on_failure()
    -> TestResult {
        let temp = TrashUnitTempDir::create("write-ahead-tx")?;
        let root = StorageRoot::new(temp.path())?;

        let alpha = root.resolve_non_root("alpha.txt")?;
        root.atomic_write_bytes(&alpha, b"write-ahead-payload")?;

        let prepared = root.prepare_trash_metadata(&alpha, TrashReason::Deleted)?;
        let item_id = prepared.metadata.id.clone();
        let meta_path = root
            .internal_trash_dir()
            .join(TRASH_META_SUBDIR)
            .join(TrashDirectories::meta_file_name(&item_id));
        let payload_path = root
            .internal_trash_dir()
            .join(TRASH_ITEMS_SUBDIR)
            .join(item_id.as_str());

        assert!(meta_path.is_file());
        assert!(!payload_path.exists());
        assert_eq!(fs::read(alpha.resolved_path())?, b"write-ahead-payload");
        let parsed_meta: TrashItemMetadata = serde_json::from_slice(&fs::read(&meta_path)?)?;
        assert_eq!(parsed_meta, prepared.metadata);

        assert_eq!(root.list_trash()?, Vec::new());
        assert!(meta_path.is_file());
        assert!(matches!(
            root.get_trash_item(&item_id),
            Err(ZeexError::NotFound { .. })
        ));
        assert!(meta_path.is_file());

        let committed = root.commit_trash_move(prepared)?;
        assert_eq!(committed.id, item_id);
        assert!(meta_path.is_file());
        assert!(payload_path.is_file());
        assert!(!alpha.resolved_path().exists());
        assert_eq!(root.list_trash()?, vec![committed]);

        let vanish = root.resolve_non_root("vanish.txt")?;
        root.atomic_write_bytes(&vanish, b"gone-before-move")?;
        let prepared_vanish = root.prepare_trash_metadata(&vanish, TrashReason::Deleted)?;
        let vanish_id = prepared_vanish.metadata.id.clone();
        let vanish_meta_path = root
            .internal_trash_dir()
            .join(TRASH_META_SUBDIR)
            .join(TrashDirectories::meta_file_name(&vanish_id));
        assert!(vanish_meta_path.is_file());

        fs::remove_file(vanish.resolved_path())?;
        let commit_result = root.commit_trash_move(prepared_vanish);
        assert!(matches!(commit_result, Err(ZeexError::NotFound { .. })));
        assert!(!vanish_meta_path.exists());
        assert!(
            !root
                .internal_trash_dir()
                .join(TRASH_ITEMS_SUBDIR)
                .join(vanish_id.as_str())
                .exists()
        );
        Ok(())
    }

    fn count_entries_in_dir(dir: &Path) -> Result<usize, Box<dyn Error>> {
        if !dir.exists() {
            return Ok(0);
        }
        let mut count = 0_usize;
        for entry in fs::read_dir(dir)? {
            let _ = entry?;
            count = count.saturating_add(1);
        }
        Ok(count)
    }

    #[test]
    fn metadata_dir_sync_failure_prevents_payload_move_and_cleans_up_unmoved_metadata() -> TestResult
    {
        use crate::fs::confined::ScopedDirSyncFaultGuard;

        let temp = TrashUnitTempDir::create("meta-sync-failure")?;
        let root = StorageRoot::new(temp.path())?;

        let precious = root.resolve_non_root("precious.txt")?;
        root.atomic_write_bytes(&precious, b"must-stay-intact")?;

        let sync_fault = ScopedDirSyncFaultGuard::install(|reported_path| {
            if reported_path.starts_with("trash-") {
                Some(io::Error::other("simulated metadata dir sync failure"))
            } else {
                None
            }
        });

        let move_result = root.move_to_trash("precious.txt", TrashReason::Deleted);
        drop(sync_fault);

        assert!(matches!(move_result, Err(ZeexError::Internal { .. })));
        assert_eq!(fs::read(precious.resolved_path())?, b"must-stay-intact");
        assert_eq!(
            count_entries_in_dir(&root.internal_trash_dir().join(TRASH_ITEMS_SUBDIR))?,
            0
        );
        assert_eq!(
            count_entries_in_dir(&root.internal_trash_dir().join(TRASH_META_SUBDIR))?,
            0
        );
        assert_eq!(root.list_trash()?, Vec::new());
        Ok(())
    }

    #[test]
    fn fallback_destination_dir_sync_failure_prevents_trash_source_deletion_and_cleans_up()
    -> TestResult {
        use crate::fs::confined::ScopedDirSyncFaultGuard;
        use crate::fs::operations::ScopedForceCrossDeviceMoveGuard;

        let temp = TrashUnitTempDir::create("trash-fallback-dest-sync-failure")?;
        let root = StorageRoot::new(temp.path())?;

        root.create_directory("folder_sync")?;
        root.create_directory("folder_sync/nested")?;
        let doc = root.resolve_non_root("folder_sync/nested/doc.txt")?;
        root.atomic_write_bytes(&doc, b"intact-doc")?;

        let items_dir_abs = root.internal_trash_dir().join(TRASH_ITEMS_SUBDIR);
        let force_exdev = ScopedForceCrossDeviceMoveGuard::enable();
        let sync_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
            if reported_path.starts_with("trash-") && items_dir_abs.join(reported_path).exists() {
                Some(io::Error::other("simulated trash items dir sync failure"))
            } else {
                None
            }
        });

        let move_result = root.move_to_trash("folder_sync", TrashReason::Deleted);
        drop(sync_fault);
        drop(force_exdev);

        assert!(matches!(move_result, Err(ZeexError::Internal { .. })));
        assert_eq!(fs::read(doc.resolved_path())?, b"intact-doc");
        assert_eq!(
            count_entries_in_dir(&root.internal_trash_dir().join(TRASH_ITEMS_SUBDIR))?,
            0
        );
        assert_eq!(
            count_entries_in_dir(&root.internal_trash_dir().join(TRASH_META_SUBDIR))?,
            0
        );
        assert_eq!(root.list_trash()?, Vec::new());
        Ok(())
    }

    #[test]
    fn permanent_delete_enforces_items_dir_sync_before_removing_metadata() -> TestResult {
        use crate::fs::confined::ScopedDirSyncFaultGuard;

        let temp = TrashUnitTempDir::create("perm-delete-sync-barrier")?;
        let root = StorageRoot::new(temp.path())?;

        let file = root.resolve_non_root("durable_del.txt")?;
        root.atomic_write_bytes(&file, b"delete-me")?;
        let item = root.move_to_trash("durable_del.txt", TrashReason::Deleted)?;
        let meta_path = root
            .internal_trash_dir()
            .join(TRASH_META_SUBDIR)
            .join(TrashDirectories::meta_file_name(&item.id));

        let expected_id = item.id.as_str().to_owned();
        let sync_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
            if reported_path == expected_id {
                Some(io::Error::other("simulated items dir sync failure"))
            } else {
                None
            }
        });

        let delete_result = root.delete_trash_item_permanently(&item.id);
        drop(sync_fault);

        assert!(matches!(delete_result, Err(ZeexError::Internal { .. })));
        assert!(meta_path.is_file());
        Ok(())
    }

    #[test]
    fn partial_source_removal_failure_in_fallback_trash_move_preserves_published_trash_item()
    -> TestResult {
        use crate::fs::confined::ScopedRemoveEntryFaultGuard;
        use crate::fs::operations::ScopedForceCrossDeviceMoveGuard;

        let temp = TrashUnitTempDir::create("trash-fallback-partial-cleanup")?;
        let root = StorageRoot::new(temp.path())?;

        root.create_directory("tree_trash")?;
        root.create_directory("tree_trash/part_a")?;
        root.create_directory("tree_trash/part_b")?;
        let alpha = root.resolve_non_root("tree_trash/part_a/alpha.txt")?;
        let beta = root.resolve_non_root("tree_trash/part_b/beta.txt")?;
        root.atomic_write_bytes(&alpha, b"alpha-data")?;
        root.atomic_write_bytes(&beta, b"beta-data")?;

        let force_exdev = ScopedForceCrossDeviceMoveGuard::enable();
        let mut removed_files = 0_usize;
        let remove_fault = ScopedRemoveEntryFaultGuard::install(move |entry_name| {
            if entry_name == "alpha.txt" || entry_name == "beta.txt" {
                if removed_files >= 1 {
                    return Some(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "simulated mid-cleanup permission denied",
                    ));
                }
                removed_files = removed_files.saturating_add(1);
            }
            None
        });

        let move_result = root.move_to_trash("tree_trash", TrashReason::Deleted);
        drop(remove_fault);
        drop(force_exdev);

        assert!(move_result.is_err());
        assert!(temp.path().join("tree_trash").is_dir());
        let remaining_source_files = usize::from(alpha.resolved_path().exists())
            + usize::from(beta.resolved_path().exists());
        assert_eq!(remaining_source_files, 1);

        let listed = root.list_trash()?;
        assert_eq!(listed.len(), 1);
        let published = listed
            .first()
            .ok_or("expected preserved published trash item")?
            .clone();
        assert_eq!(root.get_trash_item(&published.id)?, published);

        let payload_dir = root
            .internal_trash_dir()
            .join(TRASH_ITEMS_SUBDIR)
            .join(published.id.as_str());
        assert_eq!(
            fs::read(payload_dir.join("part_a").join("alpha.txt"))?,
            b"alpha-data"
        );
        assert_eq!(
            fs::read(payload_dir.join("part_b").join("beta.txt"))?,
            b"beta-data"
        );

        let restored = root.restore_from_trash(
            &published.id,
            Some(ConflictResolution {
                policy: ConflictPolicy::Rename,
                apply_to_all: false,
            }),
        )?;
        let RestoreOutcome::Restored {
            restored_relative_path,
            ..
        } = restored
        else {
            return Err("expected preserved trash directory to restore cleanly".into());
        };
        assert_eq!(restored_relative_path, "tree_trash (1)");
        assert_eq!(
            fs::read(
                root.resolve_non_root("tree_trash (1)/part_a/alpha.txt")?
                    .resolved_path()
            )?,
            b"alpha-data"
        );
        assert_eq!(
            fs::read(
                root.resolve_non_root("tree_trash (1)/part_b/beta.txt")?
                    .resolved_path()
            )?,
            b"beta-data"
        );
        Ok(())
    }

    fn run_commit_interleaving<T, F>(
        temp_path: &Path,
        file_name: &str,
        contents: &[u8],
        reader_op: F,
    ) -> Result<(TrashItemMetadata, T), Box<dyn Error>>
    where
        T: Send + 'static,
        F: FnOnce(&StorageRoot, &TrashItemId) -> Result<T, ZeexError> + Send + 'static,
    {
        use std::sync::Barrier;
        use std::thread;

        let writer_root = StorageRoot::new(temp_path)?;
        let reader_root = StorageRoot::new(temp_path)?;

        let file_path = writer_root.resolve_non_root(file_name)?;
        writer_root.atomic_write_bytes(&file_path, contents)?;

        let prepared = writer_root.prepare_trash_metadata(&file_path, TrashReason::Deleted)?;
        let item_id = prepared.metadata.id.clone();
        let payload_path = writer_root
            .internal_trash_dir()
            .join(TRASH_ITEMS_SUBDIR)
            .join(item_id.as_str());
        assert!(!payload_path.exists());

        let reader_reached_hook = Arc::new(Barrier::new(2));
        let writer_committed = Arc::new(Barrier::new(2));

        let hook_id = item_id.as_str().to_owned();
        let hook_payload_path = payload_path.clone();
        let hook_reached = Arc::clone(&reader_reached_hook);
        let hook_committed = Arc::clone(&writer_committed);
        let reader_item_id = item_id.clone();

        let reader_handle = thread::spawn(move || -> Result<T, ZeexError> {
            let mut fired = false;
            let _guard = ScopedReconcileHookGuard::install(move |candidate_id| {
                if !fired && candidate_id == hook_id {
                    fired = true;
                    assert!(!hook_payload_path.exists());
                    let _ = hook_reached.wait();
                    let _ = hook_committed.wait();
                    assert!(hook_payload_path.exists());
                }
            });
            reader_op(&reader_root, &reader_item_id)
        });

        let _ = reader_reached_hook.wait();
        let committed = writer_root.commit_trash_move(prepared)?;
        let _ = writer_committed.wait();

        let reader_output = reader_handle
            .join()
            .map_err(|_| "reader thread panicked during commit interleaving")??;
        Ok((committed, reader_output))
    }

    #[test]
    fn concurrent_trash_operations_interleaved_with_commit_never_delete_valid_metadata()
    -> TestResult {
        let list_temp = TrashUnitTempDir::create("interleave-list")?;
        let (list_committed, listed) =
            run_commit_interleaving(list_temp.path(), "list.txt", b"list-payload", |root, _| {
                root.list_trash()
            })?;
        assert_eq!(listed, vec![list_committed.clone()]);
        let list_verify_root = StorageRoot::new(list_temp.path())?;
        assert!(matches!(
            list_verify_root.restore_from_trash(&list_committed.id, None)?,
            RestoreOutcome::Restored { .. }
        ));
        assert_eq!(
            fs::read(list_temp.path().join("list.txt"))?,
            b"list-payload"
        );

        let get_temp = TrashUnitTempDir::create("interleave-get")?;
        let (get_committed, fetched) =
            run_commit_interleaving(get_temp.path(), "get.txt", b"get-payload", |root, id| {
                root.get_trash_item(id)
            })?;
        assert_eq!(fetched, get_committed);
        let get_verify_root = StorageRoot::new(get_temp.path())?;
        assert!(matches!(
            get_verify_root.restore_from_trash(&get_committed.id, None)?,
            RestoreOutcome::Restored { .. }
        ));
        assert_eq!(fs::read(get_temp.path().join("get.txt"))?, b"get-payload");

        let restore_temp = TrashUnitTempDir::create("interleave-restore")?;
        let (restore_committed, restore_outcome) = run_commit_interleaving(
            restore_temp.path(),
            "restore.txt",
            b"restore-payload",
            |root, id| root.restore_from_trash(id, None),
        )?;
        assert!(matches!(
            restore_outcome,
            RestoreOutcome::Restored { ref item, .. } if item.id == restore_committed.id
        ));
        assert_eq!(
            fs::read(restore_temp.path().join("restore.txt"))?,
            b"restore-payload"
        );
        let restore_verify_root = StorageRoot::new(restore_temp.path())?;
        assert_eq!(restore_verify_root.list_trash()?, Vec::new());

        let perm_temp = TrashUnitTempDir::create("interleave-perm-delete")?;
        let (perm_committed, ()) =
            run_commit_interleaving(perm_temp.path(), "perm.txt", b"perm-payload", |root, id| {
                root.delete_trash_item_permanently(id)
            })?;
        let perm_root = StorageRoot::new(perm_temp.path())?;
        assert_eq!(
            count_entries_in_dir(&perm_root.internal_trash_dir().join(TRASH_ITEMS_SUBDIR))?,
            0
        );
        assert_eq!(
            count_entries_in_dir(&perm_root.internal_trash_dir().join(TRASH_META_SUBDIR))?,
            0
        );
        assert!(matches!(
            perm_root.get_trash_item(&perm_committed.id),
            Err(ZeexError::NotFound { .. })
        ));

        let empty_temp = TrashUnitTempDir::create("interleave-empty")?;
        let (_empty_committed, emptied_count) = run_commit_interleaving(
            empty_temp.path(),
            "empty.txt",
            b"empty-payload",
            |root, _| root.empty_trash(),
        )?;
        assert_eq!(emptied_count, 1);
        let empty_root = StorageRoot::new(empty_temp.path())?;
        assert_eq!(
            count_entries_in_dir(&empty_root.internal_trash_dir().join(TRASH_ITEMS_SUBDIR))?,
            0
        );
        assert_eq!(
            count_entries_in_dir(&empty_root.internal_trash_dir().join(TRASH_META_SUBDIR))?,
            0
        );
        Ok(())
    }

    #[test]
    fn in_flight_uncommitted_trash_move_is_preserved_across_separate_root_instances() -> TestResult
    {
        let temp = TrashUnitTempDir::create("inflight-cross-instance")?;
        let writer_root = StorageRoot::new(temp.path())?;
        let reader_root = StorageRoot::new(temp.path())?;

        let target = writer_root.resolve_non_root("inflight.txt")?;
        writer_root.atomic_write_bytes(&target, b"inflight-bytes")?;

        let prepared = writer_root.prepare_trash_metadata(&target, TrashReason::Deleted)?;
        let item_id = prepared.metadata.id.clone();
        let meta_path = writer_root
            .internal_trash_dir()
            .join(TRASH_META_SUBDIR)
            .join(TrashDirectories::meta_file_name(&item_id));
        assert!(meta_path.is_file());

        assert_eq!(reader_root.list_trash()?, Vec::new());
        assert!(meta_path.is_file());
        assert!(matches!(
            reader_root.get_trash_item(&item_id),
            Err(ZeexError::NotFound { .. })
        ));
        assert!(meta_path.is_file());
        assert!(matches!(
            reader_root.restore_from_trash(&item_id, None),
            Err(ZeexError::NotFound { .. })
        ));
        assert!(meta_path.is_file());
        assert!(matches!(
            reader_root.delete_trash_item_permanently(&item_id),
            Err(ZeexError::NotFound { .. })
        ));
        assert!(meta_path.is_file());
        assert_eq!(reader_root.empty_trash()?, 0);
        assert!(meta_path.is_file());

        let committed = writer_root.commit_trash_move(prepared)?;
        assert_eq!(reader_root.list_trash()?, vec![committed.clone()]);
        assert!(matches!(
            reader_root.restore_from_trash(&committed.id, None)?,
            RestoreOutcome::Restored { .. }
        ));
        assert_eq!(fs::read(target.resolved_path())?, b"inflight-bytes");
        Ok(())
    }

    #[test]
    fn empty_trash_leftover_sweep_preserves_concurrently_committed_item() -> TestResult {
        use std::sync::Barrier;
        use std::thread;

        let temp = TrashUnitTempDir::create("empty-trash-sweep-race")?;
        let writer_root = StorageRoot::new(temp.path())?;
        let emptier_root = StorageRoot::new(temp.path())?;

        let old_file = writer_root.resolve_non_root("old.txt")?;
        writer_root.atomic_write_bytes(&old_file, b"old-bytes")?;
        let _old_item = writer_root.move_to_trash("old.txt", TrashReason::Deleted)?;

        let fresh_file = writer_root.resolve_non_root("fresh.txt")?;
        writer_root.atomic_write_bytes(&fresh_file, b"fresh-payload")?;

        let reached_sweep = Arc::new(Barrier::new(2));
        let fresh_committed = Arc::new(Barrier::new(2));

        let hook_reached = Arc::clone(&reached_sweep);
        let hook_committed = Arc::clone(&fresh_committed);
        let emptier_handle = thread::spawn(move || -> Result<u64, ZeexError> {
            let _guard = ScopedEmptyTrashSweepHookGuard::install(move || {
                let _ = hook_reached.wait();
                let _ = hook_committed.wait();
            });
            emptier_root.empty_trash()
        });

        let _ = reached_sweep.wait();
        let fresh_item = writer_root.move_to_trash("fresh.txt", TrashReason::Deleted)?;
        let _ = fresh_committed.wait();

        let emptied = emptier_handle
            .join()
            .map_err(|_| "emptier thread panicked during sweep race")??;
        assert_eq!(emptied, 1);
        assert_eq!(writer_root.list_trash()?, vec![fresh_item.clone()]);
        assert!(matches!(
            writer_root.restore_from_trash(&fresh_item.id, None)?,
            RestoreOutcome::Restored { .. }
        ));
        assert_eq!(fs::read(fresh_file.resolved_path())?, b"fresh-payload");
        Ok(())
    }
}
