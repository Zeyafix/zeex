use std::collections::{HashMap, HashSet};
use std::fs::File as StdFile;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use cap_std::fs::{Dir, Metadata as CapMetadata, OpenOptions as CapOpenOptions};

use crate::contracts::{ConflictPolicy, ConflictResolution, ZeexError};
use crate::fs::atomic::{PublishMode, publish_temp_file_into_dir};
use crate::fs::confined::{
    clone_dir, ensure_regular_subdir, inspect_regular_subdir, is_segment_path_same_or_descendant,
    is_symlink_or_reparse_point, open_confined_dir, open_confined_dir_owned,
    open_parent_for_segments, open_regular_file_read, open_regular_subdir, remove_entry_in_dir,
    remove_regular_entry_in_dir, sync_confined_ancestor_dirs, sync_dir_handle,
};
use crate::fs::error::{is_cross_device_error, map_io_error};
use crate::fs::metadata::kind_from_cap_metadata;
#[cfg(test)]
use crate::fs::operations::is_cross_device_move_forced;
use crate::fs::operations::{ConfinedEntryTarget, ConfinedMoveError, ensure_target_slot_available};
use crate::fs::path::{StorageRoot, ValidatedPath, parse_non_root_segments};
use crate::fs::{INTERNAL_TEMP_DIR_NAME, INTERNAL_TRASH_DIR_NAME, STREAM_COPY_BUFFER_BYTES};
use crate::trash::types::{
    ConflictOperation, ConflictPrompt, RestoreOutcome, TrashItemId, TrashItemMetadata, TrashReason,
};

pub const TRASH_LOCK_FILE_NAME: &str = "trash.lock";
const TRASH_LOCK_REPORTED_PATH: &str = ".zeex-temp/trash.lock";
const TRASH_ITEMS_SUBDIR: &str = "items";
const TRASH_META_SUBDIR: &str = "meta";
const MAX_TRASH_ID_ATTEMPTS: usize = 64;
const MAX_TRASH_METADATA_BYTES: u64 = 1024 * 1024;

static TRASH_ITEM_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static TRASH_COORDINATORS: OnceLock<Mutex<HashMap<PathBuf, Weak<TrashStoreCoordinator>>>> =
    OnceLock::new();

#[derive(Debug, Default)]
pub(crate) struct TrashStoreCoordinator {
    state: Mutex<()>,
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

    fn lock_state(&self) -> MutexGuard<'_, ()> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

#[derive(Debug)]
struct TrashLockGuard<'a> {
    os_lock_file: StdFile,
    _in_process_guard: MutexGuard<'a, ()>,
}

impl Drop for TrashLockGuard<'_> {
    fn drop(&mut self) {
        let _ = self.os_lock_file.unlock();
    }
}

enum TrashPayloadStatus {
    Committed(CapMetadata),
    OrphanRemoved,
}

#[cfg(test)]
type LockHook = Box<dyn FnMut()>;

#[cfg(test)]
thread_local! {
    static BEFORE_TRASH_LOCK_HOOK: std::cell::RefCell<Option<LockHook>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
#[derive(Debug)]
struct ScopedBeforeTrashLockHookGuard;

#[cfg(test)]
impl ScopedBeforeTrashLockHookGuard {
    fn install<F>(hook: F) -> Self
    where
        F: FnMut() + 'static,
    {
        BEFORE_TRASH_LOCK_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(hook));
        });
        Self
    }
}

#[cfg(test)]
impl Drop for ScopedBeforeTrashLockHookGuard {
    fn drop(&mut self) {
        BEFORE_TRASH_LOCK_HOOK.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

#[cfg(test)]
fn notify_before_trash_lock() {
    BEFORE_TRASH_LOCK_HOOK.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(hook) = guard.as_mut() {
            hook();
        }
    });
}

struct PreparedTrashMove<'a> {
    lock: TrashLockGuard<'a>,
    dirs: TrashDirectories,
    from_parent: Dir,
    from_leaf: String,
    from_owned: Vec<String>,
    from_relative: String,
    meta_file_name: String,
    metadata: TrashItemMetadata,
}

struct CrossDeviceTrashSource<'a> {
    from_parent: &'a Dir,
    from_leaf: &'a str,
    from_owned: &'a [String],
    from_relative: &'a str,
    source_meta: &'a CapMetadata,
    size_bytes: u64,
    reason: TrashReason,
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

fn try_open_existing_regular_parent_dir(
    root_dir: &Dir,
    parent_segments: &[&str],
    reported_path: &str,
) -> Result<Option<Dir>, ZeexError> {
    let mut current_dir = clone_dir(root_dir, reported_path)?;
    for segment in parent_segments {
        match current_dir.symlink_metadata(segment) {
            Ok(meta) => {
                if is_symlink_or_reparse_point(&meta) {
                    return Err(ZeexError::InvalidPath {
                        path: reported_path.to_owned(),
                        reason: String::from("path escapes storage root through symlink or mount"),
                    });
                }
                if !meta.is_dir() {
                    return Ok(None);
                }
                current_dir = open_regular_subdir(
                    &current_dir,
                    segment,
                    reported_path,
                    "parent path component is not a directory",
                )?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(map_io_error(reported_path, &error)),
        }
    }
    Ok(Some(current_dir))
}

fn reserve_trash_item_id(
    _lock: &TrashLockGuard<'_>,
    dirs: &TrashDirectories,
) -> Result<(TrashItemId, u64), ZeexError> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = duration.as_secs();
    let nanos = duration.subsec_nanos();
    let pid = process::id();

    for _ in 0..MAX_TRASH_ID_ATTEMPTS {
        let sequence = TRASH_ITEM_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let raw_id = format!("trash-{secs:016x}-{nanos:08x}-{sequence:016x}-{pid:08x}");
        let id = TrashItemId::new(raw_id)?;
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
            return Ok((id, secs));
        }
    }

    Err(ZeexError::Internal {
        detail: String::from("exhausted attempts to allocate unique trash item identifier"),
    })
}

impl StorageRoot {
    fn acquire_trash_lock(&self) -> Result<TrashLockGuard<'_>, ZeexError> {
        #[cfg(test)]
        notify_before_trash_lock();

