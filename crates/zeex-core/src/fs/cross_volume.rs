use std::collections::VecDeque;
use std::io::{self, Write};

use cap_std::fs::{Dir, OpenOptions as CapOpenOptions};

use crate::contracts::{ConflictPolicy, ConflictResolution, StorageEntryKind, ZeexError};
use crate::fs::atomic::{PublishMode, StageDirGuard, stream_copy_with_buffer};
use crate::fs::confined::{
    is_symlink_or_reparse_point, open_confined_dir_owned, open_parent_for_segments,
    open_regular_file_read, remove_entry_in_dir, sync_dir_handle,
};
use crate::fs::error::map_io_error;
use crate::fs::metadata::kind_from_cap_metadata;
use crate::fs::operations::{CopyReport, MoveReport};
use crate::fs::path::{StorageRoot, ValidatedPath, parse_non_root_segments, validate_entry_name};
use crate::fs::{INTERNAL_TEMP_DIR_NAME, STREAM_COPY_BUFFER_BYTES};
use crate::trash::{
    BatchTransferOutcome, BatchTransferReport, ConflictActionInput, ConflictOperation,
    ConflictPrompt, TransferEntryOutcome, TransferItem, TrashItemId, TrashReason,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CrossVolumeKind {
    Copy,
    Move,
}

impl CrossVolumeKind {
    const fn operation(self) -> ConflictOperation {
        match self {
            Self::Copy => ConflictOperation::Copy,
            Self::Move => ConflictOperation::Move,
        }
    }

    const fn trash_reason(self) -> TrashReason {
        match self {
            Self::Copy => TrashReason::OverwrittenByCopy,
            Self::Move => TrashReason::OverwrittenByMove,
        }
    }
}

struct ConflictQueue {
    sticky_policy: Option<ConflictPolicy>,
    pending_resolutions: VecDeque<ConflictResolution>,
}

impl ConflictQueue {
    fn from_input(input: ConflictActionInput) -> Self {
        let pending_resolutions = match input {
            ConflictActionInput::Prompt => VecDeque::new(),
            ConflictActionInput::Single(resolution) => VecDeque::from([resolution]),
            ConflictActionInput::PerConflict(resolutions) => VecDeque::from(resolutions),
        };
        Self {
            sticky_policy: None,
            pending_resolutions,
        }
    }

    fn next_policy(&mut self) -> Option<ConflictPolicy> {
        if let Some(policy) = self.sticky_policy {
            return Some(policy);
        }
        let resolution = self.pending_resolutions.pop_front()?;
        if resolution.apply_to_all {
            self.sticky_policy = Some(resolution.policy);
        }
        Some(resolution.policy)
    }

    const fn sticky_policy(&self) -> Option<ConflictPolicy> {
        self.sticky_policy
    }
}

struct DirWorkItem {
    source_segments: Vec<String>,
    source_relative: String,
    stage_segments: Vec<String>,
    dest_relative: String,
}

struct DirCopyProgress<'a> {
    files_copied: u64,
    directories_created: u64,
    bytes_copied: u64,
    work_stack: Vec<DirWorkItem>,
    buffer: &'a mut [u8],
}

pub(crate) fn copy_entries_across_volumes(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    items: &[TransferItem],
    input: ConflictActionInput,
) -> Result<BatchTransferOutcome, ZeexError> {
    execute_cross_volume_batch(source_root, dest_root, CrossVolumeKind::Copy, items, input)
}

pub(crate) fn move_entries_across_volumes(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    items: &[TransferItem],
    input: ConflictActionInput,
) -> Result<BatchTransferOutcome, ZeexError> {
    execute_cross_volume_batch(source_root, dest_root, CrossVolumeKind::Move, items, input)
}

