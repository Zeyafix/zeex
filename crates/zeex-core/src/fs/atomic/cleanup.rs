use std::io;

use cap_std::fs::Dir;

use super::staging::{
    STAGING_DIR_PREFIX, STAGING_LOCK_SUFFIX, StagingCoordLock, acquire_staging_coord_lock,
    is_active_staging_dir, staging_coord_mutex_for_root, staging_lock_file_name,
};
use crate::contracts::ZeexError;
use crate::fs::confined::{
    inspect_regular_subdir, is_symlink_or_reparse_point, remove_regular_entry_in_dir,
    sync_dir_handle,
};
use crate::fs::error::map_io_error;
use crate::fs::lock::FileLock;
use crate::fs::path::StorageRoot;
use crate::fs::{INTERNAL_TEMP_DIR_NAME, STAGING_COORD_LOCK_FILE_NAME};

#[cfg(test)]
type OrphanLockHook = Box<dyn FnMut(&str)>;

#[cfg(test)]
thread_local! {
    static BEFORE_ORPHAN_LOCK_UNLINK_HOOK: std::cell::RefCell<Option<OrphanLockHook>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
#[derive(Debug)]
pub(super) struct ScopedBeforeOrphanLockUnlinkHookGuard;

#[cfg(test)]
impl ScopedBeforeOrphanLockUnlinkHookGuard {
    pub(super) fn install<F>(hook: F) -> Self
    where
        F: FnMut(&str) + 'static,
    {
        BEFORE_ORPHAN_LOCK_UNLINK_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(hook));
        });
        Self
    }
}

#[cfg(test)]
impl Drop for ScopedBeforeOrphanLockUnlinkHookGuard {
    fn drop(&mut self) {
        BEFORE_ORPHAN_LOCK_UNLINK_HOOK.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

#[cfg(test)]
fn notify_before_orphan_lock_unlink(lock_file_name: &str) {
    BEFORE_ORPHAN_LOCK_UNLINK_HOOK.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(hook) = guard.as_mut() {
            hook(lock_file_name);
        }
    });
}

fn collect_stale_staging_candidates(
    temp_dir: &Dir,
    _coord_lock: &StagingCoordLock<'_>,
) -> Result<(Vec<String>, Vec<String>), ZeexError> {
    let mut stale_dirs = Vec::new();
    let mut candidate_orphan_locks = Vec::new();
    let entries = temp_dir
        .entries()
        .map_err(|error| map_io_error(INTERNAL_TEMP_DIR_NAME, &error))?;
    for entry_result in entries {
        let entry = entry_result.map_err(|error| map_io_error(INTERNAL_TEMP_DIR_NAME, &error))?;
        let Ok(entry_name) = entry.file_name().into_string() else {
            continue;
        };
        if entry_name == STAGING_COORD_LOCK_FILE_NAME || !entry_name.starts_with(STAGING_DIR_PREFIX)
        {
            continue;
        }
        let reported_path = format!("{INTERNAL_TEMP_DIR_NAME}/{entry_name}");
        let meta = match temp_dir.symlink_metadata(&entry_name) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(map_io_error(&reported_path, &error)),
        };
        if is_symlink_or_reparse_point(&meta) {
            return Err(ZeexError::InvalidPath {
                path: reported_path,
                reason: String::from(
                    "internal temp staging path escapes storage root through symlink or mount",
                ),
            });
        }
        if entry_name.ends_with(STAGING_LOCK_SUFFIX) {
            if meta.is_file() {
                candidate_orphan_locks.push(entry_name);
            }
            continue;
        }
        if !is_active_staging_dir(&entry_name) && meta.is_dir() {
            stale_dirs.push(entry_name);
        }
    }
    Ok((stale_dirs, candidate_orphan_locks))
}