        let in_process_guard = self.trash_coordinator().lock_state();
        let temp_dir = self.ensure_internal_temp_dir_handle()?;
        match temp_dir.symlink_metadata(TRASH_LOCK_FILE_NAME) {
            Ok(meta) => {
                if is_symlink_or_reparse_point(&meta) {
                    return Err(ZeexError::InvalidPath {
                        path: TRASH_LOCK_REPORTED_PATH.to_owned(),
                        reason: String::from(
                            "internal trash lock path escapes storage root through symlink or mount",
                        ),
                    });
                }
                if !meta.is_file() {
                    return Err(ZeexError::InvalidPath {
                        path: TRASH_LOCK_REPORTED_PATH.to_owned(),
                        reason: String::from("internal trash lock path is not a regular file"),
                    });
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(map_io_error(TRASH_LOCK_REPORTED_PATH, &error)),
        }

        let mut options = CapOpenOptions::new();
        options.read(true).write(true).create(true);
        let cap_file = temp_dir
            .open_with(TRASH_LOCK_FILE_NAME, &options)
            .map_err(|error| map_io_error(TRASH_LOCK_REPORTED_PATH, &error))?;
        let meta = cap_file
            .metadata()
            .map_err(|error| map_io_error(TRASH_LOCK_REPORTED_PATH, &error))?;
        if is_symlink_or_reparse_point(&meta) || !meta.is_file() {
            return Err(ZeexError::InvalidPath {
                path: TRASH_LOCK_REPORTED_PATH.to_owned(),
                reason: String::from("internal trash lock path is not a regular file"),
            });
        }
        let os_lock_file = cap_file.into_std();
        os_lock_file
            .lock()
            .map_err(|error| map_io_error(TRASH_LOCK_REPORTED_PATH, &error))?;
        Ok(TrashLockGuard {
            os_lock_file,
            _in_process_guard: in_process_guard,
        })
    }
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
    ) -> Result<PreparedTrashMove<'_>, ZeexError> {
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