fn execute_cross_volume_batch(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    kind: CrossVolumeKind,
    items: &[TransferItem],
    input: ConflictActionInput,
) -> Result<BatchTransferOutcome, ZeexError> {
    for item in items {
        let _ = source_root.resolve_non_root(&item.source_relative_path)?;
        let _ = dest_root.resolve_non_root(&item.destination_relative_path)?;
    }
    let mut queue = ConflictQueue::from_input(input);
    let mut completed = Vec::with_capacity(items.len());

    for (index, item) in items.iter().enumerate() {
        match execute_cross_volume_single(
            source_root,
            dest_root,
            kind,
            &item.source_relative_path,
            &item.destination_relative_path,
            &mut queue,
        )? {
            SingleStep::Completed(entry) => completed.push(entry),
            SingleStep::Conflict(prompt) => {
                let remaining = items
                    .get(index..)
                    .map_or_else(Vec::new, <[TransferItem]>::to_vec);
                return Ok(BatchTransferOutcome::PendingConflict {
                    completed,
                    conflict: prompt,
                    remaining,
                });
            }
        }
    }

    Ok(BatchTransferOutcome::Completed(BatchTransferReport {
        entries: completed,
        applied_to_all_policy: queue.sticky_policy(),
    }))
}

enum SingleStep {
    Completed(TransferEntryOutcome),
    Conflict(ConflictPrompt),
}

fn execute_cross_volume_single(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    kind: CrossVolumeKind,
    from_relative: &str,
    to_relative: &str,
    queue: &mut ConflictQueue,
) -> Result<SingleStep, ZeexError> {
    let from = source_root.resolve_non_root(from_relative)?;
    let to = dest_root.resolve_non_root(to_relative)?;
    let from_segments = parse_non_root_segments(from.relative_path())?;
    let to_segments = parse_non_root_segments(to.relative_path())?;

    if kind == CrossVolumeKind::Move {
        source_root.ensure_writable_existing_entry(&from_segments, from.relative_path(), "move")?;
        dest_root.ensure_writable_target(&to_segments, to.relative_path(), "move")?;
    } else {
        dest_root.ensure_writable_target(&to_segments, to.relative_path(), "copy")?;
    }

    let (from_parent, from_leaf) =
        open_parent_for_segments(source_root.root_dir(), &from_segments, from.relative_path())?;
    let from_meta = from_parent
        .symlink_metadata(&from_leaf)
        .map_err(|error| map_io_error(from.relative_path(), &error))?;
    if is_symlink_or_reparse_point(&from_meta) {
        return Err(ZeexError::InvalidPath {
            path: from.relative_path().to_owned(),
            reason: String::from("path escapes storage root through symlink or mount"),
        });
    }
    let source_kind = kind_from_cap_metadata(&from_meta);
    if !matches!(
        source_kind,
        StorageEntryKind::File | StorageEntryKind::Directory
    ) {
        return Err(ZeexError::InvalidPath {
            path: from.relative_path().to_owned(),
            reason: String::from("unsupported filesystem entry type for cross-volume transfer"),
        });
    }
    drop(from_parent);

    let (to_parent, to_leaf) =
        open_parent_for_segments(dest_root.root_dir(), &to_segments, to.relative_path())?;
    match to_parent.symlink_metadata(&to_leaf) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            drop(to_parent);
            let entry =
                run_direct_cross_volume(source_root, dest_root, kind, &from, &to, None, None)?;
            Ok(SingleStep::Completed(entry))
        }
        Ok(existing_meta) => {
            if is_symlink_or_reparse_point(&existing_meta) {
                return Err(ZeexError::InvalidPath {
                    path: to.relative_path().to_owned(),
                    reason: String::from("path escapes storage root through symlink or mount"),
                });
            }
            let existing_kind = kind_from_cap_metadata(&existing_meta);
            drop(to_parent);
            resolve_cross_volume_conflict(
                source_root,
                dest_root,
                kind,
                &from,
                &to,
                source_kind,
                existing_kind,
                queue,
            )
        }
        Err(error) => Err(map_io_error(to.relative_path(), &error)),
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_cross_volume_conflict(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    kind: CrossVolumeKind,
    from: &ValidatedPath,
    to: &ValidatedPath,
    source_kind: StorageEntryKind,
    existing_kind: StorageEntryKind,
    queue: &mut ConflictQueue,
) -> Result<SingleStep, ZeexError> {
    let parent_relative = to.parent_relative_path().unwrap_or_default();
    let destination_name = to.file_name().ok_or_else(|| ZeexError::InvalidPath {
        path: to.relative_path().to_owned(),
        reason: String::from("destination path does not have an entry name"),
    })?;

    let Some(policy) = queue.next_policy() else {
        let suggested_rename_relative_path = dest_root.generate_non_conflicting_relative_path(
            parent_relative,
            destination_name,
            source_kind,
        )?;
        return Ok(SingleStep::Conflict(ConflictPrompt {
            operation: kind.operation(),
            source_relative_path: from.relative_path().to_owned(),
            destination_relative_path: to.relative_path().to_owned(),
            source_kind,
            existing_kind,
            suggested_rename_relative_path,
            trash_item_id: None,
        }));
    };

    match policy {
        ConflictPolicy::Skip => Ok(SingleStep::Completed(TransferEntryOutcome::Skipped {
            source_relative_path: from.relative_path().to_owned(),
            destination_relative_path: to.relative_path().to_owned(),
        })),
        ConflictPolicy::Overwrite => {
            let replaced = dest_root.move_to_trash(to.relative_path(), kind.trash_reason())?;
            match run_direct_cross_volume(
                source_root,
                dest_root,
                kind,
                from,
                to,
                Some(ConflictPolicy::Overwrite),
                Some(replaced.id.clone()),
            ) {
                Ok(entry) => Ok(SingleStep::Completed(entry)),
                Err(error) => {
                    let _ = dest_root.rollback_trashed_entry(&replaced);
                    Err(error)
                }
            }
        }
        ConflictPolicy::Rename => {
            let renamed_relative = dest_root.generate_non_conflicting_relative_path(
                parent_relative,
                destination_name,
                source_kind,
            )?;
            let renamed_to = dest_root.resolve_non_root(&renamed_relative)?;
            let entry = run_direct_cross_volume(
                source_root,
                dest_root,
                kind,
                from,
                &renamed_to,
                Some(ConflictPolicy::Rename),
                None,
            )?;
            Ok(SingleStep::Completed(entry))
        }
    }
}

