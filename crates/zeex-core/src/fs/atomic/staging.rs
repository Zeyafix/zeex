use std::collections::{HashMap, HashSet};
use std::fs::File as StdFile;
use std::io;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use cap_std::fs::{Dir, OpenOptions as CapOpenOptions};

use super::MAX_TEMP_CREATE_ATTEMPTS;
use crate::contracts::ZeexError;
#[cfg(not(unix))]
use crate::fs::confined::is_symlink_or_reparse_point;
use crate::fs::confined::{
    clone_dir, ensure_regular_subdir, open_regular_subdir, remove_confined_dir_tree,
    sync_dir_handle,
};
use crate::fs::error::map_io_error;
use crate::fs::lock::FileLock;
use crate::fs::path::StorageRoot;
use crate::fs::{INTERNAL_TEMP_DIR_NAME, STAGING_COORD_LOCK_FILE_NAME};

static STAGE_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static ACTIVE_STAGING_DIRS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static STAGING_COORD_MUTEXES: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();

pub(super) const STAGING_DIR_PREFIX: &str = "stage-";
pub(super) const STAGING_LOCK_SUFFIX: &str = ".lock";
const STAGING_COORD_LOCK_REPORTED_PATH: &str = ".zeex-temp/staging-coord.lock";

#[cfg(test)]
type StagingCoordHook = Box<dyn FnMut()>;

#[cfg(test)]
type StagingNameHook = Box<dyn FnMut(&str)>;

#[cfg(test)]
thread_local! {
    static BEFORE_STAGING_COORD_LOCK_HOOK: std::cell::RefCell<Option<StagingCoordHook>> =
        std::cell::RefCell::new(None);
    static AFTER_STAGE_LOCK_CREATED_HOOK: std::cell::RefCell<Option<StagingNameHook>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
#[derive(Debug)]
pub(super) struct ScopedBeforeStagingCoordLockHookGuard;

#[cfg(test)]
impl ScopedBeforeStagingCoordLockHookGuard {
    pub(super) fn install<F>(hook: F) -> Self
    where
        F: FnMut() + 'static,
    {
        BEFORE_STAGING_COORD_LOCK_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(hook));
        });
        Self
    }
}

#[cfg(test)]
impl Drop for ScopedBeforeStagingCoordLockHookGuard {
    fn drop(&mut self) {
        BEFORE_STAGING_COORD_LOCK_HOOK.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

#[cfg(test)]
#[derive(Debug)]
pub(super) struct ScopedAfterStageLockCreatedHookGuard;

#[cfg(test)]
impl ScopedAfterStageLockCreatedHookGuard {
    pub(super) fn install<F>(hook: F) -> Self
    where
        F: FnMut(&str) + 'static,
    {
        AFTER_STAGE_LOCK_CREATED_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(hook));
        });
        Self
    }
}

#[cfg(test)]
impl Drop for ScopedAfterStageLockCreatedHookGuard {
    fn drop(&mut self) {
        AFTER_STAGE_LOCK_CREATED_HOOK.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

#[cfg(test)]
fn notify_before_staging_coord_lock() {
    BEFORE_STAGING_COORD_LOCK_HOOK.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(hook) = guard.as_mut() {
            hook();
        }
    });
}

#[cfg(test)]
fn notify_after_stage_lock_created(dir_name: &str) {
    AFTER_STAGE_LOCK_CREATED_HOOK.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(hook) = guard.as_mut() {
            hook(dir_name);
        }
    });
}

pub(super) fn staging_coord_mutex_for_root(root_path: &Path) -> Arc<Mutex<()>> {
    let table = STAGING_COORD_MUTEXES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = match table.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.retain(|_, weak| weak.strong_count() > 0);
    if let Some(existing) = guard.get(root_path).and_then(Weak::upgrade) {
        return existing;
    }
    let created = Arc::new(Mutex::new(()));
    guard.insert(root_path.to_path_buf(), Arc::downgrade(&created));
    created
}

#[derive(Debug)]
pub(super) struct StagingCoordLock<'a> {
    _lock: FileLock,
    _in_process_guard: MutexGuard<'a, ()>,
}

pub(super) fn acquire_staging_coord_lock<'a>(
    coord_mutex: &'a Mutex<()>,
    temp_dir: &Dir,
) -> Result<StagingCoordLock<'a>, ZeexError> {
    #[cfg(test)]
    notify_before_staging_coord_lock();

    let in_process_guard = match coord_mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };

    Ok(StagingCoordLock {
        _lock: FileLock::acquire(
            temp_dir,
            STAGING_COORD_LOCK_FILE_NAME,
            STAGING_COORD_LOCK_REPORTED_PATH,
        )?,
        _in_process_guard: in_process_guard,
    })
}

