use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use cap_std::fs::Dir;

use crate::contracts::ZeexError;
use crate::fs::INTERNAL_TEMP_DIR_NAME;
use crate::fs::atomic::{StageDirGuard, TransferDurability, stream_copy_cancellable};
use crate::fs::confined::{
    clone_dir, create_new_regular_file_fast, is_symlink_or_reparse_point, open_confined_dir_owned,
    open_regular_file_read_fast, open_regular_subdir, sync_dir_handle,
};
use crate::fs::error::map_io_error;
use crate::fs::operations::CopyReport;
use crate::fs::path::{StorageRoot, validate_entry_name};
use crate::transfer::{ActiveTransferHandle, TransferStepError};

use super::{PARALLEL_COPY_WORKERS, PARALLEL_WORKER_BUFFER_BYTES};

const MAX_OPEN_COPY_DIRS: usize = 64;
const PARALLEL_STAGE_DIR_FLUSH_LIMIT: usize = 48;

struct DirWorkItem {
    source_dir: Option<Dir>,
    stage_dir: Option<Dir>,
    source_segments: Vec<String>,
    source_relative: String,
    stage_segments: Vec<String>,
    dest_relative: String,
}

struct StagedFileTask {
    source_dir: Arc<Dir>,
    stage_dir: Arc<Dir>,
    entry_name: String,
    source_relative: String,
    dest_relative: String,
}

struct DirCopyProgress<'a> {
    files_copied: u64,
    directories_created: u64,
    bytes_copied: u64,
    work_stack: Vec<DirWorkItem>,
    deferred_files: Vec<StagedFileTask>,
    deferred_dir_pairs: usize,
    buffer: &'a mut [u8],
    durability: TransferDurability,
    progress: Option<&'a ActiveTransferHandle>,
}

fn flush_deferred_staged_files_serial(
    tasks: &[StagedFileTask],
    dir_progress: &mut DirCopyProgress<'_>,
) -> Result<(), TransferStepError> {
    for task in tasks {
        if dir_progress
            .progress
            .is_some_and(ActiveTransferHandle::is_cancelled)
        {
            return Err(TransferStepError::Cancelled);
        }
        if let Some(handle) = dir_progress.progress {
            handle.set_active_item(Some(task.entry_name.clone()));
        }
        let written = copy_file_into_stage(
            &task.source_dir,
            &task.stage_dir,
            &task.entry_name,
            &task.source_relative,
            &task.dest_relative,
            dir_progress.buffer,
            dir_progress.durability,
            dir_progress.progress,
        )?;
        dir_progress.files_copied = dir_progress.files_copied.saturating_add(1);
        dir_progress.bytes_copied = dir_progress.bytes_copied.saturating_add(written);
        if let Some(handle) = dir_progress.progress {
            handle.add_completed_entries(1);
        }
    }
    Ok(())
}