fn run_direct_cross_volume(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    kind: CrossVolumeKind,
    from: &ValidatedPath,
    to: &ValidatedPath,
    applied_policy: Option<ConflictPolicy>,
    overwritten_trash_item_id: Option<TrashItemId>,
) -> Result<TransferEntryOutcome, ZeexError> {
    let report = copy_entry_between_roots(source_root, dest_root, from, to)?;
    if kind == CrossVolumeKind::Copy {
        return Ok(TransferEntryOutcome::Copied {
            report,
            applied_policy,
            overwritten_trash_item_id,
        });
    }

    let from_segments = parse_non_root_segments(from.relative_path())?;
    let (remove_parent, remove_leaf) =
        open_parent_for_segments(source_root.root_dir(), &from_segments, from.relative_path())?;
    remove_entry_in_dir(&remove_parent, &remove_leaf, from.relative_path())?;
    sync_dir_handle(&remove_parent, from.relative_path())?;

    Ok(TransferEntryOutcome::Moved {
        report: MoveReport {
            source_relative_path: report.source_relative_path,
            destination_relative_path: report.destination_relative_path,
            used_streaming_fallback: true,
            files_moved: report.files_copied,
            directories_created: report.directories_created,
            bytes_moved: report.bytes_copied,
        },
        applied_policy,
        overwritten_trash_item_id,
    })
}