fn rollback_staging_dir_creation(
    temp_dir: &Dir,
    dir_name: Option<&str>,
    lock_file_name: &str,
    lock_file: Option<FileLock>,
) {
    if let Some(name) = dir_name {
        let _ = temp_dir.remove_dir(name);
    }
    drop(lock_file);
    let _ = temp_dir.remove_file(lock_file_name);
    let _ = sync_dir_handle(temp_dir, INTERNAL_TEMP_DIR_NAME);
}

pub(super) fn staging_lock_file_name(dir_name: &str) -> String {
    format!("{dir_name}{STAGING_LOCK_SUFFIX}")
}

#[cfg(unix)]
fn lock_file_matches_dir_entry(
    temp_dir: &Dir,
    lock_file_name: &str,
    locked_file: &StdFile,
) -> Result<bool, io::Error> {
    use std::os::unix::fs::MetadataExt;

    let locked_meta = locked_file.metadata()?;
    let reopened = match temp_dir.open(lock_file_name) {
        Ok(file) => file.into_std(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let entry_meta = reopened.metadata()?;
    Ok(locked_meta.dev() == entry_meta.dev() && locked_meta.ino() == entry_meta.ino())
}

#[cfg(not(unix))]
fn lock_file_matches_dir_entry(
    temp_dir: &Dir,
    lock_file_name: &str,
    _locked_file: &StdFile,
) -> Result<bool, io::Error> {
    match temp_dir.symlink_metadata(lock_file_name) {
        Ok(meta) => Ok(!is_symlink_or_reparse_point(&meta) && meta.is_file()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn active_staging_dirs() -> &'static Mutex<HashSet<String>> {
    ACTIVE_STAGING_DIRS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn register_active_staging_dir(dir_name: &str) {
    let mut guard = match active_staging_dirs().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.insert(dir_name.to_owned());
}

fn unregister_active_staging_dir(dir_name: &str) {
    let mut guard = match active_staging_dirs().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.remove(dir_name);
}

pub(super) fn is_active_staging_dir(dir_name: &str) -> bool {
    let guard = match active_staging_dirs().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.contains(dir_name)
}

#[derive(Debug)]
pub(crate) struct StageDirGuard {
    temp_dir: Dir,
    coord_mutex: Arc<Mutex<()>>,
    dir_name: String,
    lock_file_name: String,
    lock_file: Option<FileLock>,
    armed: bool,
    sync_on_drop: bool,
}

impl StageDirGuard {
    fn new(
        temp_dir: Dir,
        coord_mutex: Arc<Mutex<()>>,
        dir_name: String,
        lock_file_name: String,
        lock_file: FileLock,
    ) -> Self {
        Self {
            temp_dir,
            coord_mutex,
            dir_name,
            lock_file_name,
            lock_file: Some(lock_file),
            armed: true,
            sync_on_drop: true,
        }
    }

    pub(crate) fn temp_dir(&self) -> &Dir {
        &self.temp_dir
    }

    pub(crate) fn dir_name(&self) -> &str {
        &self.dir_name
    }

    pub(crate) fn lock_file_name(&self) -> &str {
        &self.lock_file_name
    }

    pub(crate) fn open_dir(&self) -> Result<Dir, ZeexError> {
        open_regular_subdir(
            &self.temp_dir,
            &self.dir_name,
            INTERNAL_TEMP_DIR_NAME,
            "internal temp staging path is not a regular directory",
        )
    }

    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }

    pub(crate) fn skip_sync_on_drop(&mut self) {
        self.sync_on_drop = false;
    }
}

impl Drop for StageDirGuard {
    fn drop(&mut self) {
        let coord_lock = acquire_staging_coord_lock(&self.coord_mutex, &self.temp_dir);
        if self.armed {
            let _ =
                remove_confined_dir_tree(&self.temp_dir, &self.dir_name, INTERNAL_TEMP_DIR_NAME);
        }
        unregister_active_staging_dir(&self.dir_name);
        drop(self.lock_file.take());
        if coord_lock.is_ok() {
            let _ = self.temp_dir.remove_file(&self.lock_file_name);
            if self.sync_on_drop {
                let _ = sync_dir_handle(&self.temp_dir, INTERNAL_TEMP_DIR_NAME);
            }
        } else if self.armed && self.sync_on_drop {
            let _ = sync_dir_handle(&self.temp_dir, INTERNAL_TEMP_DIR_NAME);
        }
        drop(coord_lock);
    }
}

fn try_create_staging_dir_attempt(
    temp_dir: &Dir,
    coord_mutex: &Arc<Mutex<()>>,
    dir_name: String,
    _coord_lock: &StagingCoordLock<'_>,
    sync_temp_dir: bool,
) -> Result<Option<StageDirGuard>, ZeexError> {
    let lock_file_name = staging_lock_file_name(&dir_name);
    let lock_reported_path = format!("{INTERNAL_TEMP_DIR_NAME}/{lock_file_name}");

    let mut lock_options = CapOpenOptions::new();
    lock_options.read(true).write(true).create_new(true);
    let cap_lock_file = match temp_dir.open_with(&lock_file_name, &lock_options) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(None),
        Err(error) => return Err(map_io_error(&lock_reported_path, &error)),
    };

    #[cfg(test)]
    notify_after_stage_lock_created(&dir_name);

    let stage_lock = match FileLock::lock(cap_lock_file.into_std()) {
        Ok(lock) => lock,
        Err(error) => {
            rollback_staging_dir_creation(temp_dir, None, &lock_file_name, None);
            return Err(map_io_error(&lock_reported_path, &error));
        }
    };

    let still_linked =
        match lock_file_matches_dir_entry(temp_dir, &lock_file_name, &stage_lock.file) {
            Ok(matches) => matches,
            Err(error) => {
                rollback_staging_dir_creation(temp_dir, None, &lock_file_name, Some(stage_lock));
                return Err(map_io_error(&lock_reported_path, &error));
            }
        };
    if !still_linked {
        drop(stage_lock);
        return Ok(None);
    }

    match temp_dir.create_dir(&dir_name) {
        Ok(()) => {
            let guard_dir = match clone_dir(temp_dir, INTERNAL_TEMP_DIR_NAME) {
                Ok(dir) => dir,
                Err(error) => {
                    rollback_staging_dir_creation(
                        temp_dir,
                        Some(&dir_name),
                        &lock_file_name,
                        Some(stage_lock),
                    );
                    return Err(error);
                }
            };
            if sync_temp_dir && let Err(error) = sync_dir_handle(temp_dir, INTERNAL_TEMP_DIR_NAME) {
                rollback_staging_dir_creation(
                    temp_dir,
                    Some(&dir_name),
                    &lock_file_name,
                    Some(stage_lock),
                );
                return Err(error);
            }
            register_active_staging_dir(&dir_name);
            let mut guard = StageDirGuard::new(
                guard_dir,
                Arc::clone(coord_mutex),
                dir_name,
                lock_file_name,
                stage_lock,
            );
            if !sync_temp_dir {
                guard.skip_sync_on_drop();
            }
            Ok(Some(guard))
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            rollback_staging_dir_creation(temp_dir, None, &lock_file_name, Some(stage_lock));
            Ok(None)
        }
        Err(error) => {
            rollback_staging_dir_creation(temp_dir, None, &lock_file_name, Some(stage_lock));
            Err(map_io_error(INTERNAL_TEMP_DIR_NAME, &error))
        }
    }
}

impl StorageRoot {
    pub(crate) fn create_unique_staging_dir(&self) -> Result<StageDirGuard, ZeexError> {
        self.create_unique_staging_dir_with_sync(true)
    }

    pub(crate) fn create_unique_staging_dir_with_sync(
        &self,
        sync_temp_dir: bool,
    ) -> Result<StageDirGuard, ZeexError> {
        let temp_dir = if sync_temp_dir {
            self.ensure_internal_temp_dir_handle()?
        } else {
            self.ensure_internal_temp_dir_handle_fast()?
        };
        let coord_mutex = staging_coord_mutex_for_root(self.root_path());
        let coord_lock = acquire_staging_coord_lock(&coord_mutex, &temp_dir)?;
        let pid = process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());

        for _ in 0..MAX_TEMP_CREATE_ATTEMPTS {
            let sequence = STAGE_DIR_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let dir_name = format!("{STAGING_DIR_PREFIX}{pid}-{nanos}-{sequence}");
            if let Some(guard) = try_create_staging_dir_attempt(
                &temp_dir,
                &coord_mutex,
                dir_name,
                &coord_lock,
                sync_temp_dir,
            )? {
                return Ok(guard);
            }
        }

        Err(ZeexError::Internal {
            detail: String::from("exhausted attempts to create unique temporary staging directory"),
        })
    }

    pub(crate) fn ensure_internal_temp_dir_handle(&self) -> Result<Dir, ZeexError> {
        let dir = ensure_regular_subdir(
            self.root_dir(),
            INTERNAL_TEMP_DIR_NAME,
            INTERNAL_TEMP_DIR_NAME,
            "internal temp path is not a regular directory",
        )?;
        self.caps().temp_dir_synced.store(true, Ordering::Relaxed);
        Ok(dir)
    }

    pub(crate) fn ensure_internal_temp_dir_handle_fast(&self) -> Result<Dir, ZeexError> {
        if self.caps().temp_dir_synced.load(Ordering::Relaxed)
            && let Ok(dir) = open_regular_subdir(
                self.root_dir(),
                INTERNAL_TEMP_DIR_NAME,
                INTERNAL_TEMP_DIR_NAME,
                "internal temp path is not a regular directory",
            )
        {
            return Ok(dir);
        }
        self.ensure_internal_temp_dir_handle()
    }
}
