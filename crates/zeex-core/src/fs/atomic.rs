use std::collections::{HashMap, HashSet};
use std::fs::{File as StdFile, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use cap_std::fs::{Dir, File as CapFile, Metadata as CapMetadata, OpenOptions as CapOpenOptions};

use crate::contracts::ZeexError;
use crate::fs::confined::{
    clone_dir, ensure_regular_subdir, inspect_regular_subdir, is_symlink_or_reparse_point,
    open_parent_for_segments, open_regular_subdir, remove_confined_dir_tree,
    remove_regular_entry_in_dir, sync_dir_handle,
};
use crate::fs::error::map_io_error;
use crate::fs::path::{StorageRoot, ValidatedPath, parse_non_root_segments};
use crate::fs::{
    INTERNAL_TEMP_DIR_NAME, STAGING_COORD_LOCK_FILE_NAME, STREAM_COPY_BUFFER_BYTES,
    TEXT_SAVE_LOCK_FILE_NAME,
};

static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static STAGE_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static ACTIVE_STAGING_DIRS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static STAGING_COORD_MUTEXES: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();
static TEXT_SAVE_MUTEXES: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();
const MAX_TEMP_CREATE_ATTEMPTS: usize = 64;
pub(crate) const STAGING_DIR_PREFIX: &str = "stage-";
const STAGING_LOCK_SUFFIX: &str = ".lock";
const STAGING_COORD_LOCK_REPORTED_PATH: &str = ".zeex-temp/staging-coord.lock";
const TEXT_SAVE_LOCK_REPORTED_PATH: &str = ".zeex-temp/text-save.lock";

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
    static BEFORE_ORPHAN_LOCK_UNLINK_HOOK: std::cell::RefCell<Option<StagingNameHook>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
#[derive(Debug)]
struct ScopedBeforeStagingCoordLockHookGuard;

#[cfg(test)]
impl ScopedBeforeStagingCoordLockHookGuard {
    fn install<F>(hook: F) -> Self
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
struct ScopedAfterStageLockCreatedHookGuard;

#[cfg(test)]
impl ScopedAfterStageLockCreatedHookGuard {
    fn install<F>(hook: F) -> Self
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
#[derive(Debug)]
struct ScopedBeforeOrphanLockUnlinkHookGuard;

#[cfg(test)]
impl ScopedBeforeOrphanLockUnlinkHookGuard {
    fn install<F>(hook: F) -> Self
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

#[cfg(test)]
fn notify_before_orphan_lock_unlink(lock_file_name: &str) {
    BEFORE_ORPHAN_LOCK_UNLINK_HOOK.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(hook) = guard.as_mut() {
            hook(lock_file_name);
        }
    });
}

fn staging_coord_mutex_for_root(root_path: &Path) -> Arc<Mutex<()>> {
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
struct StagingCoordLock<'a> {
    os_lock_file: StdFile,
    _in_process_guard: MutexGuard<'a, ()>,
}

impl Drop for StagingCoordLock<'_> {
    fn drop(&mut self) {
        let _ = self.os_lock_file.unlock();
    }
}

fn acquire_staging_coord_lock<'a>(
    coord_mutex: &'a Mutex<()>,
    temp_dir: &Dir,
) -> Result<StagingCoordLock<'a>, ZeexError> {
    #[cfg(test)]
    notify_before_staging_coord_lock();

    let in_process_guard = match coord_mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };

    match temp_dir.symlink_metadata(STAGING_COORD_LOCK_FILE_NAME) {
        Ok(meta) => {
            if is_symlink_or_reparse_point(&meta) {
                return Err(ZeexError::InvalidPath {
                    path: STAGING_COORD_LOCK_REPORTED_PATH.to_owned(),
                    reason: String::from(
                        "internal staging coordinator lock escapes storage root through symlink or mount",
                    ),
                });
            }
            if !meta.is_file() {
                return Err(ZeexError::InvalidPath {
                    path: STAGING_COORD_LOCK_REPORTED_PATH.to_owned(),
                    reason: String::from(
                        "internal staging coordinator lock path is not a regular file",
                    ),
                });
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(map_io_error(STAGING_COORD_LOCK_REPORTED_PATH, &error)),
    }

    let mut options = CapOpenOptions::new();
    options.read(true).write(true).create(true);
    let cap_file = temp_dir
        .open_with(STAGING_COORD_LOCK_FILE_NAME, &options)
        .map_err(|error| map_io_error(STAGING_COORD_LOCK_REPORTED_PATH, &error))?;
    let opened_meta = cap_file
        .metadata()
        .map_err(|error| map_io_error(STAGING_COORD_LOCK_REPORTED_PATH, &error))?;
    if is_symlink_or_reparse_point(&opened_meta) || !opened_meta.is_file() {
        return Err(ZeexError::InvalidPath {
            path: STAGING_COORD_LOCK_REPORTED_PATH.to_owned(),
            reason: String::from("internal staging coordinator lock path is not a regular file"),
        });
    }

    let os_lock_file = cap_file.into_std();
    os_lock_file
        .lock()
        .map_err(|error| map_io_error(STAGING_COORD_LOCK_REPORTED_PATH, &error))?;

    Ok(StagingCoordLock {
        os_lock_file,
        _in_process_guard: in_process_guard,
    })
}

fn rollback_staging_dir_creation(
    temp_dir: &Dir,
    dir_name: Option<&str>,
    lock_file_name: &str,
    lock_file: StdFile,
    unlock_first: bool,
) {
    if let Some(name) = dir_name {
        let _ = temp_dir.remove_dir(name);
    }
    if unlock_first {
        let _ = lock_file.unlock();
    }
    drop(lock_file);
    let _ = temp_dir.remove_file(lock_file_name);
    let _ = sync_dir_handle(temp_dir, INTERNAL_TEMP_DIR_NAME);
}

fn text_save_mutex_for_root(root_path: &Path) -> Arc<Mutex<()>> {
    let table = TEXT_SAVE_MUTEXES.get_or_init(|| Mutex::new(HashMap::new()));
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

fn staging_lock_file_name(dir_name: &str) -> String {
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

pub(crate) fn open_internal_lock_file(
    temp_dir: &Dir,
    lock_file_name: &str,
    reported_path: &str,
    create_if_missing: bool,
) -> Result<Option<StdFile>, ZeexError> {
    match temp_dir.symlink_metadata(lock_file_name) {
        Ok(meta) => {
            if is_symlink_or_reparse_point(&meta) {
                return Err(ZeexError::InvalidPath {
                    path: reported_path.to_owned(),
                    reason: String::from(
                        "internal lock escapes storage root through symlink or mount",
                    ),
                });
            }
            if !meta.is_file() {
                return Err(ZeexError::InvalidPath {
                    path: reported_path.to_owned(),
                    reason: String::from("internal lock path is not a regular file"),
                });
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if !create_if_missing {
                return Ok(None);
            }
        }
        Err(error) => return Err(map_io_error(reported_path, &error)),
    }

    let mut options = CapOpenOptions::new();
    options.read(true).write(true).create(create_if_missing);
    let cap_file = match temp_dir.open_with(lock_file_name, &options) {
        Ok(file) => file,
        Err(error) if !create_if_missing && error.kind() == io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(map_io_error(reported_path, &error)),
    };
    let meta = cap_file
        .metadata()
        .map_err(|error| map_io_error(reported_path, &error))?;
    if is_symlink_or_reparse_point(&meta) || !meta.is_file() {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("internal lock path is not a regular file"),
        });
    }
    Ok(Some(cap_file.into_std()))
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

fn is_active_staging_dir(dir_name: &str) -> bool {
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
    lock_file: Option<StdFile>,
    armed: bool,
}

impl StageDirGuard {
    fn new(
        temp_dir: Dir,
        coord_mutex: Arc<Mutex<()>>,
        dir_name: String,
        lock_file_name: String,
        lock_file: StdFile,
    ) -> Self {
        Self {
            temp_dir,
            coord_mutex,
            dir_name,
            lock_file_name,
            lock_file: Some(lock_file),
            armed: true,
        }
    }

    pub(crate) fn temp_dir(&self) -> &Dir {
        &self.temp_dir
    }

    pub(crate) fn dir_name(&self) -> &str {
        &self.dir_name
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
}

impl Drop for StageDirGuard {
    fn drop(&mut self) {
        let coord_lock = acquire_staging_coord_lock(&self.coord_mutex, &self.temp_dir);
        if self.armed {
            let _ =
                remove_confined_dir_tree(&self.temp_dir, &self.dir_name, INTERNAL_TEMP_DIR_NAME);
        }
        unregister_active_staging_dir(&self.dir_name);
        if let Some(lock_file) = self.lock_file.take() {
            let _ = lock_file.unlock();
            drop(lock_file);
        }
        if coord_lock.is_ok() {
            let _ = self.temp_dir.remove_file(&self.lock_file_name);
            let _ = sync_dir_handle(&self.temp_dir, INTERNAL_TEMP_DIR_NAME);
        } else if self.armed {
            let _ = sync_dir_handle(&self.temp_dir, INTERNAL_TEMP_DIR_NAME);
        }
        drop(coord_lock);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PublishMode {
    ReplaceExisting,
    CreateNewOnly,
    RequireAtomicCreate,
}

#[derive(Debug)]
pub(crate) struct TempFileGuard {
    temp_dir: Dir,
    file_name: String,
    armed: bool,
}

impl TempFileGuard {
    fn new(temp_dir: Dir, file_name: String) -> Self {
        Self {
            temp_dir,
            file_name,
            armed: true,
        }
    }

    fn temp_dir(&self) -> &Dir {
        &self.temp_dir
    }

    fn file_name(&self) -> &str {
        &self.file_name
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.temp_dir.remove_file(&self.file_name);
        }
    }
}

pub(crate) fn stream_copy_with_buffer<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    buffer: &mut [u8],
) -> io::Result<u64> {
    let mut total_bytes: u64 = 0;
    loop {
        match reader.read(buffer) {
            Ok(0) => return Ok(total_bytes),
            Ok(bytes_read) => {
                let chunk = buffer.get(..bytes_read).ok_or_else(|| {
                    io::Error::other("read returned byte count exceeding buffer length")
                })?;
                writer.write_all(chunk)?;
                let chunk_len = u64::try_from(bytes_read)
                    .map_err(|_| io::Error::other("chunk byte count exceeds u64 range"))?;
                total_bytes = total_bytes
                    .checked_add(chunk_len)
                    .ok_or_else(|| io::Error::other("stream byte count overflow"))?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

pub(crate) fn create_unique_temp_file(
    temp_dir: &Dir,
) -> Result<(TempFileGuard, CapFile), ZeexError> {
    let pid = process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());

    for _ in 0..MAX_TEMP_CREATE_ATTEMPTS {
        let sequence = TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let file_name = format!("atomic-{pid}-{nanos}-{sequence}.tmp");
        let mut options = CapOpenOptions::new();
        options.write(true).create_new(true);
        match temp_dir.open_with(&file_name, &options) {
            Ok(file) => {
                let guard_dir = clone_dir(temp_dir, INTERNAL_TEMP_DIR_NAME)?;
                return Ok((TempFileGuard::new(guard_dir, file_name), file));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(map_io_error(INTERNAL_TEMP_DIR_NAME, &error)),
        }
    }

    Err(ZeexError::Internal {
        detail: String::from("exhausted attempts to create unique temporary file"),
    })
}

fn validate_publish_target_entry(
    target_parent: &Dir,
    target_leaf: &str,
    reported_path: &str,
    mode: PublishMode,
) -> Result<(), ZeexError> {
    match target_parent.symlink_metadata(target_leaf) {
        Ok(meta) => match mode {
            PublishMode::ReplaceExisting => {
                if is_symlink_or_reparse_point(&meta) {
                    return Err(ZeexError::InvalidPath {
                        path: reported_path.to_owned(),
                        reason: String::from("cannot atomically overwrite a symlink"),
                    });
                }
                if meta.is_dir() {
                    return Err(ZeexError::InvalidPath {
                        path: reported_path.to_owned(),
                        reason: String::from("cannot atomically overwrite a directory"),
                    });
                }
                Ok(())
            }
            PublishMode::CreateNewOnly | PublishMode::RequireAtomicCreate => {
                if is_symlink_or_reparse_point(&meta) {
                    return Err(ZeexError::InvalidPath {
                        path: reported_path.to_owned(),
                        reason: String::from("path escapes storage root through symlink or mount"),
                    });
                }
                Err(ZeexError::AlreadyExists {
                    path: reported_path.to_owned(),
                })
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(map_io_error(reported_path, &error)),
    }
}

pub(crate) fn publish_temp_file_into_dir(
    guard: &mut TempFileGuard,
    target_parent: &Dir,
    target_leaf: &str,
    reported_path: &str,
    mode: PublishMode,
) -> Result<(), ZeexError> {
    validate_publish_target_entry(target_parent, target_leaf, reported_path, mode)?;

    match mode {
        PublishMode::ReplaceExisting => {
            guard
                .temp_dir()
                .rename(guard.file_name(), target_parent, target_leaf)
                .map_err(|error| map_io_error(reported_path, &error))?;
            guard.disarm();
        }
        #[cfg(target_os = "android")]
        PublishMode::RequireAtomicCreate => {
            rustix::fs::renameat_with(
                guard.temp_dir(),
                guard.file_name(),
                target_parent,
                target_leaf,
                rustix::fs::RenameFlags::NOREPLACE,
            )
            .map_err(|error| map_io_error(reported_path, &error.into()))?;
            guard.disarm();
        }
        mode => {
            match guard
                .temp_dir()
                .hard_link(guard.file_name(), target_parent, target_leaf)
            {
                Ok(()) => {
                    let _ = guard.temp_dir().remove_file(guard.file_name());
                    guard.disarm();
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(ZeexError::AlreadyExists {
                        path: reported_path.to_owned(),
                    });
                }
                Err(error) if mode == PublishMode::RequireAtomicCreate => {
                    return Err(map_io_error(reported_path, &error));
                }
                Err(_) => {
                    if target_parent.symlink_metadata(target_leaf).is_ok() {
                        return Err(ZeexError::AlreadyExists {
                            path: reported_path.to_owned(),
                        });
                    }
                    guard
                        .temp_dir()
                        .rename(guard.file_name(), target_parent, target_leaf)
                        .map_err(|rename_error| map_io_error(reported_path, &rename_error))?;
                    guard.disarm();
                }
            }
        }
    }

    sync_dir_handle(target_parent, reported_path)?;
    sync_dir_handle(guard.temp_dir(), INTERNAL_TEMP_DIR_NAME)?;
    Ok(())
}

fn try_create_staging_dir_attempt(
    temp_dir: &Dir,
    coord_mutex: &Arc<Mutex<()>>,
    dir_name: String,
    _coord_lock: &StagingCoordLock<'_>,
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

    let std_lock_file = cap_lock_file.into_std();
    if let Err(error) = std_lock_file.lock() {
        rollback_staging_dir_creation(temp_dir, None, &lock_file_name, std_lock_file, false);
        return Err(map_io_error(&lock_reported_path, &error));
    }

    let still_linked = match lock_file_matches_dir_entry(temp_dir, &lock_file_name, &std_lock_file)
    {
        Ok(matches) => matches,
        Err(error) => {
            rollback_staging_dir_creation(temp_dir, None, &lock_file_name, std_lock_file, true);
            return Err(map_io_error(&lock_reported_path, &error));
        }
    };
    if !still_linked {
        let _ = std_lock_file.unlock();
        drop(std_lock_file);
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
                        std_lock_file,
                        true,
                    );
                    return Err(error);
                }
            };
            if let Err(error) = sync_dir_handle(temp_dir, INTERNAL_TEMP_DIR_NAME) {
                rollback_staging_dir_creation(
                    temp_dir,
                    Some(&dir_name),
                    &lock_file_name,
                    std_lock_file,
                    true,
                );
                return Err(error);
            }
            register_active_staging_dir(&dir_name);
            Ok(Some(StageDirGuard::new(
                guard_dir,
                Arc::clone(coord_mutex),
                dir_name,
                lock_file_name,
                std_lock_file,
            )))
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            rollback_staging_dir_creation(temp_dir, None, &lock_file_name, std_lock_file, true);
            Ok(None)
        }
        Err(error) => {
            rollback_staging_dir_creation(temp_dir, None, &lock_file_name, std_lock_file, true);
            Err(map_io_error(INTERNAL_TEMP_DIR_NAME, &error))
        }
    }
}

#[derive(Debug)]
pub struct StagedFile {
    file: CapFile,
    target: PreparedEntry,
}

#[derive(Debug)]
pub struct PreparedEntry {
    guard: EntryGuard,
    pub(crate) root: StorageRoot,
    pub(crate) path: String,
}

#[derive(Debug)]
enum EntryGuard {
    File {
        file: TempFileGuard,
        _stage: StageDirGuard,
    },
    Folder(StageDirGuard),
}

impl StagedFile {
    pub fn append(&mut self, data: &[u8]) -> Result<(), ZeexError> {
        self.file
            .write_all(data)
            .map_err(|e| map_io_error(&self.target.path, &e))
    }

    pub fn prepare(self) -> Result<PreparedEntry, ZeexError> {
        self.file
            .sync_all()
            .map_err(|e| map_io_error(&self.target.path, &e))?;
        Ok(self.target)
    }
}

impl PreparedEntry {
    pub(super) fn folder(root: StorageRoot, path: String, guard: StageDirGuard) -> Self {
        Self {
            root,
            path,
            guard: EntryGuard::Folder(guard),
        }
    }

    pub(crate) fn kind(&self) -> crate::StorageEntryKind {
        match self.guard {
            EntryGuard::File { .. } => crate::StorageEntryKind::File,
            EntryGuard::Folder(_) => crate::StorageEntryKind::Directory,
        }
    }

    pub fn publish_new(mut self) -> Result<(), ZeexError> {
        let segments = parse_non_root_segments(&self.path)?;
        let (parent, leaf) = open_parent_for_segments(self.root.root_dir(), &segments, &self.path)?;
        match &mut self.guard {
            EntryGuard::File { file, .. } => publish_temp_file_into_dir(
                file,
                &parent,
                &leaf,
                &self.path,
                PublishMode::RequireAtomicCreate,
            ),
            EntryGuard::Folder(guard) => guard.publish_new(&parent, &leaf, &self.path),
        }
    }
}

impl StageDirGuard {
    pub(crate) fn publish_new(
        &mut self,
        parent: &Dir,
        leaf: &str,
        path: &str,
    ) -> Result<(), ZeexError> {
        super::operations::ensure_target_slot_available(parent, leaf, path, false)?;
        #[cfg(any(target_os = "android", target_os = "linux"))]
        rustix::fs::renameat_with(
            self.temp_dir(),
            self.dir_name(),
            parent,
            leaf,
            rustix::fs::RenameFlags::NOREPLACE,
        )
        .map_err(|error| map_io_error(path, &error.into()))?;
        #[cfg(not(any(target_os = "android", target_os = "linux")))]
        self.temp_dir()
            .rename(self.dir_name(), parent, leaf)
            .map_err(|error| map_io_error(path, &error))?;
        self.disarm();
        sync_dir_handle(parent, path)?;
        sync_dir_handle(self.temp_dir(), INTERNAL_TEMP_DIR_NAME)
    }
}

impl StorageRoot {
    pub fn stage_new_file(&self, path: &str) -> Result<StagedFile, ZeexError> {
        let segments = parse_non_root_segments(path)?;
        let (parent, leaf) = open_parent_for_segments(self.root_dir(), &segments, path)?;
        validate_publish_target_entry(&parent, &leaf, path, PublishMode::RequireAtomicCreate)?;
        self.stage_file(path)
    }

    pub fn stage_upload(&self, path: &str) -> Result<StagedFile, ZeexError> {
        self.resolve_non_root(path)?;
        let segments = parse_non_root_segments(path)?;
        open_parent_for_segments(self.root_dir(), &segments, path)?;
        self.stage_file(path)
    }

    fn stage_file(&self, path: &str) -> Result<StagedFile, ZeexError> {
        let stage = self.create_unique_staging_dir()?;
        let (guard, file) = create_unique_temp_file(&stage.open_dir()?)?;
        Ok(StagedFile {
            file,
            target: PreparedEntry {
                guard: EntryGuard::File {
                    file: guard,
                    _stage: stage,
                },
                root: self.clone(),
                path: path.to_owned(),
            },
        })
    }

    pub fn atomic_write_stream<R: Read>(
        &self,
        target: &ValidatedPath,
        reader: &mut R,
    ) -> Result<u64, ZeexError> {
        let fresh_target = self.ensure_owned_non_root(target)?;
        let relative = fresh_target.relative_path();
        let segments = parse_non_root_segments(relative)?;

        {
            let (precheck_parent, leaf) =
                open_parent_for_segments(self.root_dir(), &segments, relative)?;
            validate_publish_target_entry(
                &precheck_parent,
                &leaf,
                relative,
                PublishMode::ReplaceExisting,
            )?;
        }

        let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];
        self.atomic_write_to_segments_reopening(
            &segments,
            relative,
            reader,
            &mut buffer,
            PublishMode::ReplaceExisting,
        )
    }

    pub fn atomic_write_bytes(
        &self,
        target: &ValidatedPath,
        bytes: &[u8],
    ) -> Result<(), ZeexError> {
        let mut cursor = bytes;
        let _ = self.atomic_write_stream(target, &mut cursor)?;
        Ok(())
    }

    pub(crate) fn atomic_write_bytes_and_metadata(
        &self,
        target: &ValidatedPath,
        bytes: &[u8],
    ) -> Result<CapMetadata, ZeexError> {
        let fresh_target = self.ensure_owned_non_root(target)?;
        let relative = fresh_target.relative_path();
        let segments = parse_non_root_segments(relative)?;

        {
            let (precheck_parent, leaf) =
                open_parent_for_segments(self.root_dir(), &segments, relative)?;
            validate_publish_target_entry(
                &precheck_parent,
                &leaf,
                relative,
                PublishMode::ReplaceExisting,
            )?;
        }

        let mut cursor = bytes;
        let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];
        let (_, target_parent, target_leaf) = self.atomic_write_to_segments_returning_parent(
            &segments,
            relative,
            &mut cursor,
            &mut buffer,
            PublishMode::ReplaceExisting,
        )?;
        let meta = target_parent
            .symlink_metadata(&target_leaf)
            .map_err(|error| map_io_error(relative, &error))?;
        if is_symlink_or_reparse_point(&meta) || !meta.is_file() {
            return Err(ZeexError::InvalidPath {
                path: relative.to_owned(),
                reason: String::from("target path is not a regular file"),
            });
        }
        Ok(meta)
    }

    fn atomic_write_to_segments_returning_parent<R: Read>(
        &self,
        segments: &[&str],
        reported_path: &str,
        reader: &mut R,
        buffer: &mut [u8],
        mode: PublishMode,
    ) -> Result<(u64, Dir, String), ZeexError> {
        let temp_dir = self.ensure_internal_temp_dir_handle()?;
        let (mut guard, file) = create_unique_temp_file(&temp_dir)?;

        let bytes_written = {
            let mut temp_file = file;
            let written = stream_copy_with_buffer(reader, &mut temp_file, buffer)
                .map_err(|error| map_io_error(reported_path, &error))?;
            temp_file
                .flush()
                .map_err(|error| map_io_error(reported_path, &error))?;
            temp_file
                .sync_all()
                .map_err(|error| map_io_error(reported_path, &error))?;
            written
        };

        let (target_parent, target_leaf) =
            open_parent_for_segments(self.root_dir(), segments, reported_path)?;
        publish_temp_file_into_dir(
            &mut guard,
            &target_parent,
            &target_leaf,
            reported_path,
            mode,
        )?;
        Ok((bytes_written, target_parent, target_leaf))
    }

    pub(crate) fn atomic_write_to_segments_reopening<R: Read>(
        &self,
        segments: &[&str],
        reported_path: &str,
        reader: &mut R,
        buffer: &mut [u8],
        mode: PublishMode,
    ) -> Result<u64, ZeexError> {
        self.atomic_write_to_segments_returning_parent(
            segments,
            reported_path,
            reader,
            buffer,
            mode,
        )
        .map(|(written, _, _)| written)
    }

    pub(crate) fn atomic_write_into_dir<R: Read>(
        &self,
        target_parent: &Dir,
        target_leaf: &str,
        reported_path: &str,
        reader: &mut R,
        buffer: &mut [u8],
        mode: PublishMode,
    ) -> Result<u64, ZeexError> {
        let temp_dir = self.ensure_internal_temp_dir_handle()?;
        let (mut guard, file) = create_unique_temp_file(&temp_dir)?;

        let bytes_written = {
            let mut temp_file = file;
            let written = stream_copy_with_buffer(reader, &mut temp_file, buffer)
                .map_err(|error| map_io_error(reported_path, &error))?;
            temp_file
                .flush()
                .map_err(|error| map_io_error(reported_path, &error))?;
            temp_file
                .sync_all()
                .map_err(|error| map_io_error(reported_path, &error))?;
            written
        };

        publish_temp_file_into_dir(&mut guard, target_parent, target_leaf, reported_path, mode)?;
        Ok(bytes_written)
    }

    pub(crate) fn stage_file_in_temp<R: Read>(
        &self,
        reported_path: &str,
        reader: &mut R,
        buffer: &mut [u8],
    ) -> Result<(TempFileGuard, u64), ZeexError> {
        let temp_dir = self.ensure_internal_temp_dir_handle()?;
        let (guard, mut temp_file) = create_unique_temp_file(&temp_dir)?;
        let written = stream_copy_with_buffer(reader, &mut temp_file, buffer)
            .map_err(|error| map_io_error(reported_path, &error))?;
        temp_file
            .flush()
            .map_err(|error| map_io_error(reported_path, &error))?;
        temp_file
            .sync_all()
            .map_err(|error| map_io_error(reported_path, &error))?;
        drop(temp_file);
        Ok((guard, written))
    }

    pub(crate) fn create_unique_staging_dir(&self) -> Result<StageDirGuard, ZeexError> {
        let temp_dir = self.ensure_internal_temp_dir_handle()?;
        let coord_mutex = staging_coord_mutex_for_root(self.root_path());
        let coord_lock = acquire_staging_coord_lock(&coord_mutex, &temp_dir)?;
        let pid = process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());

        for _ in 0..MAX_TEMP_CREATE_ATTEMPTS {
            let sequence = STAGE_DIR_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let dir_name = format!("{STAGING_DIR_PREFIX}{pid}-{nanos}-{sequence}");
            if let Some(guard) =
                try_create_staging_dir_attempt(&temp_dir, &coord_mutex, dir_name, &coord_lock)?
            {
                return Ok(guard);
            }
        }

        Err(ZeexError::Internal {
            detail: String::from("exhausted attempts to create unique temporary staging directory"),
        })
    }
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
        open_internal_lock_file(temp_dir, &lock_file_name, &lock_reported_path, true)?
    else {
        return Ok((false, false));
    };
    match lock_file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            drop(lock_file);
            return Ok((false, false));
        }
        Err(TryLockError::Error(error)) => {
            drop(lock_file);
            return Err(map_io_error(&lock_reported_path, &error));
        }
    }
    if is_active_staging_dir(dir_name) {
        let _ = lock_file.unlock();
        drop(lock_file);
        return Ok((false, false));
    }
    let mut removed_dir = false;
    match temp_dir.symlink_metadata(dir_name) {
        Ok(meta) => {
            if is_symlink_or_reparse_point(&meta) {
                let _ = lock_file.unlock();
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
            let _ = lock_file.unlock();
            drop(lock_file);
            return Err(map_io_error(&reported_path, &error));
        }
    }
    let _ = lock_file.unlock();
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
        open_internal_lock_file(temp_dir, lock_file_name, &lock_reported_path, false)?
    else {
        return Ok(false);
    };
    match lock_file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            drop(lock_file);
            return Ok(false);
        }
        Err(TryLockError::Error(error)) => {
            drop(lock_file);
            return Err(map_io_error(&lock_reported_path, &error));
        }
    }
    let stage_absent = !is_active_staging_dir(dir_name)
        && matches!(
            temp_dir.symlink_metadata(dir_name),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        );
    let _ = lock_file.unlock();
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

    pub(crate) fn ensure_internal_temp_dir_handle(&self) -> Result<Dir, ZeexError> {
        ensure_regular_subdir(
            self.root_dir(),
            INTERNAL_TEMP_DIR_NAME,
            INTERNAL_TEMP_DIR_NAME,
            "internal temp path is not a regular directory",
        )
    }

    fn open_and_lock_text_save_file(&self) -> Result<StdFile, ZeexError> {
        let temp_dir = self.ensure_internal_temp_dir_handle()?;
        match temp_dir.symlink_metadata(TEXT_SAVE_LOCK_FILE_NAME) {
            Ok(meta) => {
                if is_symlink_or_reparse_point(&meta) || !meta.is_file() {
                    return Err(ZeexError::InvalidPath {
                        path: TEXT_SAVE_LOCK_REPORTED_PATH.to_owned(),
                        reason: String::from("internal text save lock path is not a regular file"),
                    });
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(map_io_error(TEXT_SAVE_LOCK_REPORTED_PATH, &error)),
        }

        let mut options = CapOpenOptions::new();
        options.read(true).write(true).create(true);
        let cap_file = temp_dir
            .open_with(TEXT_SAVE_LOCK_FILE_NAME, &options)
            .map_err(|error| map_io_error(TEXT_SAVE_LOCK_REPORTED_PATH, &error))?;
        let opened_meta = cap_file
            .metadata()
            .map_err(|error| map_io_error(TEXT_SAVE_LOCK_REPORTED_PATH, &error))?;
        if is_symlink_or_reparse_point(&opened_meta) || !opened_meta.is_file() {
            return Err(ZeexError::InvalidPath {
                path: TEXT_SAVE_LOCK_REPORTED_PATH.to_owned(),
                reason: String::from("internal text save lock path is not a regular file"),
            });
        }

        let std_file = cap_file.into_std();
        std_file
            .lock()
            .map_err(|error| map_io_error(TEXT_SAVE_LOCK_REPORTED_PATH, &error))?;
        Ok(std_file)
    }

    pub(crate) fn with_text_save_lock<T, E>(
        &self,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<ZeexError>,
    {
        let root_mutex = text_save_mutex_for_root(self.root_path());
        let _in_process_guard = match root_mutex.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let lock_file = self.open_and_lock_text_save_file()?;
        let result = operation();
        let _ = lock_file.unlock();
        drop(lock_file);
        result
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::error::Error;
    use std::fs;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::{self, Child, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use super::*;

    type TestResult = Result<(), Box<dyn Error>>;
    static ATOMIC_UNIT_SEQ: AtomicU64 = AtomicU64::new(0);
    const ENV_STAGE_CHILD_ROOT: &str = "ZEEX_TEST_CROSS_PROC_STAGE_ROOT";
    const ENV_STAGE_CHILD_READY: &str = "ZEEX_TEST_CROSS_PROC_STAGE_READY";
    const ENV_STAGE_CHILD_RELEASE: &str = "ZEEX_TEST_CROSS_PROC_STAGE_RELEASE";
    const ENV_HANDOFF_ROOT: &str = "ZEEX_TEST_HANDOFF_ROOT";
    const ENV_HANDOFF_INIT: &str = "ZEEX_TEST_HANDOFF_INIT";
    const ENV_HANDOFF_GO: &str = "ZEEX_TEST_HANDOFF_GO";
    const ENV_HANDOFF_ENTERING: &str = "ZEEX_TEST_HANDOFF_ENTERING";
    const ENV_HANDOFF_PAUSED: &str = "ZEEX_TEST_HANDOFF_PAUSED";
    const ENV_HANDOFF_RESUME: &str = "ZEEX_TEST_HANDOFF_RESUME";
    const ENV_HANDOFF_DONE: &str = "ZEEX_TEST_HANDOFF_DONE";
    const ENV_HANDOFF_PUBLISH: &str = "ZEEX_TEST_HANDOFF_PUBLISH";

    struct AtomicUnitTempDir {
        path: PathBuf,
    }

    impl AtomicUnitTempDir {
        fn create(label: &str) -> Result<Self, Box<dyn Error>> {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let seq = ATOMIC_UNIT_SEQ.fetch_add(1, Ordering::Relaxed);
            let temp = if cfg!(target_os = "android") {
                PathBuf::from("temp")
            } else {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../temp")
            };
            let path = temp.join(format!(
                "zeex-atomic-unit-{label}-{}-{nanos}-{seq}",
                process::id()
            ));
            fs::create_dir_all(&path)?;
            Ok(Self { path })
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for AtomicUnitTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn count_non_coord_temp_entries(dir: &Path) -> Result<usize, Box<dyn Error>> {
        if !dir.exists() {
            return Ok(0);
        }
        let mut count = 0_usize;
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_name() == STAGING_COORD_LOCK_FILE_NAME {
                continue;
            }
            count = count.saturating_add(1);
        }
        Ok(count)
    }

    fn write_signal_file(path: &Path, content: &str) -> Result<(), Box<dyn Error>> {
        let tmp_path = path.with_extension(format!("tmp-{}", process::id()));
        fs::write(&tmp_path, content.as_bytes())?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    }

    fn wait_for_file(path: &Path, timeout: Duration) -> Result<(), Box<dyn Error>> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if path.is_file() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err(format!("timed out waiting for signal file {}", path.display()).into())
    }

    fn wait_for_signal_with_child(
        child: &mut Child,
        signal_path: &Path,
        label: &str,
        timeout: Duration,
    ) -> Result<(), Box<dyn Error>> {
        let deadline = Instant::now() + timeout;
        while !signal_path.is_file() {
            if let Some(status) = child.try_wait()? {
                return Err(format!("{label} exited early with {status}").into());
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("timed out waiting for {label} signal").into());
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    fn wait_child_success(child: Child, label: &str) -> Result<(), Box<dyn Error>> {
        let output = child.wait_with_output()?;
        if !output.status.success() {
            return Err(format!(
                "{label} failed with {}: stdout={}, stderr={}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        Ok(())
    }

    fn spawn_unit_helper(test_name: &str, envs: &[(&str, &Path)]) -> Result<Child, Box<dyn Error>> {
        let current_exe = env::current_exe()?;
        let mut command = Command::new(current_exe);
        command
            .arg("--exact")
            .arg(test_name)
            .arg("--nocapture")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in envs {
            command.env(key, value);
        }
        Ok(command.spawn()?)
    }

    #[test]
    fn cross_process_staging_lock_child_helper() -> TestResult {
        let Some(root_raw) = env::var_os(ENV_STAGE_CHILD_ROOT) else {
            return Ok(());
        };
        let ready_path = PathBuf::from(
            env::var_os(ENV_STAGE_CHILD_READY).ok_or("missing stage child ready file env")?,
        );
        let release_path = PathBuf::from(
            env::var_os(ENV_STAGE_CHILD_RELEASE).ok_or("missing stage child release file env")?,
        );

        let root = StorageRoot::new(PathBuf::from(root_raw))?;
        let mut transfer = root.stage_new_file("download.bin")?;
        transfer.append(b"partial download")?;
        let stage_guard = root.create_unique_staging_dir()?;
        let stage_dir = stage_guard.open_dir()?;
        stage_dir.create_dir("nested")?;
        let nested_dir = stage_dir.open_dir("nested")?;
        let mut payload = nested_dir.create("payload.bin")?;
        payload.write_all(b"cross-process-staged-bytes")?;
        payload.sync_all()?;
        drop(payload);
        drop(nested_dir);
        drop(stage_dir);

        write_signal_file(&ready_path, stage_guard.dir_name())?;

        wait_for_file(&release_path, Duration::from_secs(15))?;
        std::mem::forget(transfer);
        std::mem::forget(stage_guard);
        Ok(())
    }

    #[test]
    fn cross_process_staging_lock_protects_live_stage_and_cleans_after_owner_exits() -> TestResult {
        let temp = AtomicUnitTempDir::create("cross-proc-staging-lock")?;
        let storage_dir = temp.path().join("storage");
        fs::create_dir_all(&storage_dir)?;
        let ready_file = temp.path().join("stage-ready.txt");
        let release_file = temp.path().join("stage-release.txt");

        let mut child = spawn_unit_helper(
            "fs::atomic::tests::cross_process_staging_lock_child_helper",
            &[
                (ENV_STAGE_CHILD_ROOT, &storage_dir),
                (ENV_STAGE_CHILD_READY, &ready_file),
                (ENV_STAGE_CHILD_RELEASE, &release_file),
            ],
        )?;

        wait_for_signal_with_child(
            &mut child,
            &ready_file,
            "stage child",
            Duration::from_secs(15),
        )?;

        let stage_name = fs::read_to_string(&ready_file)?;
        let stage_abs = storage_dir.join(INTERNAL_TEMP_DIR_NAME).join(&stage_name);
        let stage_lock_abs = storage_dir
            .join(INTERNAL_TEMP_DIR_NAME)
            .join(staging_lock_file_name(&stage_name));
        assert!(stage_abs.join("nested").join("payload.bin").is_file());
        assert!(stage_lock_abs.is_file());

        let other_root = StorageRoot::new(&storage_dir)?;
        assert_eq!(other_root.cleanup_stale_staging()?, 0);
        assert_eq!(
            count_non_coord_temp_entries(&other_root.internal_temp_dir())?,
            4
        );
        assert_eq!(
            fs::read(stage_abs.join("nested").join("payload.bin"))?,
            b"cross-process-staged-bytes"
        );
        assert!(stage_lock_abs.is_file());

        write_signal_file(&release_file, "exit-without-publishing")?;
        wait_child_success(child, "stage child")?;

        assert!(stage_abs.is_dir());
        assert!(stage_lock_abs.is_file());

        let reopened = StorageRoot::new(&storage_dir)?;
        assert_eq!(reopened.cleanup_stale_staging()?, 0);
        assert!(!storage_dir.join("download.bin").exists());
        assert!(!stage_abs.exists());
        assert!(!stage_lock_abs.exists());
        assert!(
            other_root
                .internal_temp_dir()
                .join(STAGING_COORD_LOCK_FILE_NAME)
                .is_file()
        );
        assert_eq!(
            count_non_coord_temp_entries(&other_root.internal_temp_dir())?,
            0
        );
        Ok(())
    }

    #[test]
    fn cross_process_handoff_creator_helper() -> TestResult {
        let Some(root_raw) = env::var_os(ENV_HANDOFF_ROOT) else {
            return Ok(());
        };
        let init_path =
            PathBuf::from(env::var_os(ENV_HANDOFF_INIT).ok_or("missing creator init env")?);
        let go_path = PathBuf::from(env::var_os(ENV_HANDOFF_GO).ok_or("missing creator go env")?);
        let done_path =
            PathBuf::from(env::var_os(ENV_HANDOFF_DONE).ok_or("missing creator done env")?);
        let publish_path =
            PathBuf::from(env::var_os(ENV_HANDOFF_PUBLISH).ok_or("missing creator publish env")?);
        let entering_path = env::var_os(ENV_HANDOFF_ENTERING).map(PathBuf::from);
        let paused_path = env::var_os(ENV_HANDOFF_PAUSED).map(PathBuf::from);
        let resume_path = env::var_os(ENV_HANDOFF_RESUME).map(PathBuf::from);

        let root = StorageRoot::new(PathBuf::from(root_raw))?;
        write_signal_file(&init_path, "ready")?;
        wait_for_file(&go_path, Duration::from_secs(15))?;

        let entering_guard = entering_path.map(|signal_path| {
            ScopedBeforeStagingCoordLockHookGuard::install(move || {
                let _ = write_signal_file(&signal_path, "entering");
            })
        });
        let pause_guard = match (paused_path, resume_path) {
            (Some(pause_signal), Some(resume_signal)) => Some(
                ScopedAfterStageLockCreatedHookGuard::install(move |dir_name| {
                    let _ = write_signal_file(&pause_signal, dir_name);
                    let _ = wait_for_file(&resume_signal, Duration::from_secs(15));
                }),
            ),
            _ => None,
        };

        let mut stage_guard = root.create_unique_staging_dir()?;
        drop(pause_guard);
        drop(entering_guard);

        let stage_dir = stage_guard.open_dir()?;
        stage_dir.create_dir("nested")?;
        let nested_dir = stage_dir.open_dir("nested")?;
        let mut payload = nested_dir.create("payload.bin")?;
        payload.write_all(b"handoff-protected-payload")?;
        payload.flush()?;
        payload.sync_all()?;
        drop(payload);
        sync_dir_handle(&nested_dir, "published_dir/nested")?;
        drop(nested_dir);
        sync_dir_handle(&stage_dir, "published_dir")?;
        drop(stage_dir);

        write_signal_file(&done_path, stage_guard.dir_name())?;
        wait_for_file(&publish_path, Duration::from_secs(15))?;

        let verify_dir = stage_guard.open_dir()?;
        let verify_nested = verify_dir.open_dir("nested")?;
        let mut verify_file = verify_nested.open("payload.bin")?;
        let mut verify_bytes = Vec::new();
        verify_file.read_to_end(&mut verify_bytes)?;
        assert_eq!(verify_bytes, b"handoff-protected-payload");
        drop(verify_file);
        drop(verify_nested);
        drop(verify_dir);

        stage_guard
            .temp_dir()
            .rename(stage_guard.dir_name(), root.root_dir(), "published_dir")?;
        stage_guard.disarm();
        sync_dir_handle(root.root_dir(), "published_dir")?;
        sync_dir_handle(stage_guard.temp_dir(), INTERNAL_TEMP_DIR_NAME)?;
        drop(stage_guard);
        Ok(())
    }

    #[test]
    fn cross_process_handoff_cleaner_helper() -> TestResult {
        let Some(root_raw) = env::var_os(ENV_HANDOFF_ROOT) else {
            return Ok(());
        };
        let init_path =
            PathBuf::from(env::var_os(ENV_HANDOFF_INIT).ok_or("missing cleaner init env")?);
        let go_path = PathBuf::from(env::var_os(ENV_HANDOFF_GO).ok_or("missing cleaner go env")?);
        let done_path =
            PathBuf::from(env::var_os(ENV_HANDOFF_DONE).ok_or("missing cleaner done env")?);
        let entering_path = env::var_os(ENV_HANDOFF_ENTERING).map(PathBuf::from);
        let paused_path = env::var_os(ENV_HANDOFF_PAUSED).map(PathBuf::from);
        let resume_path = env::var_os(ENV_HANDOFF_RESUME).map(PathBuf::from);

        let root = StorageRoot::new(PathBuf::from(root_raw))?;
        write_signal_file(&init_path, "ready")?;
        wait_for_file(&go_path, Duration::from_secs(15))?;

        let entering_guard = entering_path.map(|signal_path| {
            ScopedBeforeStagingCoordLockHookGuard::install(move || {
                let _ = write_signal_file(&signal_path, "entering");
            })
        });
        let pause_guard = match (paused_path, resume_path) {
            (Some(pause_signal), Some(resume_signal)) => Some(
                ScopedBeforeOrphanLockUnlinkHookGuard::install(move |lock_name| {
                    let _ = write_signal_file(&pause_signal, lock_name);
                    let _ = wait_for_file(&resume_signal, Duration::from_secs(15));
                }),
            ),
            _ => None,
        };

        let removed = root.cleanup_stale_staging()?;
        drop(pause_guard);
        drop(entering_guard);
        write_signal_file(&done_path, &removed.to_string())?;
        Ok(())
    }

    #[test]
    fn cross_process_handoff_verify_cleaner_helper() -> TestResult {
        let Some(root_raw) = env::var_os(ENV_HANDOFF_ROOT) else {
            return Ok(());
        };
        let root = StorageRoot::new(PathBuf::from(root_raw))?;
        assert_eq!(root.cleanup_stale_staging()?, 0);
        Ok(())
    }

    fn verify_cleaner_c_and_finish_publish(
        storage_dir: &Path,
        stage_name: &str,
        publish_signal: &Path,
        creator_a: Child,
    ) -> TestResult {
        let internal_temp = storage_dir.join(INTERNAL_TEMP_DIR_NAME);
        let stage_abs = internal_temp.join(stage_name);
        let stage_lock_abs = internal_temp.join(staging_lock_file_name(stage_name));
        assert!(stage_lock_abs.is_file());
        assert_eq!(
            fs::read(stage_abs.join("nested").join("payload.bin"))?,
            b"handoff-protected-payload"
        );

        let cleaner_c = spawn_unit_helper(
            "fs::atomic::tests::cross_process_handoff_verify_cleaner_helper",
            &[(ENV_HANDOFF_ROOT, storage_dir)],
        )?;
        wait_child_success(cleaner_c, "cleaner C")?;

        assert!(stage_lock_abs.is_file());
        assert_eq!(
            fs::read(stage_abs.join("nested").join("payload.bin"))?,
            b"handoff-protected-payload"
        );

        write_signal_file(publish_signal, "publish")?;
        wait_child_success(creator_a, "creator A")?;

        assert_eq!(
            fs::read(
                storage_dir
                    .join("published_dir")
                    .join("nested")
                    .join("payload.bin")
            )?,
            b"handoff-protected-payload"
        );
        assert!(!stage_abs.exists());
        assert!(!stage_lock_abs.exists());
        assert!(internal_temp.join(STAGING_COORD_LOCK_FILE_NAME).is_file());
        assert_eq!(count_non_coord_temp_entries(&internal_temp)?, 0);
        Ok(())
    }

    #[test]
    fn cross_process_creator_lock_handoff_prevents_cleaner_unlink_and_preserves_live_publish()
    -> TestResult {
        let temp = AtomicUnitTempDir::create("cross-proc-creator-handoff")?;
        let storage_dir = temp.path().join("storage");
        fs::create_dir_all(&storage_dir)?;
        let timeout = Duration::from_secs(15);

        let a_init = temp.path().join("a-init.txt");
        let a_go = temp.path().join("a-go.txt");
        let a_paused = temp.path().join("a-lock-created.txt");
        let a_resume = temp.path().join("a-resume.txt");
        let a_staged = temp.path().join("a-staged.txt");
        let a_publish = temp.path().join("a-publish.txt");
        let b_init = temp.path().join("b-init.txt");
        let b_go = temp.path().join("b-go.txt");
        let b_entering = temp.path().join("b-entering.txt");
        let b_done = temp.path().join("b-done.txt");

        let mut creator_a = spawn_unit_helper(
            "fs::atomic::tests::cross_process_handoff_creator_helper",
            &[
                (ENV_HANDOFF_ROOT, &storage_dir),
                (ENV_HANDOFF_INIT, &a_init),
                (ENV_HANDOFF_GO, &a_go),
                (ENV_HANDOFF_PAUSED, &a_paused),
                (ENV_HANDOFF_RESUME, &a_resume),
                (ENV_HANDOFF_DONE, &a_staged),
                (ENV_HANDOFF_PUBLISH, &a_publish),
            ],
        )?;
        let mut cleaner_b = spawn_unit_helper(
            "fs::atomic::tests::cross_process_handoff_cleaner_helper",
            &[
                (ENV_HANDOFF_ROOT, &storage_dir),
                (ENV_HANDOFF_INIT, &b_init),
                (ENV_HANDOFF_GO, &b_go),
                (ENV_HANDOFF_ENTERING, &b_entering),
                (ENV_HANDOFF_DONE, &b_done),
            ],
        )?;

        wait_for_signal_with_child(&mut creator_a, &a_init, "creator A", timeout)?;
        wait_for_signal_with_child(&mut cleaner_b, &b_init, "cleaner B", timeout)?;

        let internal_temp = storage_dir.join(INTERNAL_TEMP_DIR_NAME);
        fs::create_dir_all(&internal_temp)?;
        let unrelated_orphan = internal_temp.join("stage-0-unrelated-orphan.lock");
        fs::write(&unrelated_orphan, b"")?;

        write_signal_file(&a_go, "create")?;
        wait_for_signal_with_child(&mut creator_a, &a_paused, "creator A lock", timeout)?;

        let stage_name = fs::read_to_string(&a_paused)?;
        let stage_abs = internal_temp.join(&stage_name);
        let stage_lock_abs = internal_temp.join(staging_lock_file_name(&stage_name));
        assert!(stage_lock_abs.is_file());
        assert!(!stage_abs.exists());

        write_signal_file(&b_go, "clean")?;
        wait_for_signal_with_child(&mut cleaner_b, &b_entering, "cleaner B entry", timeout)?;
        assert!(!b_done.exists());
        assert!(stage_lock_abs.is_file());

        write_signal_file(&a_resume, "resume")?;
        wait_for_signal_with_child(&mut creator_a, &a_staged, "creator A staged", timeout)?;
        wait_for_signal_with_child(&mut cleaner_b, &b_done, "cleaner B done", timeout)?;
        wait_child_success(cleaner_b, "cleaner B")?;

        assert_eq!(fs::read_to_string(&b_done)?, "0");
        assert!(!unrelated_orphan.exists());
        verify_cleaner_c_and_finish_publish(&storage_dir, &stage_name, &a_publish, creator_a)
    }

    #[test]
    fn cross_process_orphan_lock_unlink_blocks_concurrent_creator_until_retired() -> TestResult {
        let temp = AtomicUnitTempDir::create("cross-proc-orphan-unlink")?;
        let storage_dir = temp.path().join("storage");
        fs::create_dir_all(&storage_dir)?;
        let timeout = Duration::from_secs(15);

        let a_init = temp.path().join("a-init.txt");
        let a_go = temp.path().join("a-go.txt");
        let a_entering = temp.path().join("a-entering.txt");
        let a_staged = temp.path().join("a-staged.txt");
        let a_publish = temp.path().join("a-publish.txt");
        let b_init = temp.path().join("b-init.txt");
        let b_go = temp.path().join("b-go.txt");
        let b_before_unlink = temp.path().join("b-before-unlink.txt");
        let b_resume_unlink = temp.path().join("b-resume-unlink.txt");
        let b_done = temp.path().join("b-done.txt");

        let mut creator_a = spawn_unit_helper(
            "fs::atomic::tests::cross_process_handoff_creator_helper",
            &[
                (ENV_HANDOFF_ROOT, &storage_dir),
                (ENV_HANDOFF_INIT, &a_init),
                (ENV_HANDOFF_GO, &a_go),
                (ENV_HANDOFF_ENTERING, &a_entering),
                (ENV_HANDOFF_DONE, &a_staged),
                (ENV_HANDOFF_PUBLISH, &a_publish),
            ],
        )?;
        let mut cleaner_b = spawn_unit_helper(
            "fs::atomic::tests::cross_process_handoff_cleaner_helper",
            &[
                (ENV_HANDOFF_ROOT, &storage_dir),
                (ENV_HANDOFF_INIT, &b_init),
                (ENV_HANDOFF_GO, &b_go),
                (ENV_HANDOFF_PAUSED, &b_before_unlink),
                (ENV_HANDOFF_RESUME, &b_resume_unlink),
                (ENV_HANDOFF_DONE, &b_done),
            ],
        )?;

        wait_for_signal_with_child(&mut creator_a, &a_init, "creator A", timeout)?;
        wait_for_signal_with_child(&mut cleaner_b, &b_init, "cleaner B", timeout)?;

        let internal_temp = storage_dir.join(INTERNAL_TEMP_DIR_NAME);
        fs::create_dir_all(&internal_temp)?;
        let orphan_lock_name = "stage-0-orphan-window.lock";
        let orphan_lock_path = internal_temp.join(orphan_lock_name);
        fs::write(&orphan_lock_path, b"")?;

        write_signal_file(&b_go, "clean")?;
        wait_for_signal_with_child(&mut cleaner_b, &b_before_unlink, "cleaner B pause", timeout)?;
        assert_eq!(fs::read_to_string(&b_before_unlink)?, orphan_lock_name);
        assert!(orphan_lock_path.is_file());

        write_signal_file(&a_go, "create")?;
        wait_for_signal_with_child(&mut creator_a, &a_entering, "creator A entry", timeout)?;
        assert!(!a_staged.exists());
        assert!(orphan_lock_path.is_file());

        write_signal_file(&b_resume_unlink, "resume")?;
        wait_for_signal_with_child(&mut cleaner_b, &b_done, "cleaner B done", timeout)?;
        wait_child_success(cleaner_b, "cleaner B")?;
        wait_for_signal_with_child(&mut creator_a, &a_staged, "creator A staged", timeout)?;

        assert!(!orphan_lock_path.exists());
        let stage_name = fs::read_to_string(&a_staged)?;
        verify_cleaner_c_and_finish_publish(&storage_dir, &stage_name, &a_publish, creator_a)
    }

    #[test]
    fn staging_coord_lock_rejects_non_file_tampering() -> TestResult {
        let temp = AtomicUnitTempDir::create("staging-coord-tamper")?;
        let storage_dir = temp.path().join("storage");
        let coord_as_dir = storage_dir
            .join(INTERNAL_TEMP_DIR_NAME)
            .join(STAGING_COORD_LOCK_FILE_NAME);
        fs::create_dir_all(&coord_as_dir)?;

        let root = StorageRoot::new(&storage_dir)?;
        assert!(matches!(
            root.create_unique_staging_dir(),
            Err(ZeexError::InvalidPath { .. })
        ));
        assert!(matches!(
            root.cleanup_stale_staging(),
            Err(ZeexError::InvalidPath { .. })
        ));
        Ok(())
    }
}