fn flush_deferred_staged_files(
    dir_progress: &mut DirCopyProgress<'_>,
) -> Result<(), TransferStepError> {
    let tasks = std::mem::take(&mut dir_progress.deferred_files);
    dir_progress.deferred_dir_pairs = 0;
    if tasks.is_empty() {
        return Ok(());
    }
    if tasks.len() < 4 {
        return flush_deferred_staged_files_serial(&tasks, dir_progress);
    }

    let worker_count = PARALLEL_COPY_WORKERS.min(tasks.len());
    let next_index = AtomicUsize::new(0);
    let stop_flag = AtomicBool::new(false);
    let cancelled_flag = AtomicBool::new(false);
    let copied_files = std::sync::atomic::AtomicU64::new(0);
    let copied_bytes = std::sync::atomic::AtomicU64::new(0);
    let first_error: Mutex<Option<ZeexError>> = Mutex::new(None);
    let durability = dir_progress.durability;
    let progress = dir_progress.progress;

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            let tasks = &tasks;
            let next_index = &next_index;
            let stop_flag = &stop_flag;
            let cancelled_flag = &cancelled_flag;
            let copied_files = &copied_files;
            let copied_bytes = &copied_bytes;
            let first_error = &first_error;
            scope.spawn(move || {
                let mut local_buf = vec![0_u8; PARALLEL_WORKER_BUFFER_BYTES];
                loop {
                    if stop_flag.load(Ordering::Relaxed)
                        || progress.is_some_and(ActiveTransferHandle::is_cancelled)
                    {
                        if progress.is_some_and(ActiveTransferHandle::is_cancelled) {
                            cancelled_flag.store(true, Ordering::Relaxed);
                        }
                        break;
                    }
                    let idx = next_index.fetch_add(1, Ordering::Relaxed);
                    let Some(task) = tasks.get(idx) else {
                        break;
                    };
                    if let Some(handle) = progress {
                        handle.set_active_item(Some(task.entry_name.clone()));
                    }
                    match copy_file_into_stage(
                        &task.source_dir,
                        &task.stage_dir,
                        &task.entry_name,
                        &task.source_relative,
                        &task.dest_relative,
                        &mut local_buf,
                        durability,
                        progress,
                    ) {
                        Ok(written) => {
                            copied_files.fetch_add(1, Ordering::Relaxed);
                            copied_bytes.fetch_add(written, Ordering::Relaxed);
                            if let Some(handle) = progress {
                                handle.add_completed_entries(1);
                            }
                        }
                        Err(TransferStepError::Cancelled) => {
                            cancelled_flag.store(true, Ordering::Relaxed);
                            stop_flag.store(true, Ordering::Relaxed);
                            break;
                        }
                        Err(TransferStepError::Error(error)) => {
                            let mut guard = first_error
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if guard.is_none() {
                                *guard = Some(error);
                            }
                            stop_flag.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                }
            });
        }
    });

    dir_progress.files_copied = dir_progress
        .files_copied
        .saturating_add(copied_files.load(Ordering::Relaxed));
    dir_progress.bytes_copied = dir_progress
        .bytes_copied
        .saturating_add(copied_bytes.load(Ordering::Relaxed));
    if cancelled_flag.load(Ordering::Relaxed)
        || progress.is_some_and(ActiveTransferHandle::is_cancelled)
    {
        return Err(TransferStepError::Cancelled);
    }
    if let Some(error) = first_error
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
    {
        return Err(TransferStepError::Error(error));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn stage_cross_volume_directory(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    durability: TransferDurability,
    initial_source_dir: Dir,
    source_segments: Vec<String>,
    source_relative: &str,
    dest_relative: &str,
    buffer: &mut [u8],
    progress: Option<&ActiveTransferHandle>,
) -> Result<(StageDirGuard, CopyReport), TransferStepError> {
    let sync_dirs = durability == TransferDurability::DurableMove;
    let stage_guard = dest_root.create_unique_staging_dir_with_sync(sync_dirs)?;
    let stage_root = stage_guard.open_dir()?;
    let initial_stage_dir = clone_dir(&stage_root, dest_relative)?;
    let mut dir_progress = DirCopyProgress {
        files_copied: 0,
        directories_created: 1,
        bytes_copied: 0,
        work_stack: vec![DirWorkItem {
            source_dir: Some(initial_source_dir),
            stage_dir: Some(initial_stage_dir),
            source_segments,
            source_relative: source_relative.to_owned(),
            stage_segments: Vec::new(),
            dest_relative: dest_relative.to_owned(),
        }],
        deferred_files: Vec::new(),
        deferred_dir_pairs: 0,
        buffer,
        durability,
        progress,
    };

    while let Some(item) = dir_progress.work_stack.pop() {
        if dir_progress
            .progress
            .is_some_and(ActiveTransferHandle::is_cancelled)
        {
            return Err(TransferStepError::Cancelled);
        }
        copy_dir_children(source_root, &stage_root, item, &mut dir_progress)?;
        if dir_progress.deferred_dir_pairs >= PARALLEL_STAGE_DIR_FLUSH_LIMIT {
            flush_deferred_staged_files(&mut dir_progress)?;
        }
    }
    flush_deferred_staged_files(&mut dir_progress)?;

    if sync_dirs {
        sync_dir_handle(&stage_root, dest_relative)?;
        drop(stage_root);
        sync_dir_handle(stage_guard.temp_dir(), INTERNAL_TEMP_DIR_NAME)?;
    }

    Ok((
        stage_guard,
        CopyReport {
            source_relative_path: source_relative.to_owned(),
            destination_relative_path: dest_relative.to_owned(),
            files_copied: dir_progress.files_copied,
            directories_created: dir_progress.directories_created,
            bytes_copied: dir_progress.bytes_copied,
        },
    ))
}

#[derive(Clone, Copy)]
enum CopyChildKind {
    File,
    Directory,
}

#[cfg(unix)]
fn classify_copy_child(
    source_dir: &Dir,
    entry: &cap_std::fs::DirEntry,
    entry_name: &str,
    child_source_relative: &str,
) -> Result<CopyChildKind, ZeexError> {
    if let Ok(file_type) = entry.file_type() {
        if file_type.is_symlink() {
            return Err(ZeexError::InvalidPath {
                path: child_source_relative.to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }
        if file_type.is_file() {
            return Ok(CopyChildKind::File);
        }
        if file_type.is_dir() {
            return Ok(CopyChildKind::Directory);
        }
    }
    classify_copy_child_via_metadata(source_dir, entry_name, child_source_relative)
}

#[cfg(not(unix))]
fn classify_copy_child(
    source_dir: &Dir,
    _entry: &cap_std::fs::DirEntry,
    entry_name: &str,
    child_source_relative: &str,
) -> Result<CopyChildKind, ZeexError> {
    classify_copy_child_via_metadata(source_dir, entry_name, child_source_relative)
}

fn classify_copy_child_via_metadata(
    source_dir: &Dir,
    entry_name: &str,
    child_source_relative: &str,
) -> Result<CopyChildKind, ZeexError> {
    let child_meta = source_dir
        .symlink_metadata(entry_name)
        .map_err(|error| map_io_error(child_source_relative, &error))?;
    if is_symlink_or_reparse_point(&child_meta) {
        return Err(ZeexError::InvalidPath {
            path: child_source_relative.to_owned(),
            reason: String::from("path escapes storage root through symlink or mount"),
        });
    }
    if child_meta.is_file() {
        Ok(CopyChildKind::File)
    } else if child_meta.is_dir() {
        Ok(CopyChildKind::Directory)
    } else {
        Err(ZeexError::InvalidPath {
            path: child_source_relative.to_owned(),
            reason: String::from("unsupported filesystem entry type for cross-volume copy"),
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn enqueue_cross_volume_subdir(
    source_dir: &Dir,
    stage_dir: &Dir,
    source_segments: &[String],
    stage_segments: &[String],
    entry_name: &str,
    child_source_relative: String,
    child_dest_relative: String,
    dir_progress: &mut DirCopyProgress<'_>,
) -> Result<(), TransferStepError> {
    let mut child_source_segments = source_segments.to_vec();
    child_source_segments.push(entry_name.to_owned());
    let mut child_stage_segments = stage_segments.to_vec();
    child_stage_segments.push(entry_name.to_owned());
    stage_dir
        .create_dir(entry_name)
        .map_err(|error| map_io_error(&child_dest_relative, &error))?;
    dir_progress.directories_created = dir_progress.directories_created.saturating_add(1);
    let (held_source, held_stage) = if dir_progress.work_stack.len() < MAX_OPEN_COPY_DIRS {
        let opened_src = open_regular_subdir(
            source_dir,
            entry_name,
            &child_source_relative,
            "source path is not a directory",
        )?;
        let opened_stage = open_regular_subdir(
            stage_dir,
            entry_name,
            &child_dest_relative,
            "destination path is not a directory",
        )?;
        (Some(opened_src), Some(opened_stage))
    } else {
        (None, None)
    };
    dir_progress.work_stack.push(DirWorkItem {
        source_dir: held_source,
        stage_dir: held_stage,
        source_segments: child_source_segments,
        source_relative: child_source_relative,
        stage_segments: child_stage_segments,
        dest_relative: child_dest_relative,
    });
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn copy_or_defer_stage_file(
    source_dir: &Arc<Dir>,
    stage_dir: &Arc<Dir>,
    entry_name: String,
    child_source_relative: String,
    child_dest_relative: String,
    defer_files: bool,
    dir_progress: &mut DirCopyProgress<'_>,
) -> Result<bool, TransferStepError> {
    if defer_files {
        dir_progress.deferred_files.push(StagedFileTask {
            source_dir: Arc::clone(source_dir),
            stage_dir: Arc::clone(stage_dir),
            entry_name,
            source_relative: child_source_relative,
            dest_relative: child_dest_relative,
        });
        return Ok(true);
    }
    if let Some(handle) = dir_progress.progress {
        handle.set_active_item(Some(entry_name.clone()));
    }
    let written = copy_file_into_stage(
        source_dir,
        stage_dir,
        &entry_name,
        &child_source_relative,
        &child_dest_relative,
        dir_progress.buffer,
        dir_progress.durability,
        dir_progress.progress,
    )?;
    dir_progress.files_copied = dir_progress.files_copied.saturating_add(1);
    dir_progress.bytes_copied = dir_progress.bytes_copied.saturating_add(written);
    if let Some(handle) = dir_progress.progress {
        handle.add_completed_entries(1);
    }
    Ok(false)
}

fn copy_dir_children(
    source_root: &StorageRoot,
    stage_root: &Dir,
    item: DirWorkItem,
    dir_progress: &mut DirCopyProgress<'_>,
) -> Result<(), TransferStepError> {
    let DirWorkItem {
        source_dir: held_source,
        stage_dir: held_stage,
        source_segments,
        source_relative,
        stage_segments,
        dest_relative,
    } = item;
    let source_dir = Arc::new(held_source.map_or_else(
        || {
            open_confined_dir_owned(
                source_root.root_dir(),
                &source_segments,
                &source_relative,
                "source path is not a directory",
            )
        },
        Ok,
    )?);
    let stage_dir = Arc::new(held_stage.map_or_else(
        || {
            open_confined_dir_owned(
                stage_root,
                &stage_segments,
                &dest_relative,
                "destination path is not a directory",
            )
        },
        Ok,
    )?);
    let defer_files = dir_progress.durability == TransferDurability::BestEffortCopy;
    let mut queued_any_file = false;
    let entries = source_dir
        .entries()
        .map_err(|error| map_io_error(&source_relative, &error))?;
    for entry_result in entries {
        if dir_progress
            .progress
            .is_some_and(ActiveTransferHandle::is_cancelled)
        {
            return Err(TransferStepError::Cancelled);
        }
        let entry = entry_result.map_err(|error| map_io_error(&source_relative, &error))?;
        let entry_name = entry
            .file_name()
            .into_string()
            .map_err(|_| ZeexError::InvalidPath {
                path: source_relative.clone(),
                reason: String::from("directory contains an entry with a non-UTF-8 name"),
            })?;
        validate_entry_name(&entry_name)?;

        let child_source_relative = format!("{source_relative}/{entry_name}");
        let child_dest_relative = format!("{dest_relative}/{entry_name}");
        match classify_copy_child(&source_dir, &entry, &entry_name, &child_source_relative)? {
            CopyChildKind::File => {
                queued_any_file |= copy_or_defer_stage_file(
                    &source_dir,
                    &stage_dir,
                    entry_name,
                    child_source_relative,
                    child_dest_relative,
                    defer_files,
                    dir_progress,
                )?;
            }
            CopyChildKind::Directory => {
                enqueue_cross_volume_subdir(
                    &source_dir,
                    &stage_dir,
                    &source_segments,
                    &stage_segments,
                    &entry_name,
                    child_source_relative,
                    child_dest_relative,
                    dir_progress,
                )?;
            }
        }
    }
    if queued_any_file {
        dir_progress.deferred_dir_pairs = dir_progress.deferred_dir_pairs.saturating_add(1);
    }
    if dir_progress.durability == TransferDurability::DurableMove {
        sync_dir_handle(&stage_dir, &dest_relative)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn copy_file_into_stage(
    source_dir: &Dir,
    stage_dir: &Dir,
    entry_name: &str,
    child_source_relative: &str,
    child_dest_relative: &str,
    buffer: &mut [u8],
    durability: TransferDurability,
    progress: Option<&ActiveTransferHandle>,
) -> Result<u64, TransferStepError> {
    let mut source_file =
        open_regular_file_read_fast(source_dir, entry_name, child_source_relative)?;
    let mut staged_file = create_new_regular_file_fast(stage_dir, entry_name, child_dest_relative)
        .map_err(|error| map_io_error(child_dest_relative, &error))?;
    let written = stream_copy_cancellable(
        &mut source_file,
        &mut staged_file,
        buffer,
        child_dest_relative,
        progress,
    )?;
    staged_file
        .flush()
        .map_err(|error| map_io_error(child_dest_relative, &error))?;
    if durability == TransferDurability::DurableMove {
        staged_file
            .sync_all()
            .map_err(|error| map_io_error(child_dest_relative, &error))?;
    }
    drop(staged_file);
    drop(source_file);
    Ok(written)
}