        let lock = self.acquire_trash_lock()?;
        let dirs = self.ensure_trash_directories()?;
        let (id, deleted_unix_secs) = reserve_trash_item_id(&lock, &dirs)?;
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
            lock,
            dirs,
            from_parent,
            from_leaf,
            from_owned,
            from_relative: fresh.relative_path().to_owned(),
            meta_file_name,
            metadata,
        })
    }

    fn commit_trash_move_cross_device_dir(
        &self,
        source: &CrossDeviceTrashSource<'_>,
    ) -> Result<TrashItemMetadata, ZeexError> {
        let _ = open_regular_subdir(
            source.from_parent,
            source.from_leaf,
            source.from_relative,
            "source path is not a directory",
        )?;
        let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];
        let stage_dest_segments = vec![
            INTERNAL_TRASH_DIR_NAME.to_owned(),
            TRASH_ITEMS_SUBDIR.to_owned(),
        ];
        let stage_dest_relative = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_ITEMS_SUBDIR}");
        let (mut stage_guard, _) = self.stage_directory_tree(
            source.from_owned.to_vec(),
            source.from_relative,
            stage_dest_segments,
            &stage_dest_relative,
            &mut buffer,
        )?;

        let lock = self.acquire_trash_lock()?;
        let dirs = self.ensure_trash_directories()?;
        let (id, deleted_unix_secs) = reserve_trash_item_id(&lock, &dirs)?;
        let meta_file_name = TrashDirectories::meta_file_name(&id);
        let metadata = TrashItemMetadata {
            id: id.clone(),
            original_relative_path: source.from_relative.to_owned(),
            original_name: source.from_leaf.to_owned(),
            kind: kind_from_cap_metadata(source.source_meta),
            size_bytes: source.size_bytes,
            deleted_unix_secs,
            reason: source.reason,
        };

        if let Err(error) =
            self.write_trash_metadata_atomically(&dirs.meta_dir, &meta_file_name, &metadata)
        {
            let _ = remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, id.as_str());
            let _ = sync_dir_handle(&dirs.meta_dir, id.as_str());
            return Err(error);
        }

        if let Err(error) =
            ensure_target_slot_available(&dirs.items_dir, id.as_str(), id.as_str(), false)
        {
            cleanup_uncommitted_trash_move(
                &dirs,
                source.from_parent,
                source.from_leaf,
                &id,
                &meta_file_name,
            );
            return Err(error);
        }

        if let Err(error) =
            stage_guard
                .temp_dir()
                .rename(stage_guard.dir_name(), &dirs.items_dir, id.as_str())
        {
            cleanup_uncommitted_trash_move(
                &dirs,
                source.from_parent,
                source.from_leaf,
                &id,
                &meta_file_name,
            );
            return Err(map_io_error(id.as_str(), &error));
        }
        stage_guard.disarm();

        if let Err(error) = sync_dir_handle(&dirs.items_dir, id.as_str())
            .and_then(|()| sync_dir_handle(stage_guard.temp_dir(), INTERNAL_TEMP_DIR_NAME))
        {
            cleanup_uncommitted_trash_move(
                &dirs,
                source.from_parent,
                source.from_leaf,
                &id,
                &meta_file_name,
            );
            return Err(error);
        }

        drop(stage_guard);
        drop(lock);

        remove_entry_in_dir(source.from_parent, source.from_leaf, source.from_relative)?;
        sync_dir_handle(source.from_parent, source.from_relative)?;
        Ok(metadata)
    }

    fn commit_trash_move_cross_device_file(
        &self,
        source: &CrossDeviceTrashSource<'_>,
    ) -> Result<TrashItemMetadata, ZeexError> {
        let mut source_file =
            open_regular_file_read(source.from_parent, source.from_leaf, source.from_relative)?;
        let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];
        let (mut temp_guard, bytes_copied) =
            self.stage_file_in_temp(source.from_relative, &mut source_file, &mut buffer)?;
        drop(source_file);

        let lock = self.acquire_trash_lock()?;
        let dirs = self.ensure_trash_directories()?;
        let (id, deleted_unix_secs) = reserve_trash_item_id(&lock, &dirs)?;
        let meta_file_name = TrashDirectories::meta_file_name(&id);
        let metadata = TrashItemMetadata {
            id: id.clone(),
            original_relative_path: source.from_relative.to_owned(),
            original_name: source.from_leaf.to_owned(),
            kind: kind_from_cap_metadata(source.source_meta),
            size_bytes: source.size_bytes,
            deleted_unix_secs,
            reason: source.reason,
        };

        if let Err(error) =
            self.write_trash_metadata_atomically(&dirs.meta_dir, &meta_file_name, &metadata)
        {
            let _ = remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, id.as_str());
            let _ = sync_dir_handle(&dirs.meta_dir, id.as_str());
            return Err(error);
        }

        if let Err(error) = publish_temp_file_into_dir(
            &mut temp_guard,
            &dirs.items_dir,
            id.as_str(),
            id.as_str(),
            PublishMode::CreateNewOnly,
        ) {
            cleanup_uncommitted_trash_move(
                &dirs,
                source.from_parent,
                source.from_leaf,
                &id,
                &meta_file_name,
            );
            return Err(error);
        }

        let dest_meta = match dirs.items_dir.symlink_metadata(id.as_str()) {
            Ok(meta) => meta,
            Err(error) => {
                cleanup_uncommitted_trash_move(
                    &dirs,
                    source.from_parent,
                    source.from_leaf,
                    &id,
                    &meta_file_name,
                );
                return Err(map_io_error(id.as_str(), &error));
            }
        };
        if dest_meta.len() != bytes_copied {
            cleanup_uncommitted_trash_move(
                &dirs,
                source.from_parent,
                source.from_leaf,
                &id,
                &meta_file_name,
            );
            return Err(ZeexError::Internal {
                detail: format!(
                    "destination size verification failed after cross-device move to {}",
                    id.as_str()
                ),
            });
        }

        drop(temp_guard);
        drop(lock);

        remove_entry_in_dir(source.from_parent, source.from_leaf, source.from_relative)?;
        sync_dir_handle(source.from_parent, source.from_relative)?;
        Ok(metadata)
    }

    fn dispatch_cross_device_trash_move(
        &self,
        source: &CrossDeviceTrashSource<'_>,
    ) -> Result<TrashItemMetadata, ZeexError> {
        if source.source_meta.is_dir() {
            return self.commit_trash_move_cross_device_dir(source);
        }
        if source.source_meta.is_file() {
            return self.commit_trash_move_cross_device_file(source);
        }
        Err(ZeexError::InvalidPath {
            path: source.from_relative.to_owned(),
            reason: String::from("unsupported filesystem entry type for cross-device move"),
        })
    }

    fn commit_trash_move(
        &self,
        prepared: PreparedTrashMove<'_>,
    ) -> Result<TrashItemMetadata, ZeexError> {
        let PreparedTrashMove {
            lock,
            dirs,
            from_parent,
            from_leaf,
            from_owned,
            from_relative,
            meta_file_name,
            metadata,
        } = prepared;

        let source_meta = match from_parent.symlink_metadata(&from_leaf) {
            Ok(meta) => meta,
            Err(error) => {
                cleanup_uncommitted_trash_move(
                    &dirs,
                    &from_parent,
                    &from_leaf,
                    &metadata.id,
                    &meta_file_name,
                );
                drop(lock);
                return Err(map_io_error(&from_relative, &error));
            }
        };
        if is_symlink_or_reparse_point(&source_meta) {
            cleanup_uncommitted_trash_move(
                &dirs,
                &from_parent,
                &from_leaf,
                &metadata.id,
                &meta_file_name,
            );
            drop(lock);
            return Err(ZeexError::InvalidPath {
                path: from_relative,
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }
        if let Err(error) = ensure_target_slot_available(
            &dirs.items_dir,
            metadata.id.as_str(),
            metadata.id.as_str(),
            false,
        ) {
            cleanup_uncommitted_trash_move(
                &dirs,
                &from_parent,
                &from_leaf,
                &metadata.id,
                &meta_file_name,
            );
            drop(lock);
            return Err(error);
        }

        #[cfg(test)]
        let force_exdev = is_cross_device_move_forced();
        #[cfg(not(test))]
        let force_exdev = false;

        if !force_exdev {
            match from_parent.rename(&from_leaf, &dirs.items_dir, metadata.id.as_str()) {
                Ok(()) => {
                    sync_dir_handle(&dirs.items_dir, metadata.id.as_str())?;
                    sync_dir_handle(&from_parent, &from_relative)?;
                    drop(lock);
                    return Ok(metadata);
                }
                Err(error) if is_cross_device_error(&error) => {}
                Err(error) => {
                    cleanup_uncommitted_trash_move(
                        &dirs,
                        &from_parent,
                        &from_leaf,
                        &metadata.id,
                        &meta_file_name,
                    );
                    drop(lock);
                    return Err(map_io_error(metadata.id.as_str(), &error));
                }
            }
        }

        let _ = remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, metadata.id.as_str());
        let _ = sync_dir_handle(&dirs.meta_dir, metadata.id.as_str());
        drop(lock);

        let source = CrossDeviceTrashSource {
            from_parent: &from_parent,
            from_leaf: &from_leaf,
            from_owned: &from_owned,
            from_relative: &from_relative,
            source_meta: &source_meta,
            size_bytes: metadata.size_bytes,
            reason: metadata.reason,
        };
        self.dispatch_cross_device_trash_move(&source)
    }

    fn move_validated_to_trash_locked(
        &self,
        lock: &TrashLockGuard<'_>,
        validated: &ValidatedPath,
        reason: TrashReason,
    ) -> Result<TrashItemMetadata, ZeexError> {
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
        let size_bytes = compute_entry_size_bytes_confined(
            &from_parent,
            &from_leaf,
            &source_meta,
            fresh.relative_path(),
        )?;

        let dirs = self.ensure_trash_directories()?;
        let (id, deleted_unix_secs) = reserve_trash_item_id(lock, &dirs)?;
        let meta_file_name = TrashDirectories::meta_file_name(&id);
        let from_owned = owned_segments(&from_segments);
        let metadata = TrashItemMetadata {
            id: id.clone(),
            original_relative_path: fresh.relative_path().to_owned(),
            original_name: from_leaf.clone(),
            kind: kind_from_cap_metadata(&source_meta),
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

        let to_owned = TrashDirectories::item_segments(&metadata.id);
        let from_target = ConfinedEntryTarget {
            parent_dir: &from_parent,
            leaf: &from_leaf,
            segments: &from_owned,
            reported_path: fresh.relative_path(),
        };
        let to_target = ConfinedEntryTarget {
            parent_dir: &dirs.items_dir,
            leaf: metadata.id.as_str(),
            segments: &to_owned,
            reported_path: metadata.id.as_str(),
        };

        match self.move_entry_between_dirs(&from_target, &to_target) {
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
        }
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
        if self.existing_trash_directories()?.is_none() {
            return Err(ZeexError::NotFound {
                path: trashed.id.as_str().to_owned(),
            });
        }
        let lock = self.acquire_trash_lock()?;
        self.rollback_trashed_entry_locked(&lock, trashed)
    }

    fn rollback_trashed_entry_locked(
        &self,
        _lock: &TrashLockGuard<'_>,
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

    fn ensure_single_restore_parent_dir(
        current_dir: &Dir,
        segment: &str,
        ancestor_path: &str,
        reported_target: &str,
    ) -> Result<(Dir, Option<CreatedParentDir>), ZeexError> {
        let created = match current_dir.symlink_metadata(segment) {
            Ok(meta) => {
                if is_symlink_or_reparse_point(&meta) {
                    return Err(ZeexError::InvalidPath {
                        path: reported_target.to_owned(),
                        reason: String::from("path escapes storage root through symlink or mount"),
                    });
                }
                if !meta.is_dir() {
                    return Err(ZeexError::InvalidPath {
                        path: reported_target.to_owned(),
                        reason: String::from("parent path component is not a directory"),
                    });
                }
                false
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match current_dir.create_dir(segment) {
                    Ok(()) => true,
                    Err(create_error) if create_error.kind() == io::ErrorKind::AlreadyExists => {
                        false
                    }
                    Err(create_error) => return Err(map_io_error(reported_target, &create_error)),
                }
            }
            Err(error) => return Err(map_io_error(reported_target, &error)),
        };

        let next_dir = match open_regular_subdir(
            current_dir,
            segment,
            reported_target,
            "parent path component is not a directory",
        ) {
            Ok(dir) => dir,
            Err(open_error) => {
                if created {
                    let _ = current_dir.remove_dir(segment);
                }
                return Err(open_error);
            }
        };
        if let Err(sync_error) = sync_dir_handle(current_dir, ancestor_path) {
            if created {
                let _ = current_dir.remove_dir(segment);
            }
            return Err(sync_error);
        }
        let created_entry = if created {
            let cleanup_parent = match clone_dir(current_dir, reported_target) {
                Ok(dir) => dir,
                Err(clone_error) => {
                    let _ = current_dir.remove_dir(segment);
                    return Err(clone_error);
                }
            };
            Some(CreatedParentDir {
                parent_dir: cleanup_parent,
                name: segment.to_owned(),
            })
        } else {
            None
        };
        Ok((next_dir, created_entry))
    }

    fn ensure_missing_parents_for_restore(
        &self,
        parent_segments: &[&str],
        reported_target: &str,
    ) -> Result<(Dir, Vec<CreatedParentDir>), ZeexError> {
        let mut current_dir = clone_dir(self.root_dir(), reported_target)?;
        let mut created_parents = Vec::new();
        let mut ancestor_path = String::new();

        for segment in parent_segments {
            if !ancestor_path.is_empty() {
                ancestor_path.push('/');
            }
            ancestor_path.push_str(segment);
            let (next_dir, created_entry) = match Self::ensure_single_restore_parent_dir(
                &current_dir,
                segment,
                &ancestor_path,
                reported_target,
            ) {
                Ok(result) => result,
                Err(error) => {
                    cleanup_created_parents(&created_parents);
                    return Err(error);
                }
            };
            if let Some(entry) = created_entry {
                created_parents.push(entry);
            }
            current_dir = next_dir;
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

    fn enforce_pre_reconcile_durability_barrier(
        &self,
        dirs: &TrashDirectories,
        metadata: &TrashItemMetadata,
    ) -> Result<(), ZeexError> {
        sync_dir_handle(&dirs.items_dir, metadata.id.as_str())?;
        if let Ok(segments) = parse_non_root_segments(&metadata.original_relative_path)
            && let Some((_, parent_segments)) = segments.split_last()
            && let Some(parent_dir) = try_open_existing_regular_parent_dir(
                self.root_dir(),
                parent_segments,
                &metadata.original_relative_path,
            )?
        {
            sync_dir_handle(&parent_dir, &metadata.original_relative_path)?;
        }
        Ok(())
    }

    fn inspect_or_reconcile_trash_payload_locked(
        &self,
        _lock: &TrashLockGuard<'_>,
        dirs: &TrashDirectories,
        metadata: &TrashItemMetadata,
        meta_file_name: &str,
        payload_reported_path: &str,
        propagate_orphan_remove_error: bool,
    ) -> Result<TrashPayloadStatus, ZeexError> {
        let item_id = metadata.id.as_str();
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
                self.enforce_pre_reconcile_durability_barrier(dirs, metadata)?;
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
        if self.existing_trash_directories()?.is_none() {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        }
        let lock = self.acquire_trash_lock()?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        };
        let meta_file_name = TrashDirectories::meta_file_name(item_id);
        let metadata = read_trash_metadata_file(&dirs.meta_dir, &meta_file_name, item_id.as_str())?;
        match self.inspect_or_reconcile_trash_payload_locked(
            &lock,
            &dirs,
            &metadata,
            &meta_file_name,
            item_id.as_str(),
            false,
        )? {
            TrashPayloadStatus::Committed(_) => Ok(metadata),
            TrashPayloadStatus::OrphanRemoved => Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            }),
        }
    }

    fn list_trash_locked(
        &self,
        lock: &TrashLockGuard<'_>,
        dirs: &TrashDirectories,
    ) -> Result<Vec<TrashItemMetadata>, ZeexError> {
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
            if let TrashPayloadStatus::Committed(_) = self
                .inspect_or_reconcile_trash_payload_locked(
                    lock,
                    dirs,
                    &metadata,
                    &file_name,
                    &payload_reported,
                    false,
                )?
            {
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

    pub fn list_trash(&self) -> Result<Vec<TrashItemMetadata>, ZeexError> {
        if self.existing_trash_directories()?.is_none() {
            return Ok(Vec::new());
        }
        let lock = self.acquire_trash_lock()?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Ok(Vec::new());
        };
        self.list_trash_locked(&lock, &dirs)
    }

    fn move_trash_payload_and_delete_meta(
        &self,
        dirs: &TrashDirectories,
        item_id: &TrashItemId,
        meta_file_name: &str,
        to_target: &ConfinedEntryTarget<'_>,
    ) -> Result<(), ZeexError> {
        if let Some((_, parent_segments)) = to_target.segments.split_last() {
            sync_confined_ancestor_dirs(self.root_dir(), parent_segments, to_target.reported_path)?;
        }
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
        if self.existing_trash_directories()?.is_none() {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        }
        let lock = self.acquire_trash_lock()?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        };

        let meta_file_name = TrashDirectories::meta_file_name(item_id);
        let item = read_trash_metadata_file(&dirs.meta_dir, &meta_file_name, item_id.as_str())?;
        let payload_meta = match self.inspect_or_reconcile_trash_payload_locked(
            &lock,
            &dirs,
            &item,
            &meta_file_name,
            item_id.as_str(),
            false,
        )? {
            TrashPayloadStatus::Committed(meta) => meta,
            TrashPayloadStatus::OrphanRemoved => {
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
                    self.restore_conflicting_trash_item(&lock, item, &context, resolution)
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
        lock: &TrashLockGuard<'_>,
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
                let replaced = self.move_validated_to_trash_locked(
                    lock,
                    context.target,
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
                        let _ = self.rollback_trashed_entry_locked(lock, &replaced);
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
                    let _ = self.rollback_trashed_entry_locked(lock, &replaced);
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
        if self.existing_trash_directories()?.is_none() {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        }
        let lock = self.acquire_trash_lock()?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        };

        let meta_file_name = TrashDirectories::meta_file_name(item_id);
        let metadata = read_trash_metadata_file(&dirs.meta_dir, &meta_file_name, item_id.as_str())?;

        match self.inspect_or_reconcile_trash_payload_locked(
            &lock,
            &dirs,
            &metadata,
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
            TrashPayloadStatus::OrphanRemoved => Ok(()),
        }
    }

    pub fn empty_trash(&self) -> Result<u64, ZeexError> {
        if self.existing_trash_directories()?.is_none() {
            return Ok(0);
        }
        let lock = self.acquire_trash_lock()?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Ok(0);
        };

        let items = self.list_trash_locked(&lock, &dirs)?;
        let mut removed_count: u64 = 0;

        for item in items {
            let meta_file_name = TrashDirectories::meta_file_name(&item.id);
            remove_regular_entry_in_dir(&dirs.items_dir, item.id.as_str(), item.id.as_str())?;
            sync_dir_handle(&dirs.items_dir, item.id.as_str())?;
            remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, item.id.as_str())?;
            sync_dir_handle(&dirs.meta_dir, item.id.as_str())?;
            removed_count = removed_count.saturating_add(1);
        }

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
            let meta_file_name = format!("{entry_name}.json");
            let should_remove = match dirs.meta_dir.symlink_metadata(&meta_file_name) {
                Ok(_) => false,
                Err(error) if error.kind() == io::ErrorKind::NotFound => true,
                Err(error) => return Err(map_io_error(&entry_name, &error)),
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
        use std::sync::atomic::AtomicBool;
        use std::thread;
        use std::time::Duration;

        let writer_root = StorageRoot::new(temp_path)?;
        let reader_root = StorageRoot::new(temp_path)?;

        let file_path = writer_root.resolve_non_root(file_name)?;
        writer_root.atomic_write_bytes(&file_path, contents)?;

        let prepared = writer_root.prepare_trash_metadata(&file_path, TrashReason::Deleted)?;
        let item_id = prepared.metadata.id.clone();
        let meta_path = writer_root
            .internal_trash_dir()
            .join(TRASH_META_SUBDIR)
            .join(TrashDirectories::meta_file_name(&item_id));
        let payload_path = writer_root
            .internal_trash_dir()
            .join(TRASH_ITEMS_SUBDIR)
            .join(item_id.as_str());
        assert!(meta_path.is_file());
        assert!(!payload_path.exists());

        let reader_at_lock = Arc::new(Barrier::new(2));
        let reader_finished = Arc::new(AtomicBool::new(false));

        let hook_meta_path = meta_path.clone();
        let hook_payload_path = payload_path.clone();
        let hook_at_lock = Arc::clone(&reader_at_lock);
        let thread_finished = Arc::clone(&reader_finished);
        let reader_item_id = item_id.clone();

        let reader_handle = thread::spawn(move || -> Result<T, ZeexError> {
            let mut fired = false;
            let _guard = ScopedBeforeTrashLockHookGuard::install(move || {
                if !fired {
                    fired = true;
                    assert!(hook_meta_path.is_file());
                    assert!(!hook_payload_path.exists());
                    let _ = hook_at_lock.wait();
                }
            });
            let result = reader_op(&reader_root, &reader_item_id);
            thread_finished.store(true, Ordering::SeqCst);
            result
        });

        let _ = reader_at_lock.wait();
        thread::sleep(Duration::from_millis(40));
        assert!(!reader_finished.load(Ordering::SeqCst));
        assert!(meta_path.is_file());
        assert!(!payload_path.exists());

        let committed = writer_root.commit_trash_move(prepared)?;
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
    fn empty_trash_leftover_sweep_preserves_concurrently_committed_item() -> TestResult {
        use crate::fs::confined::ScopedDirSyncFaultGuard;
        use std::sync::Barrier;
        use std::sync::atomic::AtomicBool;
        use std::thread;
        use std::time::Duration;

        let temp = TrashUnitTempDir::create("empty-trash-sweep-race")?;
        let writer_root = StorageRoot::new(temp.path())?;
        let emptier_root = StorageRoot::new(temp.path())?;

        let old_file = writer_root.resolve_non_root("old.txt")?;
        writer_root.atomic_write_bytes(&old_file, b"old-bytes")?;
        let old_item = writer_root.move_to_trash("old.txt", TrashReason::Deleted)?;

        let fresh_file = writer_root.resolve_non_root("fresh.txt")?;
        writer_root.atomic_write_bytes(&fresh_file, b"fresh-payload")?;

        let emptier_in_delete = Arc::new(Barrier::new(2));
        let writer_at_lock = Arc::new(Barrier::new(2));
        let writer_finished = Arc::new(AtomicBool::new(false));

        let old_id = old_item.id.as_str().to_owned();
        let emp_reached = Arc::clone(&emptier_in_delete);
        let emp_wait_writer = Arc::clone(&writer_at_lock);
        let emp_writer_finished = Arc::clone(&writer_finished);
        let emptier_handle = thread::spawn(move || -> Result<u64, ZeexError> {
            let mut paused = false;
            let _guard = ScopedDirSyncFaultGuard::install(move |reported_path| {
                if !paused && reported_path == old_id {
                    paused = true;
                    let _ = emp_reached.wait();
                    let _ = emp_wait_writer.wait();
                    thread::sleep(Duration::from_millis(40));
                    assert!(!emp_writer_finished.load(Ordering::SeqCst));
                }
                None
            });
            emptier_root.empty_trash()
        });

        let _ = emptier_in_delete.wait();
        let mut hook_fired = false;
        let main_at_lock = Arc::clone(&writer_at_lock);
        let _lock_hook = ScopedBeforeTrashLockHookGuard::install(move || {
            if !hook_fired {
                hook_fired = true;
                let _ = main_at_lock.wait();
            }
        });
        let fresh_item = writer_root.move_to_trash("fresh.txt", TrashReason::Deleted)?;
        writer_finished.store(true, Ordering::SeqCst);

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

    const ENV_TRASH_CHILD_ROOT: &str = "ZEEX_TEST_CROSS_PROC_TRASH_ROOT";
    const ENV_TRASH_CHILD_ITEM_ID: &str = "ZEEX_TEST_CROSS_PROC_TRASH_ITEM_ID";
    const ENV_TRASH_CHILD_READY: &str = "ZEEX_TEST_CROSS_PROC_TRASH_READY";

    #[test]
    fn cross_process_trash_lock_child_helper() -> TestResult {
        let Some(root_raw) = std::env::var_os(ENV_TRASH_CHILD_ROOT) else {
            return Ok(());
        };
        let raw_item_id =
            std::env::var(ENV_TRASH_CHILD_ITEM_ID).map_err(|_| "missing trash child item id")?;
        let ready_path = PathBuf::from(
            std::env::var_os(ENV_TRASH_CHILD_READY).ok_or("missing trash child ready path")?,
        );

        let item_id = TrashItemId::new(raw_item_id)?;
        let root = StorageRoot::new(PathBuf::from(root_raw))?;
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

        let ready_tmp = ready_path.with_extension("tmp");
        fs::write(&ready_tmp, b"ready")?;
        fs::rename(&ready_tmp, &ready_path)?;

        let listed = root.list_trash()?;
        let fetched = root.get_trash_item(&item_id)?;
        assert_eq!(listed.len(), 1);
        let first = listed.first().ok_or("expected committed item in list")?;
        assert_eq!(first.id, item_id);
        assert_eq!(fetched.id, item_id);
        Ok(())
    }

    #[test]
    fn cross_process_trash_lock_prevents_orphan_deletion_during_in_flight_move() -> TestResult {
        use std::process::{Command, Stdio};
        use std::thread;
        use std::time::{Duration, Instant};

        let temp = TrashUnitTempDir::create("cross-proc-trash-lock")?;
        let storage_dir = temp.path().join("storage");
        fs::create_dir_all(&storage_dir)?;
        let ready_file = temp.path().join("trash-child-ready.txt");

        let root = StorageRoot::new(&storage_dir)?;
        let target = root.resolve_non_root("cross_proc.txt")?;
        root.atomic_write_bytes(&target, b"cross-process-trash-bytes")?;

        let prepared = root.prepare_trash_metadata(&target, TrashReason::Deleted)?;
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

        let current_exe = std::env::current_exe()?;
        let mut child = Command::new(current_exe)
            .arg("--exact")
            .arg("trash::store::tests::cross_process_trash_lock_child_helper")
            .arg("--nocapture")
            .env(ENV_TRASH_CHILD_ROOT, &storage_dir)
            .env(ENV_TRASH_CHILD_ITEM_ID, item_id.as_str())
            .env(ENV_TRASH_CHILD_READY, &ready_file)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let deadline = Instant::now() + Duration::from_secs(15);
        while !ready_file.is_file() {
            if let Some(status) = child.try_wait()? {
                let output = child.wait_with_output()?;
                return Err(format!(
                    "trash child exited early with {status}: stdout={}, stderr={}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                )
                .into());
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                return Err("timed out waiting for trash child readiness".into());
            }
            thread::sleep(Duration::from_millis(10));
        }

        thread::sleep(Duration::from_millis(200));
        assert!(child.try_wait()?.is_none());
        assert!(meta_path.is_file());
        assert!(!payload_path.exists());

        let committed = root.commit_trash_move(prepared)?;
        assert_eq!(committed.id, item_id);

        let output = child.wait_with_output()?;
        if !output.status.success() {
            return Err(format!(
                "trash child failed with {}: stdout={}, stderr={}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }

        assert!(matches!(
            root.restore_from_trash(&committed.id, None)?,
            RestoreOutcome::Restored { .. }
        ));
        assert_eq!(
            fs::read(target.resolved_path())?,
            b"cross-process-trash-bytes"
        );
        Ok(())
    }

    #[test]
    fn concurrent_reader_during_restore_before_dir_sync_cannot_delete_metadata_prematurely()
    -> TestResult {
        use crate::fs::confined::ScopedDirSyncFaultGuard;
        use std::sync::Barrier;
        use std::sync::atomic::AtomicBool;
        use std::thread;
        use std::time::Duration;

        let temp = TrashUnitTempDir::create("restore-before-sync-interleave")?;
        let restorer_root = StorageRoot::new(temp.path())?;
        let reader_root = StorageRoot::new(temp.path())?;

        restorer_root.create_directory("docs")?;
        let target = restorer_root.resolve_non_root("docs/restore_sync.txt")?;
        restorer_root.atomic_write_bytes(&target, b"restore-sync-data")?;
        let item = restorer_root.move_to_trash("docs/restore_sync.txt", TrashReason::Deleted)?;

        let meta_path = restorer_root
            .internal_trash_dir()
            .join(TRASH_META_SUBDIR)
            .join(TrashDirectories::meta_file_name(&item.id));
        let payload_path = restorer_root
            .internal_trash_dir()
            .join(TRASH_ITEMS_SUBDIR)
            .join(item.id.as_str());
        let restored_path = target.resolved_path().to_path_buf();

        let restore_before_sync = Arc::new(Barrier::new(2));
        let reader_at_lock = Arc::new(Barrier::new(2));
        let reader_finished = Arc::new(AtomicBool::new(false));

        let hook_before_sync = Arc::clone(&restore_before_sync);
        let hook_reader_at_lock = Arc::clone(&reader_at_lock);
        let hook_reader_finished = Arc::clone(&reader_finished);
        let hook_meta_path = meta_path.clone();
        let hook_payload_path = payload_path.clone();
        let hook_restored_path = restored_path.clone();
        let restore_item_id = item.id.clone();

        let restore_handle = thread::spawn(move || -> Result<RestoreOutcome, ZeexError> {
            let mut paused = false;
            let _sync_guard = ScopedDirSyncFaultGuard::install(move |reported_path| {
                if !paused && reported_path == "docs/restore_sync.txt" {
                    paused = true;
                    assert!(!hook_payload_path.exists());
                    assert!(hook_meta_path.is_file());
                    assert!(hook_restored_path.is_file());
                    let _ = hook_before_sync.wait();
                    let _ = hook_reader_at_lock.wait();
                    thread::sleep(Duration::from_millis(40));
                    assert!(!hook_reader_finished.load(Ordering::SeqCst));
                    assert!(hook_meta_path.is_file());
                }
                None
            });
            restorer_root.restore_from_trash(&restore_item_id, None)
        });

        let _ = restore_before_sync.wait();
        let mut reader_hook_fired = false;
        let main_reader_at_lock = Arc::clone(&reader_at_lock);
        let main_meta_path = meta_path.clone();
        let main_payload_path = payload_path.clone();
        let _lock_hook = ScopedBeforeTrashLockHookGuard::install(move || {
            if !reader_hook_fired {
                reader_hook_fired = true;
                assert!(!main_payload_path.exists());
                assert!(main_meta_path.is_file());
                let _ = main_reader_at_lock.wait();
            }
        });
        let listed = reader_root.list_trash()?;
        reader_finished.store(true, Ordering::SeqCst);

        let outcome = restore_handle
            .join()
            .map_err(|_| "restore thread panicked during sync interleaving")??;
        assert!(matches!(outcome, RestoreOutcome::Restored { .. }));
        assert_eq!(listed, Vec::new());
        assert!(!meta_path.exists());
        assert_eq!(fs::read(&restored_path)?, b"restore-sync-data");
        Ok(())
    }

    #[test]
    fn concurrent_reader_during_permanent_delete_before_dir_sync_cannot_delete_metadata_prematurely()
    -> TestResult {
        use crate::fs::confined::ScopedDirSyncFaultGuard;
        use std::sync::Barrier;
        use std::sync::atomic::AtomicBool;
        use std::thread;
        use std::time::Duration;

        let temp = TrashUnitTempDir::create("perm-delete-before-sync-interleave")?;
        let deleter_root = StorageRoot::new(temp.path())?;
        let reader_root = StorageRoot::new(temp.path())?;

        let target = deleter_root.resolve_non_root("perm_sync.txt")?;
        deleter_root.atomic_write_bytes(&target, b"perm-sync-data")?;
        let item = deleter_root.move_to_trash("perm_sync.txt", TrashReason::Deleted)?;

        let meta_path = deleter_root
            .internal_trash_dir()
            .join(TRASH_META_SUBDIR)
            .join(TrashDirectories::meta_file_name(&item.id));
        let payload_path = deleter_root
            .internal_trash_dir()
            .join(TRASH_ITEMS_SUBDIR)
            .join(item.id.as_str());

        let delete_before_sync = Arc::new(Barrier::new(2));
        let reader_at_lock = Arc::new(Barrier::new(2));
        let reader_finished = Arc::new(AtomicBool::new(false));

        let hook_before_sync = Arc::clone(&delete_before_sync);
        let hook_reader_at_lock = Arc::clone(&reader_at_lock);
        let hook_reader_finished = Arc::clone(&reader_finished);
        let hook_meta_path = meta_path.clone();
        let hook_payload_path = payload_path.clone();
        let expected_id = item.id.as_str().to_owned();
        let delete_item_id = item.id.clone();

        let delete_handle = thread::spawn(move || -> Result<(), ZeexError> {
            let mut paused = false;
            let _sync_guard = ScopedDirSyncFaultGuard::install(move |reported_path| {
                if !paused && reported_path == expected_id {
                    paused = true;
                    assert!(!hook_payload_path.exists());
                    assert!(hook_meta_path.is_file());
                    let _ = hook_before_sync.wait();
                    let _ = hook_reader_at_lock.wait();
                    thread::sleep(Duration::from_millis(40));
                    assert!(!hook_reader_finished.load(Ordering::SeqCst));
                    assert!(hook_meta_path.is_file());
                }
                None
            });
            deleter_root.delete_trash_item_permanently(&delete_item_id)
        });

        let _ = delete_before_sync.wait();
        let mut reader_hook_fired = false;
        let main_reader_at_lock = Arc::clone(&reader_at_lock);
        let main_meta_path = meta_path.clone();
        let main_payload_path = payload_path.clone();
        let _lock_hook = ScopedBeforeTrashLockHookGuard::install(move || {
            if !reader_hook_fired {
                reader_hook_fired = true;
                assert!(!main_payload_path.exists());
                assert!(main_meta_path.is_file());
                let _ = main_reader_at_lock.wait();
            }
        });
        let listed = reader_root.list_trash()?;
        reader_finished.store(true, Ordering::SeqCst);

        delete_handle
            .join()
            .map_err(|_| "delete thread panicked during sync interleaving")??;
        assert_eq!(listed, Vec::new());
        assert!(!meta_path.exists());
        assert!(!payload_path.exists());
        Ok(())
    }

    #[test]
    fn failed_dir_sync_during_restore_preserves_metadata_and_reconciliation_enforces_durability_barrier()
    -> TestResult {
        use crate::fs::confined::ScopedDirSyncFaultGuard;

        let temp = TrashUnitTempDir::create("restore-sync-failure-reconcile-barrier")?;
        let root = StorageRoot::new(temp.path())?;

        root.create_directory("nested")?;
        let file_a = root.resolve_non_root("nested/recover_parent.txt")?;
        root.atomic_write_bytes(&file_a, b"parent-sync-data")?;
        let item_a = root.move_to_trash("nested/recover_parent.txt", TrashReason::Deleted)?;
        let meta_a = root
            .internal_trash_dir()
            .join(TRASH_META_SUBDIR)
            .join(TrashDirectories::meta_file_name(&item_a.id));

        let parent_sync_fault = ScopedDirSyncFaultGuard::install(|reported_path| {
            if reported_path == "nested/recover_parent.txt" {
                Some(io::Error::other("simulated parent dir sync failure"))
            } else {
                None
            }
        });
        assert!(matches!(
            root.restore_from_trash(&item_a.id, None),
            Err(ZeexError::Internal { .. })
        ));
        assert!(meta_a.is_file());
        assert_eq!(fs::read(file_a.resolved_path())?, b"parent-sync-data");

        assert!(matches!(root.list_trash(), Err(ZeexError::Internal { .. })));
        assert!(meta_a.is_file());
        drop(parent_sync_fault);

        let id_a = item_a.id.as_str().to_owned();
        let items_sync_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
            if reported_path == id_a {
                Some(io::Error::other("simulated items dir sync failure"))
            } else {
                None
            }
        });
        assert!(matches!(
            root.get_trash_item(&item_a.id),
            Err(ZeexError::Internal { .. })
        ));
        assert!(meta_a.is_file());
        drop(items_sync_fault);

        assert_eq!(root.list_trash()?, Vec::new());
        assert!(!meta_a.exists());

        let file_b = root.resolve_non_root("nested/recover_items.txt")?;
        root.atomic_write_bytes(&file_b, b"items-sync-data")?;
        let item_b = root.move_to_trash("nested/recover_items.txt", TrashReason::Deleted)?;
        let meta_b = root
            .internal_trash_dir()
            .join(TRASH_META_SUBDIR)
            .join(TrashDirectories::meta_file_name(&item_b.id));
        let id_b = item_b.id.as_str().to_owned();
        let restore_items_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
            if reported_path == id_b {
                Some(io::Error::other("simulated restore items dir sync failure"))
            } else {
                None
            }
        });
        assert!(matches!(
            root.restore_from_trash(&item_b.id, None),
            Err(ZeexError::Internal { .. })
        ));
        assert!(meta_b.is_file());
        assert_eq!(fs::read(file_b.resolved_path())?, b"items-sync-data");
        assert!(matches!(root.list_trash(), Err(ZeexError::Internal { .. })));
        assert!(meta_b.is_file());
        drop(restore_items_fault);

        assert_eq!(root.list_trash()?, Vec::new());
        assert!(!meta_b.exists());
        Ok(())
    }

    #[test]
    fn failed_items_dir_sync_during_permanent_delete_enforces_barrier_on_reconciliation()
    -> TestResult {
        use crate::fs::confined::ScopedDirSyncFaultGuard;

        let temp = TrashUnitTempDir::create("perm-delete-reconcile-barrier")?;
        let root = StorageRoot::new(temp.path())?;

        root.create_directory("sub")?;
        let target = root.resolve_non_root("sub/perm_barrier.txt")?;
        root.atomic_write_bytes(&target, b"perm-barrier-data")?;
        let item = root.move_to_trash("sub/perm_barrier.txt", TrashReason::Deleted)?;
        let meta_path = root
            .internal_trash_dir()
            .join(TRASH_META_SUBDIR)
            .join(TrashDirectories::meta_file_name(&item.id));
        let payload_path = root
            .internal_trash_dir()
            .join(TRASH_ITEMS_SUBDIR)
            .join(item.id.as_str());

        let expected_id = item.id.as_str().to_owned();
        let sync_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
            if reported_path == expected_id {
                Some(io::Error::other("simulated items dir sync failure"))
            } else {
                None
            }
        });
        assert!(matches!(
            root.delete_trash_item_permanently(&item.id),
            Err(ZeexError::Internal { .. })
        ));
        assert!(!payload_path.exists());
        assert!(meta_path.is_file());

        assert!(matches!(root.list_trash(), Err(ZeexError::Internal { .. })));
        assert!(meta_path.is_file());
        assert!(matches!(
            root.get_trash_item(&item.id),
            Err(ZeexError::Internal { .. })
        ));
        assert!(meta_path.is_file());
        assert!(matches!(
            root.delete_trash_item_permanently(&item.id),
            Err(ZeexError::Internal { .. })
        ));
        assert!(meta_path.is_file());
        drop(sync_fault);

        root.delete_trash_item_permanently(&item.id)?;
        assert!(!meta_path.exists());
        assert_eq!(root.list_trash()?, Vec::new());
        Ok(())
    }

    fn assert_service_dir_sync_retry_barrier(
        label: &str,
        fault_reported_path: &'static str,
        precreate_temp_dir: bool,
    ) -> TestResult {
        use crate::fs::confined::ScopedDirSyncFaultGuard;
        use std::sync::atomic::AtomicUsize;

        let temp = TrashUnitTempDir::create(label)?;
        let root = StorageRoot::new(temp.path())?;
        root.create_directory("docs")?;
        let precious = root.resolve_non_root("docs/precious.txt")?;
        if precreate_temp_dir {
            root.atomic_write_bytes(&precious, b"must-survive-retry")?;
            assert!(root.internal_temp_dir().is_dir());
        } else {
            fs::write(precious.resolved_path(), b"must-survive-retry")?;
            assert!(!root.internal_temp_dir().exists());
        }

        let attempts = Arc::new(AtomicUsize::new(0));
        let hook_attempts = Arc::clone(&attempts);
        let sync_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
            if reported_path == fault_reported_path {
                hook_attempts.fetch_add(1, Ordering::SeqCst);
                Some(io::Error::other(
                    "simulated service dir parent sync failure",
                ))
            } else {
                None
            }
        });

        assert!(matches!(
            root.move_to_trash("docs/precious.txt", TrashReason::Deleted),
            Err(ZeexError::Internal { .. })
        ));
        assert_eq!(fs::read(precious.resolved_path())?, b"must-survive-retry");
        assert!(temp.path().join(fault_reported_path).is_dir());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        assert!(matches!(
            root.move_to_trash("docs/precious.txt", TrashReason::Deleted),
            Err(ZeexError::Internal { .. })
        ));
        assert_eq!(fs::read(precious.resolved_path())?, b"must-survive-retry");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);

        let reopened_root = StorageRoot::new(temp.path())?;
        assert!(matches!(
            reopened_root.move_to_trash("docs/precious.txt", TrashReason::Deleted),
            Err(ZeexError::Internal { .. })
        ));
        assert_eq!(fs::read(precious.resolved_path())?, b"must-survive-retry");
        assert_eq!(attempts.load(Ordering::SeqCst), 3);

        drop(sync_fault);
        assert_eq!(reopened_root.list_trash()?, Vec::new());

        let trashed = reopened_root.move_to_trash("docs/precious.txt", TrashReason::Deleted)?;
        assert!(!precious.resolved_path().exists());
        assert_eq!(reopened_root.list_trash()?, vec![trashed.clone()]);
        let restored = reopened_root.restore_from_trash(&trashed.id, None)?;
        assert!(matches!(restored, RestoreOutcome::Restored { .. }));
        assert_eq!(fs::read(precious.resolved_path())?, b"must-survive-retry");
        assert_eq!(reopened_root.list_trash()?, Vec::new());
        Ok(())
    }

    #[test]
    fn trash_service_dir_sync_failures_block_retries_and_restarts_until_barrier_succeeds()
    -> TestResult {
        assert_service_dir_sync_retry_barrier("retry-trash-root", INTERNAL_TRASH_DIR_NAME, true)?;
        assert_service_dir_sync_retry_barrier("retry-trash-items", ".zeex-trash/items", true)?;
        assert_service_dir_sync_retry_barrier("retry-trash-meta", ".zeex-trash/meta", true)?;
        assert_service_dir_sync_retry_barrier("retry-temp-dir", INTERNAL_TEMP_DIR_NAME, false)?;
        Ok(())
    }

    #[test]
    fn restore_parent_dir_sync_failure_blocks_retries_and_restarts_until_barrier_succeeds()
    -> TestResult {
        use crate::fs::confined::ScopedDirSyncFaultGuard;
        use std::sync::atomic::AtomicUsize;

        let temp = TrashUnitTempDir::create("retry-restore-parent-sync")?;
        let root = StorageRoot::new(temp.path())?;

        root.create_directory("restored_parent")?;
        root.create_directory("restored_parent/nested")?;
        let doc = root.resolve_non_root("restored_parent/nested/doc.txt")?;
        root.atomic_write_bytes(&doc, b"restore-parent-barrier")?;
        let item = root.move_to_trash("restored_parent/nested/doc.txt", TrashReason::Deleted)?;

        fs::remove_dir_all(temp.path().join("restored_parent"))?;
        fs::create_dir(temp.path().join("restored_parent"))?;

        let partial_attempts = Arc::new(AtomicUsize::new(0));
        let hook_partial = Arc::clone(&partial_attempts);
        let partial_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
            if reported_path == "restored_parent" {
                hook_partial.fetch_add(1, Ordering::SeqCst);
                Some(io::Error::other("simulated restore parent sync failure"))
            } else {
                None
            }
        });

        assert!(matches!(
            root.restore_from_trash(&item.id, None),
            Err(ZeexError::Internal { .. })
        ));
        assert!(!temp.path().join("restored_parent/nested").exists());
        assert_eq!(partial_attempts.load(Ordering::SeqCst), 1);

        assert!(matches!(
            root.restore_from_trash(&item.id, None),
            Err(ZeexError::Internal { .. })
        ));
        assert_eq!(partial_attempts.load(Ordering::SeqCst), 2);

        let reopened_root = StorageRoot::new(temp.path())?;
        assert!(matches!(
            reopened_root.restore_from_trash(&item.id, None),
            Err(ZeexError::Internal { .. })
        ));
        assert_eq!(partial_attempts.load(Ordering::SeqCst), 3);
        drop(partial_fault);
        assert_eq!(reopened_root.list_trash()?, vec![item.clone()]);

        fs::create_dir(temp.path().join("restored_parent/nested"))?;
        let existing_attempts = Arc::new(AtomicUsize::new(0));
        let hook_existing = Arc::clone(&existing_attempts);
        let existing_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
            if reported_path == "restored_parent/nested" {
                hook_existing.fetch_add(1, Ordering::SeqCst);
                Some(io::Error::other("simulated existing ancestor sync failure"))
            } else {
                None
            }
        });

        assert!(matches!(
            reopened_root.restore_from_trash(&item.id, None),
            Err(ZeexError::Internal { .. })
        ));
        assert!(!doc.resolved_path().exists());
        assert_eq!(existing_attempts.load(Ordering::SeqCst), 1);

        let reopened_again = StorageRoot::new(temp.path())?;
        assert!(matches!(
            reopened_again.restore_from_trash(&item.id, None),
            Err(ZeexError::Internal { .. })
        ));
        assert!(!doc.resolved_path().exists());
        assert_eq!(existing_attempts.load(Ordering::SeqCst), 2);
        drop(existing_fault);

        assert!(matches!(
            reopened_again.restore_from_trash(&item.id, None)?,
            RestoreOutcome::Restored { .. }
        ));
        assert_eq!(fs::read(doc.resolved_path())?, b"restore-parent-barrier");
        assert_eq!(reopened_again.list_trash()?, Vec::new());
        Ok(())
    }
}
