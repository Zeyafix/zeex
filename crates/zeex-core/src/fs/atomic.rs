use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::contracts::ZeexError;
use crate::fs::error::map_io_error;
use crate::fs::path::{StorageRoot, ValidatedPath};
use crate::fs::{INTERNAL_TEMP_DIR_NAME, STREAM_COPY_BUFFER_BYTES};

static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const MAX_TEMP_CREATE_ATTEMPTS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PublishMode {
    ReplaceExisting,
    CreateNewOnly,
}

#[derive(Debug)]
struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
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

pub(crate) fn ensure_parent_directory(target: &ValidatedPath) -> Result<&Path, ZeexError> {
    let parent = target
        .resolved_path()
        .parent()
        .ok_or_else(|| ZeexError::InvalidPath {
            path: target.relative_path().to_owned(),
            reason: String::from("target path has no parent directory"),
        })?;
    let parent_meta =
        fs::metadata(parent).map_err(|error| map_io_error(target.relative_path(), &error))?;
    if !parent_meta.is_dir() {
        return Err(ZeexError::InvalidPath {
            path: target.relative_path().to_owned(),
            reason: String::from("parent path is not a directory"),
        });
    }
    Ok(parent)
}

#[cfg(unix)]
fn sync_parent_directory(parent: &Path) {
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_directory(_parent: &Path) {}

fn create_unique_temp_file(temp_dir: &Path) -> Result<(TempFileGuard, File), ZeexError> {
    let pid = process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());

    for _ in 0..MAX_TEMP_CREATE_ATTEMPTS {
        let sequence = TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let candidate = temp_dir.join(format!("atomic-{pid}-{nanos}-{sequence}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((TempFileGuard::new(candidate), file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(map_io_error(INTERNAL_TEMP_DIR_NAME, &error)),
        }
    }

    Err(ZeexError::Internal {
        detail: String::from("exhausted attempts to create unique temporary file"),
    })
}

fn publish_temp_file(
    guard: &mut TempFileGuard,
    target_path: &Path,
    reported_path: &str,
    mode: PublishMode,
) -> Result<(), ZeexError> {
    match mode {
        PublishMode::ReplaceExisting => {
            fs::rename(guard.path(), target_path)
                .map_err(|error| map_io_error(reported_path, &error))?;
            guard.disarm();
            Ok(())
        }
        PublishMode::CreateNewOnly => match fs::hard_link(guard.path(), target_path) {
            Ok(()) => {
                let _ = fs::remove_file(guard.path());
                guard.disarm();
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                Err(ZeexError::AlreadyExists {
                    path: reported_path.to_owned(),
                })
            }
            Err(_) => {
                if fs::symlink_metadata(target_path).is_ok() {
                    return Err(ZeexError::AlreadyExists {
                        path: reported_path.to_owned(),
                    });
                }
                fs::rename(guard.path(), target_path)
                    .map_err(|rename_error| map_io_error(reported_path, &rename_error))?;
                guard.disarm();
                Ok(())
            }
        },
    }
}

impl StorageRoot {
    pub fn atomic_write_stream<R: Read>(
        &self,
        target: &ValidatedPath,
        reader: &mut R,
    ) -> Result<u64, ZeexError> {
        let fresh_target = self.ensure_owned_non_root(target)?;
        let _ = ensure_parent_directory(&fresh_target)?;

        match fs::symlink_metadata(fresh_target.resolved_path()) {
            Ok(meta) => {
                if meta.file_type().is_dir() {
                    return Err(ZeexError::InvalidPath {
                        path: fresh_target.relative_path().to_owned(),
                        reason: String::from("cannot atomically overwrite a directory"),
                    });
                }
                if meta.file_type().is_symlink() {
                    return Err(ZeexError::InvalidPath {
                        path: fresh_target.relative_path().to_owned(),
                        reason: String::from("cannot atomically overwrite a symlink"),
                    });
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(map_io_error(fresh_target.relative_path(), &error)),
        }

        let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];
        self.atomic_write_to_resolved_path(
            fresh_target.resolved_path(),
            fresh_target.relative_path(),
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

    pub(crate) fn atomic_write_to_resolved_path<R: Read>(
        &self,
        target_path: &Path,
        reported_path: &str,
        reader: &mut R,
        buffer: &mut [u8],
        mode: PublishMode,
    ) -> Result<u64, ZeexError> {
        let temp_dir = self.ensure_internal_temp_dir()?;
        let (mut guard, file) = create_unique_temp_file(&temp_dir)?;

        let bytes_written = {
            let mut temp_file = file;
            let written = stream_copy_with_buffer(reader, &mut temp_file, buffer)
                .map_err(|error| map_io_error(reported_path, &error))?;
            temp_file
                .sync_all()
                .map_err(|error| map_io_error(reported_path, &error))?;
            written
        };

        publish_temp_file(&mut guard, target_path, reported_path, mode)?;
        if let Some(parent) = target_path.parent() {
            sync_parent_directory(parent);
        }
        Ok(bytes_written)
    }

    pub(crate) fn ensure_internal_temp_dir(&self) -> Result<PathBuf, ZeexError> {
        let temp_dir = self.internal_temp_dir();
        match fs::symlink_metadata(&temp_dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(ZeexError::InvalidPath {
                        path: INTERNAL_TEMP_DIR_NAME.to_owned(),
                        reason: String::from("internal temp path is not a regular directory"),
                    });
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match fs::create_dir(&temp_dir) {
                    Ok(()) => {}
                    Err(create_error) if create_error.kind() == io::ErrorKind::AlreadyExists => {
                        let meta = fs::symlink_metadata(&temp_dir)
                            .map_err(|meta_err| map_io_error(INTERNAL_TEMP_DIR_NAME, &meta_err))?;
                        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                            return Err(ZeexError::InvalidPath {
                                path: INTERNAL_TEMP_DIR_NAME.to_owned(),
                                reason: String::from(
                                    "internal temp path is not a regular directory",
                                ),
                            });
                        }
                    }
                    Err(create_error) => {
                        return Err(map_io_error(INTERNAL_TEMP_DIR_NAME, &create_error));
                    }
                }
            }
            Err(error) => return Err(map_io_error(INTERNAL_TEMP_DIR_NAME, &error)),
        }

        self.canonicalize_within_root(&temp_dir, INTERNAL_TEMP_DIR_NAME)
    }
}