fn copy_entry_between_roots(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    from: &ValidatedPath,
    to: &ValidatedPath,
) -> Result<CopyReport, ZeexError> {
    let from_segments = parse_non_root_segments(from.relative_path())?;
    let to_segments = parse_non_root_segments(to.relative_path())?;

    let (from_parent, from_leaf) =
        open_parent_for_segments(source_root.root_dir(), &from_segments, from.relative_path())?;
    let from_meta = from_parent
        .symlink_metadata(&from_leaf)
        .map_err(|error| map_io_error(from.relative_path(), &error))?;
    if is_symlink_or_reparse_point(&from_meta) {
        return Err(ZeexError::InvalidPath {
            path: from.relative_path().to_owned(),
            reason: String::from("path escapes storage root through symlink or mount"),
        });
    }

    let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];
    if from_meta.is_file() {
        let mut source_file =
            open_regular_file_read(&from_parent, &from_leaf, from.relative_path())?;
        let (to_parent, to_leaf) =
            open_parent_for_segments(dest_root.root_dir(), &to_segments, to.relative_path())?;
        let bytes_copied = dest_root.atomic_write_into_dir(
            &to_parent,
            &to_leaf,
            to.relative_path(),
            &mut source_file,
            &mut buffer,
            PublishMode::CreateNewOnly,
        )?;
        drop(source_file);
        let dest_meta = to_parent
            .symlink_metadata(&to_leaf)
            .map_err(|error| map_io_error(to.relative_path(), &error))?;
        if dest_meta.len() != bytes_copied {
            return Err(ZeexError::Internal {
                detail: format!(
                    "destination size verification failed after cross-volume copy of {}",
                    to.relative_path()
                ),
            });
        }
        return Ok(CopyReport {
            source_relative_path: from.relative_path().to_owned(),
            destination_relative_path: to.relative_path().to_owned(),
            files_copied: 1,
            directories_created: 0,
            bytes_copied,
        });
    }

    if from_meta.is_dir() {
        drop(from_parent);
        let source_owned: Vec<String> = from_segments.iter().map(|seg| (*seg).to_owned()).collect();
        let (mut stage_guard, report) = stage_cross_volume_directory(
            source_root,
            dest_root,
            source_owned,
            from.relative_path(),
            to.relative_path(),
            &mut buffer,
        )?;
        let (publish_parent, publish_leaf) =
            open_parent_for_segments(dest_root.root_dir(), &to_segments, to.relative_path())?;
        stage_guard.publish_new(&publish_parent, &publish_leaf, to.relative_path())?;
        return Ok(report);
    }

    Err(ZeexError::InvalidPath {
        path: from.relative_path().to_owned(),
        reason: String::from("unsupported filesystem entry type for cross-volume copy"),
    })
}

fn stage_cross_volume_directory(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    source_segments: Vec<String>,
    source_relative: &str,
    dest_relative: &str,
    buffer: &mut [u8],
) -> Result<(StageDirGuard, CopyReport), ZeexError> {
    let stage_guard = dest_root.create_unique_staging_dir()?;
    let mut progress = DirCopyProgress {
        files_copied: 0,
        directories_created: 1,
        bytes_copied: 0,
        work_stack: vec![DirWorkItem {
            source_segments,
            source_relative: source_relative.to_owned(),
            stage_segments: Vec::new(),
            dest_relative: dest_relative.to_owned(),
        }],
        buffer,
    };

    {
        let stage_root = stage_guard.open_dir()?;
        while let Some(item) = progress.work_stack.pop() {
            copy_dir_children(source_root, &stage_root, &item, &mut progress)?;
        }
        sync_dir_handle(&stage_root, dest_relative)?;
    }
    sync_dir_handle(stage_guard.temp_dir(), INTERNAL_TEMP_DIR_NAME)?;

    Ok((
        stage_guard,
        CopyReport {
            source_relative_path: source_relative.to_owned(),
            destination_relative_path: dest_relative.to_owned(),
            files_copied: progress.files_copied,
            directories_created: progress.directories_created,
            bytes_copied: progress.bytes_copied,
        },
    ))
}