fn cleanup_stale_staging_dir(
    temp_dir: &Dir,
    dir_name: &str,
    _coord_lock: &StagingCoordLock<'_>,
) -> Result<(bool, bool), ZeexError> {
    if is_active_staging_dir(dir_name) {
        return Ok((false, false));
    }
    let reported_path = format!("{INTERNAL_TEMP_DIR_NAME}/{dir_name}");
    let lock_file_name = staging_lock_file_name(dir_name);
    let lock_reported_path = format!("{INTERNAL_TEMP_DIR_NAME}/{lock_file_name}");
    let Some(lock_file) =
        FileLock::try_acquire(temp_dir, &lock_file_name, &lock_reported_path, true)?
    else {
        return Ok((false, false));
    };
    if is_active_staging_dir(dir_name) {
        drop(lock_file);
        return Ok((false, false));
    }
    let mut removed_dir = false;
    match temp_dir.symlink_metadata(dir_name) {
        Ok(meta) => {
            if is_symlink_or_reparse_point(&meta) {
                drop(lock_file);
                return Err(ZeexError::InvalidPath {
                    path: reported_path,
                    reason: String::from(
                        "internal temp staging path escapes storage root through symlink or mount",
                    ),
                });
            }
            if meta.is_dir() {
                remove_regular_entry_in_dir(temp_dir, dir_name, &reported_path)?;
                sync_dir_handle(temp_dir, INTERNAL_TEMP_DIR_NAME)?;
                removed_dir = true;
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            drop(lock_file);
            return Err(map_io_error(&reported_path, &error));
        }
    }
    drop(lock_file);
    let removed_lock = match temp_dir.remove_file(&lock_file_name) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(map_io_error(&lock_reported_path, &error)),
    };
    Ok((removed_dir, removed_lock))
}

fn cleanup_orphan_staging_lock(
    temp_dir: &Dir,
    lock_file_name: &str,
    _coord_lock: &StagingCoordLock<'_>,
) -> Result<bool, ZeexError> {
    let Some(dir_name) = lock_file_name.strip_suffix(STAGING_LOCK_SUFFIX) else {
        return Ok(false);
    };
    if dir_name.is_empty() || is_active_staging_dir(dir_name) {
        return Ok(false);
    }
    let dir_reported_path = format!("{INTERNAL_TEMP_DIR_NAME}/{dir_name}");
    match temp_dir.symlink_metadata(dir_name) {
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(map_io_error(&dir_reported_path, &error)),
    }
    let lock_reported_path = format!("{INTERNAL_TEMP_DIR_NAME}/{lock_file_name}");
    let Some(lock_file) =
        FileLock::try_acquire(temp_dir, lock_file_name, &lock_reported_path, false)?
    else {
        return Ok(false);
    };
    let stage_absent = !is_active_staging_dir(dir_name)
        && matches!(
            temp_dir.symlink_metadata(dir_name),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        );
    drop(lock_file);
    if !stage_absent {
        return Ok(false);
    }
    #[cfg(test)]
    notify_before_orphan_lock_unlink(lock_file_name);
    match temp_dir.remove_file(lock_file_name) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(map_io_error(&lock_reported_path, &error)),
    }
}

impl StorageRoot {
    pub fn cleanup_stale_staging(&self) -> Result<u64, ZeexError> {
        let Some(temp_dir) = inspect_regular_subdir(
            self.root_dir(),
            INTERNAL_TEMP_DIR_NAME,
            INTERNAL_TEMP_DIR_NAME,
            "internal temp path is not a regular directory",
        )?
        else {
            return Ok(0);
        };

        let coord_mutex = staging_coord_mutex_for_root(self.root_path());
        let coord_lock = acquire_staging_coord_lock(&coord_mutex, &temp_dir)?;

        let (stale_dirs, candidate_orphan_locks) =
            collect_stale_staging_candidates(&temp_dir, &coord_lock)?;
        let mut removed_count: u64 = 0;
        let mut removed_any_lock = false;

        for dir_name in stale_dirs {
            let (removed_dir, removed_lock) =
                cleanup_stale_staging_dir(&temp_dir, &dir_name, &coord_lock)?;
            if removed_dir {
                removed_count = removed_count.saturating_add(1);
            }
            removed_any_lock |= removed_lock;
        }

        for lock_file_name in candidate_orphan_locks {
            removed_any_lock |=
                cleanup_orphan_staging_lock(&temp_dir, &lock_file_name, &coord_lock)?;
        }

        if removed_count > 0 || removed_any_lock {
            sync_dir_handle(&temp_dir, INTERNAL_TEMP_DIR_NAME)?;
        }

        drop(coord_lock);
        Ok(removed_count)
    }
}
