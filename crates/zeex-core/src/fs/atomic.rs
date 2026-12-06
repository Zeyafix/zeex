use std::collections::{HashMap, HashSet};
use std::fs::File as StdFile;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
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
use crate::fs::{INTERNAL_TEMP_DIR_NAME, STREAM_COPY_BUFFER_BYTES, TEXT_SAVE_LOCK_FILE_NAME};

static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static STAGE_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static ACTIVE_STAGING_DIRS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static TEXT_SAVE_MUTEXES: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();
const MAX_TEMP_CREATE_ATTEMPTS: usize = 64;
pub(crate) const STAGING_DIR_PREFIX: &str = "stage-";
const TEXT_SAVE_LOCK_REPORTED_PATH: &str = ".zeex-temp/text-save.lock";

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
    dir_name: String,
    armed: bool,
}

impl StageDirGuard {
    fn new(temp_dir: Dir, dir_name: String) -> Self {
        Self {
            temp_dir,
            dir_name,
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
        if self.armed {
            let _ =
                remove_confined_dir_tree(&self.temp_dir, &self.dir_name, INTERNAL_TEMP_DIR_NAME);
            sync_dir_handle(&self.temp_dir);
        }
        unregister_active_staging_dir(&self.dir_name);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PublishMode {
    ReplaceExisting,
    CreateNewOnly,
}

#[derive(Debug)]
struct TempFileGuard {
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

fn create_unique_temp_file(temp_dir: &Dir) -> Result<(TempFileGuard, CapFile), ZeexError> {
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
            PublishMode::CreateNewOnly => {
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

fn publish_temp_file_into_dir(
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
        PublishMode::CreateNewOnly => {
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

    sync_dir_handle(target_parent);
    sync_dir_handle(guard.temp_dir());
    Ok(())
}

impl StorageRoot {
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

    pub(crate) fn create_unique_staging_dir(&self) -> Result<StageDirGuard, ZeexError> {
        let temp_dir = self.ensure_internal_temp_dir_handle()?;
        let pid = process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());

        for _ in 0..MAX_TEMP_CREATE_ATTEMPTS {
            let sequence = STAGE_DIR_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let dir_name = format!("{STAGING_DIR_PREFIX}{pid}-{nanos}-{sequence}");
            register_active_staging_dir(&dir_name);
            match temp_dir.create_dir(&dir_name) {
                Ok(()) => match clone_dir(&temp_dir, INTERNAL_TEMP_DIR_NAME) {
                    Ok(guard_dir) => {
                        return Ok(StageDirGuard::new(guard_dir, dir_name));
                    }
                    Err(error) => {
                        let _ = temp_dir.remove_dir(&dir_name);
                        unregister_active_staging_dir(&dir_name);
                        return Err(error);
                    }
                },
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    unregister_active_staging_dir(&dir_name);
                }
                Err(error) => {
                    unregister_active_staging_dir(&dir_name);
                    return Err(map_io_error(INTERNAL_TEMP_DIR_NAME, &error));
                }
            }
        }

        Err(ZeexError::Internal {
            detail: String::from("exhausted attempts to create unique temporary staging directory"),
        })
    }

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

        let mut stale_dirs = Vec::new();
        {
            let entries = temp_dir
                .entries()
                .map_err(|error| map_io_error(INTERNAL_TEMP_DIR_NAME, &error))?;
            for entry_result in entries {
                let entry =
                    entry_result.map_err(|error| map_io_error(INTERNAL_TEMP_DIR_NAME, &error))?;
                let Ok(entry_name) = entry.file_name().into_string() else {
                    continue;
                };
                if !entry_name.starts_with(STAGING_DIR_PREFIX) || is_active_staging_dir(&entry_name)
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
                if meta.is_dir() {
                    stale_dirs.push(entry_name);
                }
            }
        }

        let mut removed_count: u64 = 0;
        for dir_name in stale_dirs {
            if is_active_staging_dir(&dir_name) {
                continue;
            }
            let reported_path = format!("{INTERNAL_TEMP_DIR_NAME}/{dir_name}");
            remove_regular_entry_in_dir(&temp_dir, &dir_name, &reported_path)?;
            removed_count = removed_count.saturating_add(1);
        }

        if removed_count > 0 {
            sync_dir_handle(&temp_dir);
        }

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
