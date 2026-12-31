use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use cap_std::fs::{Dir, File as CapFile, Metadata as CapMetadata, OpenOptions as CapOpenOptions};

use super::MAX_TEMP_CREATE_ATTEMPTS;
use super::staging::StageDirGuard;
use crate::contracts::ZeexError;
use crate::fs::confined::{
    clone_dir, create_new_regular_file_fast, is_symlink_or_reparse_point, open_parent_for_segments,
    sync_dir_handle,
};
use crate::fs::error::map_io_error;
use crate::fs::lock::FileLock;
use crate::fs::operations::ensure_target_slot_available;
use crate::fs::path::{StorageRoot, StorageRootCaps, ValidatedPath, parse_non_root_segments};
use crate::fs::{INTERNAL_TEMP_DIR_NAME, STREAM_COPY_BUFFER_BYTES, TEXT_SAVE_LOCK_FILE_NAME};
use crate::transfer::{ActiveTransferHandle, TransferStepError};

static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static TEXT_SAVE_MUTEXES: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();

pub(super) const TEXT_SAVE_LOCK_REPORTED_PATH: &str = ".zeex-temp/text-save.lock";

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PublishMode {
    ReplaceExisting,
    CreateNewOnly,
    RequireAtomicCreate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransferDurability {
    BestEffortCopy,
    DurableMove,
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

pub(crate) fn stream_copy_pipelined_cancellable<R: Read + Send, W: Write>(
    reader: &mut R,
    writer: &mut W,
    chunk_bytes: usize,
    reported_path: &str,
    progress: Option<&ActiveTransferHandle>,
) -> Result<u64, TransferStepError> {
    let (data_tx, data_rx) =
        std::sync::mpsc::sync_channel::<Result<(Vec<u8>, usize), io::Error>>(2);
    let (free_tx, free_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(3);
    for _ in 0..3 {
        let _ = free_tx.send(vec![0_u8; chunk_bytes]);
    }

    std::thread::scope(|scope| {
        let reader_handle = scope.spawn(move || {
            while let Ok(mut buf) = free_rx.recv() {
                if progress.is_some_and(ActiveTransferHandle::is_cancelled) {
                    return;
                }
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => {
                            let _ = data_tx.send(Ok((buf, 0)));
                            return;
                        }
                        Ok(n) => {
                            if data_tx.send(Ok((buf, n))).is_err() {
                                return;
                            }
                            break;
                        }
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        Err(error) => {
                            let _ = data_tx.send(Err(error));
                            return;
                        }
                    }
                }
            }
        });

        let mut total_bytes: u64 = 0;
        let write_result = loop {
            if progress.is_some_and(ActiveTransferHandle::is_cancelled) {
                break Err(TransferStepError::Cancelled);
            }
            match data_rx.recv() {
                Ok(Ok((_buf, 0))) => break Ok(total_bytes),
                Ok(Ok((buf, bytes_read))) => {
                    if progress.is_some_and(ActiveTransferHandle::is_cancelled) {
                        break Err(TransferStepError::Cancelled);
                    }
                    let Some(chunk) = buf.get(..bytes_read) else {
                        break Err(TransferStepError::Error(map_io_error(
                            reported_path,
                            &io::Error::other("read returned byte count exceeding buffer length"),
                        )));
                    };
                    if let Err(error) = writer.write_all(chunk) {
                        break Err(TransferStepError::Error(map_io_error(
                            reported_path,
                            &error,
                        )));
                    }
                    let Ok(chunk_len) = u64::try_from(bytes_read) else {
                        break Err(TransferStepError::Error(map_io_error(
                            reported_path,
                            &io::Error::other("chunk byte count exceeds u64 range"),
                        )));
                    };
                    let Some(next_total) = total_bytes.checked_add(chunk_len) else {
                        break Err(TransferStepError::Error(map_io_error(
                            reported_path,
                            &io::Error::other("stream byte count overflow"),
                        )));
                    };
                    total_bytes = next_total;
                    if let Some(handle) = progress {
                        handle.add_bytes_copied(chunk_len);
                    }
                    let _ = free_tx.send(buf);
                }
                Ok(Err(error)) => {
                    break Err(TransferStepError::Error(map_io_error(
                        reported_path,
                        &error,
                    )));
                }
                Err(_) => {
                    if progress.is_some_and(ActiveTransferHandle::is_cancelled) {
                        break Err(TransferStepError::Cancelled);
                    }
                    break Err(TransferStepError::Error(ZeexError::Internal {
                        detail: format!("reader pipeline stopped unexpectedly for {reported_path}"),
                    }));
                }
            }
        };

        drop(free_tx);
        drop(data_rx);
        let _ = reader_handle.join();
        write_result
    })
}

pub(crate) fn stream_copy_cancellable<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    buffer: &mut [u8],
    reported_path: &str,
    progress: Option<&ActiveTransferHandle>,
) -> Result<u64, TransferStepError> {
    let mut total_bytes: u64 = 0;
    loop {
        if progress.is_some_and(ActiveTransferHandle::is_cancelled) {
            return Err(TransferStepError::Cancelled);
        }
        match reader.read(buffer) {
            Ok(0) => return Ok(total_bytes),
            Ok(bytes_read) => {
                if progress.is_some_and(ActiveTransferHandle::is_cancelled) {
                    return Err(TransferStepError::Cancelled);
                }
                let chunk = buffer.get(..bytes_read).ok_or_else(|| {
                    TransferStepError::Error(map_io_error(
                        reported_path,
                        &io::Error::other("read returned byte count exceeding buffer length"),
                    ))
                })?;
                writer.write_all(chunk).map_err(|error| {
                    TransferStepError::Error(map_io_error(reported_path, &error))
                })?;
                let chunk_len = u64::try_from(bytes_read).map_err(|_| {
                    TransferStepError::Error(map_io_error(
                        reported_path,
                        &io::Error::other("chunk byte count exceeds u64 range"),
                    ))
                })?;
                total_bytes = total_bytes.checked_add(chunk_len).ok_or_else(|| {
                    TransferStepError::Error(map_io_error(
                        reported_path,
                        &io::Error::other("stream byte count overflow"),
                    ))
                })?;
                if let Some(handle) = progress {
                    handle.add_bytes_copied(chunk_len);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                return Err(TransferStepError::Error(map_io_error(
                    reported_path,
                    &error,
                )));
            }
        }
    }
}

fn create_unique_temp_std_file(
    temp_dir: &Dir,
) -> Result<(TempFileGuard, std::fs::File), ZeexError> {
    let pid = process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());

    for _ in 0..MAX_TEMP_CREATE_ATTEMPTS {
        let sequence = TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let file_name = format!("atomic-{pid}-{nanos}-{sequence}.tmp");
        match create_new_regular_file_fast(temp_dir, &file_name, INTERNAL_TEMP_DIR_NAME) {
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
    publish_temp_file_into_dir_with_options(
        guard,
        target_parent,
        target_leaf,
        reported_path,
        mode,
        None,
        true,
    )
}

fn publish_create_new_fallback(
    guard: &mut TempFileGuard,
    target_parent: &Dir,
    target_leaf: &str,
    reported_path: &str,
    mode: PublishMode,
    caps: Option<&StorageRootCaps>,
) -> Result<(), ZeexError> {
    let skip_hard_link = mode == PublishMode::CreateNewOnly
        && caps.is_some_and(|c| c.hard_link_unsupported.load(Ordering::Relaxed));
    if skip_hard_link {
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
        return Ok(());
    }
    match guard
        .temp_dir()
        .hard_link(guard.file_name(), target_parent, target_leaf)
    {
        Ok(()) => {
            let _ = guard.temp_dir().remove_file(guard.file_name());
            guard.disarm();
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            Err(ZeexError::AlreadyExists {
                path: reported_path.to_owned(),
            })
        }
        Err(error) if mode == PublishMode::RequireAtomicCreate => {
            Err(map_io_error(reported_path, &error))
        }
        Err(_) => {
            if let Some(c) = caps {
                c.hard_link_unsupported.store(true, Ordering::Relaxed);
            }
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
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn publish_temp_file_into_dir_with_options(
    guard: &mut TempFileGuard,
    target_parent: &Dir,
    target_leaf: &str,
    reported_path: &str,
    mode: PublishMode,
    caps: Option<&StorageRootCaps>,
    sync_dirs: bool,
) -> Result<(), ZeexError> {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    if mode == PublishMode::CreateNewOnly
        && !caps.is_some_and(|c| c.rename_noreplace_unsupported.load(Ordering::Relaxed))
    {
        match rustix::fs::renameat_with(
            guard.temp_dir(),
            guard.file_name(),
            target_parent,
            target_leaf,
            rustix::fs::RenameFlags::NOREPLACE,
        ) {
            Ok(()) => {
                guard.disarm();
                if sync_dirs {
                    sync_dir_handle(target_parent, reported_path)?;
                    sync_dir_handle(guard.temp_dir(), INTERNAL_TEMP_DIR_NAME)?;
                }
                return Ok(());
            }
            Err(error) if error == rustix::io::Errno::EXIST => {
                validate_publish_target_entry(target_parent, target_leaf, reported_path, mode)?;
                return Err(ZeexError::AlreadyExists {
                    path: reported_path.to_owned(),
                });
            }
            Err(_) => {
                if let Some(c) = caps {
                    c.rename_noreplace_unsupported
                        .store(true, Ordering::Relaxed);
                }
            }
        }
    }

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
            publish_create_new_fallback(
                guard,
                target_parent,
                target_leaf,
                reported_path,
                mode,
                caps,
            )?;
        }
    }

    if sync_dirs {
        sync_dir_handle(target_parent, reported_path)?;
        sync_dir_handle(guard.temp_dir(), INTERNAL_TEMP_DIR_NAME)?;
    }
    Ok(())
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
    pub(in crate::fs) fn folder(root: StorageRoot, path: String, guard: StageDirGuard) -> Self {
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
        self.publish_new_with_sync(parent, leaf, path, true)
    }

    pub(crate) fn publish_new_with_sync(
        &mut self,
        parent: &Dir,
        leaf: &str,
        path: &str,
        sync_dirs: bool,
    ) -> Result<(), ZeexError> {
        ensure_target_slot_available(parent, leaf, path, false)?;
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
        if sync_dirs {
            sync_dir_handle(parent, path)?;
            sync_dir_handle(self.temp_dir(), INTERNAL_TEMP_DIR_NAME)?;
        }
        Ok(())
    }
}

impl StorageRoot {
    pub fn stage_new_file(&self, path: &str) -> Result<StagedFile, ZeexError> {
        let segments = parse_non_root_segments(path)?;
        self.ensure_writable_target(&segments, path, "create file")?;
        let (parent, leaf) = open_parent_for_segments(self.root_dir(), &segments, path)?;
        validate_publish_target_entry(&parent, &leaf, path, PublishMode::RequireAtomicCreate)?;
        self.stage_file(path)
    }

    pub fn stage_upload(&self, path: &str) -> Result<StagedFile, ZeexError> {
        self.resolve_non_root(path)?;
        let segments = parse_non_root_segments(path)?;
        self.ensure_writable_target(&segments, path, "upload file")?;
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
        self.ensure_writable_target(&segments, relative, "write file")?;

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
        self.ensure_writable_target(&segments, relative, "write file")?;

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

        publish_temp_file_into_dir_with_options(
            &mut guard,
            target_parent,
            target_leaf,
            reported_path,
            mode,
            Some(self.caps()),
            true,
        )?;
        Ok(bytes_written)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn copy_stream_into_dir_cancellable<R: Read + Send>(
        &self,
        target_parent: &Dir,
        target_leaf: &str,
        reported_path: &str,
        reader: &mut R,
        expected_size: Option<u64>,
        buffer: &mut [u8],
        mode: PublishMode,
        durability: TransferDurability,
        sync_dirs: bool,
        preopened_temp_dir: Option<&Dir>,
        progress: Option<&ActiveTransferHandle>,
    ) -> Result<u64, TransferStepError> {
        let owned_temp_dir;
        let temp_dir = if let Some(dir) = preopened_temp_dir {
            dir
        } else {
            owned_temp_dir = match durability {
                TransferDurability::BestEffortCopy => {
                    self.ensure_internal_temp_dir_handle_fast()?
                }
                TransferDurability::DurableMove => self.ensure_internal_temp_dir_handle()?,
            };
            &owned_temp_dir
        };
        let (mut guard, file) = create_unique_temp_std_file(temp_dir)?;

        let bytes_written = {
            let mut temp_file = file;
            let use_pipeline = durability == TransferDurability::BestEffortCopy
                && expected_size.is_some_and(|size| size >= 4 * 1024 * 1024);
            let written = if use_pipeline {
                stream_copy_pipelined_cancellable(
                    reader,
                    &mut temp_file,
                    buffer.len(),
                    reported_path,
                    progress,
                )?
            } else {
                stream_copy_cancellable(reader, &mut temp_file, buffer, reported_path, progress)?
            };
            temp_file
                .flush()
                .map_err(|error| map_io_error(reported_path, &error))?;
            if durability == TransferDurability::DurableMove {
                temp_file
                    .sync_all()
                    .map_err(|error| map_io_error(reported_path, &error))?;
                let staged_meta = temp_file
                    .metadata()
                    .map_err(|error| map_io_error(reported_path, &error))?;
                if staged_meta.len() != written {
                    return Err(ZeexError::Internal {
                        detail: format!("staged size verification failed for {reported_path}"),
                    }
                    .into());
                }
            }
            written
        };

        if progress.is_some_and(ActiveTransferHandle::is_cancelled) {
            return Err(TransferStepError::Cancelled);
        }

        publish_temp_file_into_dir_with_options(
            &mut guard,
            target_parent,
            target_leaf,
            reported_path,
            mode,
            Some(self.caps()),
            sync_dirs,
        )?;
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
        let temp_dir = self.ensure_internal_temp_dir_handle()?;
        let _lock = FileLock::acquire(
            &temp_dir,
            TEXT_SAVE_LOCK_FILE_NAME,
            TEXT_SAVE_LOCK_REPORTED_PATH,
        )?;
        operation()
    }
}