fn copy_dir_children(
    source_root: &StorageRoot,
    stage_root: &Dir,
    item: &DirWorkItem,
    progress: &mut DirCopyProgress<'_>,
) -> Result<(), ZeexError> {
    let source_dir = open_confined_dir_owned(
        source_root.root_dir(),
        &item.source_segments,
        &item.source_relative,
        "source path is not a directory",
    )?;
    let stage_dir = open_confined_dir_owned(
        stage_root,
        &item.stage_segments,
        &item.dest_relative,
        "destination path is not a directory",
    )?;
    let entries = source_dir
        .entries()
        .map_err(|error| map_io_error(&item.source_relative, &error))?;
    for entry_result in entries {
        let entry = entry_result.map_err(|error| map_io_error(&item.source_relative, &error))?;
        let entry_name = entry
            .file_name()
            .into_string()
            .map_err(|_| ZeexError::InvalidPath {
                path: item.source_relative.clone(),
                reason: String::from("directory contains an entry with a non-UTF-8 name"),
            })?;
        validate_entry_name(&entry_name)?;

        let child_source_relative = format!("{}/{entry_name}", item.source_relative);
        let child_dest_relative = format!("{}/{entry_name}", item.dest_relative);
        let child_meta = source_dir
            .symlink_metadata(&entry_name)
            .map_err(|error| map_io_error(&child_source_relative, &error))?;
        if is_symlink_or_reparse_point(&child_meta) {
            return Err(ZeexError::InvalidPath {
                path: child_source_relative,
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }
        if child_meta.is_file() {
            let written = copy_file_into_stage(
                &source_dir,
                &stage_dir,
                &entry_name,
                &child_source_relative,
                &child_dest_relative,
                progress.buffer,
            )?;
            progress.files_copied = progress.files_copied.saturating_add(1);
            progress.bytes_copied = progress.bytes_copied.saturating_add(written);
        } else if child_meta.is_dir() {
            let mut child_source_segments = item.source_segments.clone();
            child_source_segments.push(entry_name.clone());
            let mut child_stage_segments = item.stage_segments.clone();
            child_stage_segments.push(entry_name.clone());
            stage_dir
                .create_dir(&entry_name)
                .map_err(|error| map_io_error(&child_dest_relative, &error))?;
            progress.directories_created = progress.directories_created.saturating_add(1);
            progress.work_stack.push(DirWorkItem {
                source_segments: child_source_segments,
                source_relative: child_source_relative,
                stage_segments: child_stage_segments,
                dest_relative: child_dest_relative,
            });
        } else {
            return Err(ZeexError::InvalidPath {
                path: child_source_relative,
                reason: String::from("unsupported filesystem entry type for cross-volume copy"),
            });
        }
    }
    sync_dir_handle(&stage_dir, &item.dest_relative)?;
    Ok(())
}

fn copy_file_into_stage(
    source_dir: &Dir,
    stage_dir: &Dir,
    entry_name: &str,
    child_source_relative: &str,
    child_dest_relative: &str,
    buffer: &mut [u8],
) -> Result<u64, ZeexError> {
    let mut source_file = open_regular_file_read(source_dir, entry_name, child_source_relative)?;
    let mut options = CapOpenOptions::new();
    options.write(true).create_new(true);
    let mut staged_file = stage_dir
        .open_with(entry_name, &options)
        .map_err(|error| map_io_error(child_dest_relative, &error))?;
    let written = stream_copy_with_buffer(&mut source_file, &mut staged_file, buffer)
        .map_err(|error| map_io_error(child_dest_relative, &error))?;
    staged_file
        .flush()
        .map_err(|error| map_io_error(child_dest_relative, &error))?;
    staged_file
        .sync_all()
        .map_err(|error| map_io_error(child_dest_relative, &error))?;
    drop(staged_file);
    drop(source_file);
    Ok(written)
}
