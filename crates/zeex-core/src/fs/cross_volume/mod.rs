mod tree;

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use cap_std::fs::Dir;

use crate::contracts::{ConflictPolicy, ConflictResolution, StorageEntryKind, ZeexError};
use crate::fs::TRANSFER_COPY_BUFFER_BYTES;
use crate::fs::atomic::{PublishMode, TransferDurability};
use crate::fs::confined::{
    is_symlink_or_reparse_point, open_parent_for_segments, open_regular_file_read_fast,
    open_regular_subdir, remove_entry_in_dir, sync_dir_handle,
};
use crate::fs::error::map_io_error;
use crate::fs::metadata::kind_from_cap_metadata;
use crate::fs::operations::{CopyReport, MoveReport};
use crate::fs::path::{StorageRoot, ValidatedPath, parse_non_root_segments};
use crate::transfer::{ActiveTransferHandle, BatchTransferExecution, TransferStepError};
use crate::trash::{
    BatchTransferOutcome, BatchTransferReport, ConflictActionInput, ConflictOperation,
    ConflictPrompt, TransferEntryOutcome, TransferItem, TrashItemId, TrashReason,
};
use tree::stage_cross_volume_directory;

#[cfg(unix)]
pub(super) const PARALLEL_COPY_WORKERS: usize = 8;
#[cfg(not(unix))]
pub(super) const PARALLEL_COPY_WORKERS: usize = 4;
const PARALLEL_SMALL_FILE_MAX_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const PARALLEL_WORKER_BUFFER_BYTES: usize = 64 * 1024;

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

    const fn durability(self) -> TransferDurability {
        match self {
            Self::Copy => TransferDurability::BestEffortCopy,
            Self::Move => TransferDurability::DurableMove,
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

struct BatchDirCache {
    source_parents: BTreeMap<String, Arc<Dir>>,
    dest_parents: BTreeMap<String, Arc<Dir>>,
}

impl BatchDirCache {
    fn new() -> Self {
        Self {
            source_parents: BTreeMap::new(),
            dest_parents: BTreeMap::new(),
        }
    }

    fn open_source_parent(
        &mut self,
        source_root: &StorageRoot,
        segments: &[&str],
        reported_path: &str,
    ) -> Result<(Arc<Dir>, String), ZeexError> {
        let (leaf, parent_segments) =
            segments
                .split_last()
                .ok_or_else(|| ZeexError::InvalidPath {
                    path: reported_path.to_owned(),
                    reason: String::from("operation is not allowed on storage root itself"),
                })?;
        let key = parent_segments.join("/");
        if let Some(cached) = self.source_parents.get(&key) {
            return Ok((Arc::clone(cached), (*leaf).to_owned()));
        }
        let (parent, owned_leaf) =
            open_parent_for_segments(source_root.root_dir(), segments, reported_path)?;
        let shared = Arc::new(parent);
        if self.source_parents.len() < 16 {
            self.source_parents.insert(key, Arc::clone(&shared));
        }
        Ok((shared, owned_leaf))
    }

    fn open_dest_parent(
        &mut self,
        dest_root: &StorageRoot,
        segments: &[&str],
        reported_path: &str,
    ) -> Result<(Arc<Dir>, String), ZeexError> {
        let (leaf, parent_segments) =
            segments
                .split_last()
                .ok_or_else(|| ZeexError::InvalidPath {
                    path: reported_path.to_owned(),
                    reason: String::from("operation is not allowed on storage root itself"),
                })?;
        let key = parent_segments.join("/");
        if let Some(cached) = self.dest_parents.get(&key) {
            return Ok((Arc::clone(cached), (*leaf).to_owned()));
        }
        let (parent, owned_leaf) =
            open_parent_for_segments(dest_root.root_dir(), segments, reported_path)?;
        let shared = Arc::new(parent);
        if self.dest_parents.len() < 16 {
            self.dest_parents.insert(key, Arc::clone(&shared));
        }
        Ok((shared, owned_leaf))
    }
}

pub(crate) fn copy_entries_across_volumes(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    items: &[TransferItem],
    input: ConflictActionInput,
) -> Result<BatchTransferOutcome, ZeexError> {
    match execute_cross_volume_batch_cancellable(
        source_root,
        dest_root,
        ConflictOperation::Copy,
        items,
        input,
        false,
        None,
    )? {
        BatchTransferExecution::Completed {
            entries,
            applied_to_all_policy,
            ..
        } => Ok(BatchTransferOutcome::Completed(BatchTransferReport {
            entries,
            applied_to_all_policy,
        })),
        BatchTransferExecution::PendingConflict {
            completed,
            conflict,
            remaining,
            ..
        } => Ok(BatchTransferOutcome::PendingConflict {
            completed,
            conflict,
            remaining,
        }),
        BatchTransferExecution::Cancelled { .. } => Err(ZeexError::Internal {
            detail: String::from("transfer unexpectedly cancelled without handle"),
        }),
    }
}

pub(crate) fn move_entries_across_volumes(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    items: &[TransferItem],
    input: ConflictActionInput,
) -> Result<BatchTransferOutcome, ZeexError> {
    match execute_cross_volume_batch_cancellable(
        source_root,
        dest_root,
        ConflictOperation::Move,
        items,
        input,
        false,
        None,
    )? {
        BatchTransferExecution::Completed {
            entries,
            applied_to_all_policy,
            ..
        } => Ok(BatchTransferOutcome::Completed(BatchTransferReport {
            entries,
            applied_to_all_policy,
        })),
        BatchTransferExecution::PendingConflict {
            completed,
            conflict,
            remaining,
            ..
        } => Ok(BatchTransferOutcome::PendingConflict {
            completed,
            conflict,
            remaining,
        }),
        BatchTransferExecution::Cancelled { .. } => Err(ZeexError::Internal {
            detail: String::from("transfer unexpectedly cancelled without handle"),
        }),
    }
}

pub(crate) fn remove_cross_volume_move_sources(
    source_root: &StorageRoot,
    source_paths: &[String],
) -> Result<(), ZeexError> {
    for source_path in source_paths {
        let from_segments = parse_non_root_segments(source_path)?;
        let (remove_parent, remove_leaf) =
            open_parent_for_segments(source_root.root_dir(), &from_segments, source_path)?;
        remove_entry_in_dir(&remove_parent, &remove_leaf, source_path)?;
        sync_dir_handle(&remove_parent, source_path)?;
    }
    Ok(())
}

struct ParallelFileCopyTask {
    from_parent: Arc<Dir>,
    from_leaf: String,
    from_relative: String,
    to_parent: Arc<Dir>,
    to_leaf: String,
    to_relative: String,
    size_bytes: u64,
}

fn try_collect_parallel_file_run(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    validated_items: &[(ValidatedPath, ValidatedPath)],
    start_index: usize,
    dir_cache: &mut BatchDirCache,
) -> Result<Vec<ParallelFileCopyTask>, ZeexError> {
    let mut tasks = Vec::new();
    let limit = validated_items.len().min(start_index + 64);
    let Some(slice) = validated_items.get(start_index..limit) else {
        return Ok(tasks);
    };
    for (from, to) in slice {
        let from_segments = parse_non_root_segments(from.relative_path())?;
        let to_segments = parse_non_root_segments(to.relative_path())?;
        dest_root.ensure_writable_target(&to_segments, to.relative_path(), "copy")?;
        let (from_parent, from_leaf) =
            dir_cache.open_source_parent(source_root, &from_segments, from.relative_path())?;
        let from_meta = from_parent
            .symlink_metadata(&from_leaf)
            .map_err(|error| map_io_error(from.relative_path(), &error))?;
        if is_symlink_or_reparse_point(&from_meta)
            || !from_meta.is_file()
            || from_meta.len() > PARALLEL_SMALL_FILE_MAX_BYTES
        {
            break;
        }
        let (to_parent, to_leaf) =
            dir_cache.open_dest_parent(dest_root, &to_segments, to.relative_path())?;
        match to_parent.symlink_metadata(&to_leaf) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => break,
        }
        tasks.push(ParallelFileCopyTask {
            from_parent,
            from_leaf,
            from_relative: from.relative_path().to_owned(),
            to_parent,
            to_leaf,
            to_relative: to.relative_path().to_owned(),
            size_bytes: from_meta.len(),
        });
    }
    Ok(tasks)
}

fn copy_parallel_file_task(
    dest_root: &StorageRoot,
    temp_dir: &Dir,
    task: &ParallelFileCopyTask,
    buffer: &mut [u8],
    progress: Option<&ActiveTransferHandle>,
) -> Result<TransferEntryOutcome, TransferStepError> {
    if let Some(handle) = progress {
        handle.set_active_item(Some(task.from_leaf.clone()));
    }
    let mut source_file =
        open_regular_file_read_fast(&task.from_parent, &task.from_leaf, &task.from_relative)?;
    let bytes_copied = dest_root.copy_stream_into_dir_cancellable(
        &task.to_parent,
        &task.to_leaf,
        &task.to_relative,
        &mut source_file,
        Some(task.size_bytes),
        buffer,
        PublishMode::CreateNewOnly,
        TransferDurability::BestEffortCopy,
        false,
        Some(temp_dir),
        progress,
    )?;
    if let Some(handle) = progress {
        handle.add_completed_entries(1);
    }
    Ok(TransferEntryOutcome::Copied {
        report: CopyReport {
            source_relative_path: task.from_relative.clone(),
            destination_relative_path: task.to_relative.clone(),
            files_copied: 1,
            directories_created: 0,
            bytes_copied,
        },
        applied_policy: None,
        overwritten_trash_item_id: None,
    })
}

fn run_parallel_file_copy_batch(
    dest_root: &StorageRoot,
    tasks: &[ParallelFileCopyTask],
    progress: Option<&ActiveTransferHandle>,
) -> Result<(Vec<TransferEntryOutcome>, bool), ZeexError> {
    let worker_count = PARALLEL_COPY_WORKERS.min(tasks.len());
    let next_index = AtomicUsize::new(0);
    let stop_flag = AtomicBool::new(false);
    let cancelled_flag = AtomicBool::new(false);
    let first_error: Mutex<Option<ZeexError>> = Mutex::new(None);
    let results: Mutex<Vec<(usize, TransferEntryOutcome)>> =
        Mutex::new(Vec::with_capacity(tasks.len()));
    let shared_temp_dir = Arc::new(dest_root.ensure_internal_temp_dir_handle_fast()?);

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            let next_index = &next_index;
            let stop_flag = &stop_flag;
            let cancelled_flag = &cancelled_flag;
            let first_error = &first_error;
            let results = &results;
            let temp_dir_ref = &shared_temp_dir;
            scope.spawn(move || {
                let mut buffer = vec![0_u8; PARALLEL_WORKER_BUFFER_BYTES];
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
                    match copy_parallel_file_task(
                        dest_root,
                        temp_dir_ref,
                        task,
                        &mut buffer,
                        progress,
                    ) {
                        Ok(outcome) => {
                            let mut guard = results
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            guard.push((idx, outcome));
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

    let mut ordered = results
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ordered.sort_by_key(|(idx, _)| *idx);
    let outcomes: Vec<TransferEntryOutcome> =
        ordered.into_iter().map(|(_, outcome)| outcome).collect();
    if cancelled_flag.load(Ordering::Relaxed)
        || progress.is_some_and(ActiveTransferHandle::is_cancelled)
    {
        return Ok((outcomes, true));
    }
    if let Some(error) = first_error
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
    {
        return Err(error);
    }
    Ok((outcomes, false))
}

fn try_advance_parallel_copy_run(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    validated_items: &[(ValidatedPath, ValidatedPath)],
    index: usize,
    dir_cache: &mut BatchDirCache,
    progress: Option<&ActiveTransferHandle>,
) -> Result<Option<(Vec<TransferEntryOutcome>, usize, bool)>, ZeexError> {
    if validated_items.len().saturating_sub(index) < 4 {
        return Ok(None);
    }
    let parallel_run =
        try_collect_parallel_file_run(source_root, dest_root, validated_items, index, dir_cache)?;
    if parallel_run.len() < 4 {
        return Ok(None);
    }
    let run_len = parallel_run.len();
    let (run_entries, cancelled) =
        run_parallel_file_copy_batch(dest_root, &parallel_run, progress)?;
    Ok(Some((run_entries, run_len, cancelled)))
}

fn validate_cross_volume_items(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    items: &[TransferItem],
) -> Result<Vec<(ValidatedPath, ValidatedPath)>, ZeexError> {
    let mut validated = Vec::with_capacity(items.len());
    for item in items {
        let from = source_root.resolve_non_root(&item.source_relative_path)?;
        let to = dest_root.resolve_non_root(&item.destination_relative_path)?;
        validated.push((from, to));
    }
    Ok(validated)
}

pub(crate) fn execute_cross_volume_batch_cancellable(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    operation: ConflictOperation,
    items: &[TransferItem],
    input: ConflictActionInput,
    defer_source_removal: bool,
    progress: Option<&ActiveTransferHandle>,
) -> Result<BatchTransferExecution, ZeexError> {
    let kind = match operation {
        ConflictOperation::Copy => CrossVolumeKind::Copy,
        ConflictOperation::Move => CrossVolumeKind::Move,
        ConflictOperation::Restore => {
            return Err(ZeexError::Internal {
                detail: String::from("restore operation cannot execute cross-volume"),
            });
        }
    };

    let validated_items = validate_cross_volume_items(source_root, dest_root, items)?;

    let mut queue = ConflictQueue::from_input(input);
    let mut completed = Vec::with_capacity(items.len());
    let mut deferred_source_removals = Vec::new();
    let mut buffer = vec![0_u8; TRANSFER_COPY_BUFFER_BYTES];
    let mut dir_cache = BatchDirCache::new();
    let mut index = 0;

    while index < validated_items.len() {
        if progress.is_some_and(ActiveTransferHandle::is_cancelled) {
            return Ok(BatchTransferExecution::Cancelled {
                completed,
                deferred_source_removals,
                restored_in_flight_trash: 0,
            });
        }

        if kind == CrossVolumeKind::Copy
            && let Some((run_entries, run_len, cancelled)) = try_advance_parallel_copy_run(
                source_root,
                dest_root,
                &validated_items,
                index,
                &mut dir_cache,
                progress,
            )?
        {
            completed.extend(run_entries);
            if cancelled {
                return Ok(BatchTransferExecution::Cancelled {
                    completed,
                    deferred_source_removals,
                    restored_in_flight_trash: 0,
                });
            }
            index += run_len;
            continue;
        }

        let Some((from, to)) = validated_items.get(index) else {
            break;
        };
        if let Some(handle) = progress {
            handle.set_active_item(from.file_name().map(str::to_owned));
        }

        match execute_cross_volume_single(
            source_root,
            dest_root,
            kind,
            from,
            to,
            &mut queue,
            &mut buffer,
            &mut dir_cache,
            defer_source_removal,
            progress,
        )? {
            SingleStep::Completed {
                entry,
                deferred_source,
            } => {
                if let Some(source_path) = deferred_source {
                    deferred_source_removals.push(source_path);
                }
                completed.push(entry);
                index += 1;
            }
            SingleStep::Conflict(prompt) => {
                let remaining = items
                    .get(index..)
                    .map_or_else(Vec::new, <[TransferItem]>::to_vec);
                return Ok(BatchTransferExecution::PendingConflict {
                    completed,
                    conflict: prompt,
                    remaining,
                    deferred_source_removals,
                });
            }
            SingleStep::Cancelled {
                restored_in_flight_trash,
            } => {
                return Ok(BatchTransferExecution::Cancelled {
                    completed,
                    deferred_source_removals,
                    restored_in_flight_trash,
                });
            }
        }
    }

    Ok(BatchTransferExecution::Completed {
        entries: completed,
        applied_to_all_policy: queue.sticky_policy(),
        deferred_source_removals,
    })
}

enum SingleStep {
    Completed {
        entry: TransferEntryOutcome,
        deferred_source: Option<String>,
    },
    Conflict(ConflictPrompt),
    Cancelled {
        restored_in_flight_trash: u64,
    },
}

#[allow(clippy::too_many_arguments)]
fn execute_cross_volume_single(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    kind: CrossVolumeKind,
    from: &ValidatedPath,
    to: &ValidatedPath,
    queue: &mut ConflictQueue,
    buffer: &mut [u8],
    dir_cache: &mut BatchDirCache,
    defer_source_removal: bool,
    progress: Option<&ActiveTransferHandle>,
) -> Result<SingleStep, ZeexError> {
    let from_segments = parse_non_root_segments(from.relative_path())?;
    let to_segments = parse_non_root_segments(to.relative_path())?;

    if kind == CrossVolumeKind::Move {
        source_root.ensure_writable_existing_entry(&from_segments, from.relative_path(), "move")?;
        dest_root.ensure_writable_target(&to_segments, to.relative_path(), "move")?;
    } else {
        dest_root.ensure_writable_target(&to_segments, to.relative_path(), "copy")?;
    }

    let (from_parent, from_leaf) =
        dir_cache.open_source_parent(source_root, &from_segments, from.relative_path())?;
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
    let source_size = from_meta.len();
    if !matches!(
        source_kind,
        StorageEntryKind::File | StorageEntryKind::Directory
    ) {
        return Err(ZeexError::InvalidPath {
            path: from.relative_path().to_owned(),
            reason: String::from("unsupported filesystem entry type for cross-volume transfer"),
        });
    }

    let (to_parent, to_leaf) =
        dir_cache.open_dest_parent(dest_root, &to_segments, to.relative_path())?;
    match to_parent.symlink_metadata(&to_leaf) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match run_direct_cross_volume(
                source_root,
                dest_root,
                kind,
                from,
                &from_segments,
                &from_parent,
                &from_leaf,
                source_kind,
                source_size,
                to,
                &to_parent,
                &to_leaf,
                None,
                None,
                buffer,
                defer_source_removal,
                progress,
            ) {
                Ok((entry, deferred_source)) => Ok(SingleStep::Completed {
                    entry,
                    deferred_source,
                }),
                Err(TransferStepError::Cancelled) => Ok(SingleStep::Cancelled {
                    restored_in_flight_trash: 0,
                }),
                Err(TransferStepError::Error(error)) => Err(error),
            }
        }
        Ok(existing_meta) => {
            if is_symlink_or_reparse_point(&existing_meta) {
                return Err(ZeexError::InvalidPath {
                    path: to.relative_path().to_owned(),
                    reason: String::from("path escapes storage root through symlink or mount"),
                });
            }
            let existing_kind = kind_from_cap_metadata(&existing_meta);
            resolve_cross_volume_conflict(
                source_root,
                dest_root,
                kind,
                from,
                &from_segments,
                &from_parent,
                &from_leaf,
                to,
                &to_parent,
                &to_leaf,
                source_kind,
                source_size,
                existing_kind,
                queue,
                buffer,
                dir_cache,
                defer_source_removal,
                progress,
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
    from_segments: &[&str],
    from_parent: &Dir,
    from_leaf: &str,
    to: &ValidatedPath,
    to_parent: &Dir,
    to_leaf: &str,
    source_kind: StorageEntryKind,
    source_size: u64,
    existing_kind: StorageEntryKind,
    queue: &mut ConflictQueue,
    buffer: &mut [u8],
    dir_cache: &mut BatchDirCache,
    defer_source_removal: bool,
    progress: Option<&ActiveTransferHandle>,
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

    if policy == ConflictPolicy::Skip {
        if let Some(handle) = progress {
            handle.add_completed_entries(1);
        }
        return Ok(SingleStep::Completed {
            entry: TransferEntryOutcome::Skipped {
                source_relative_path: from.relative_path().to_owned(),
                destination_relative_path: to.relative_path().to_owned(),
            },
            deferred_source: None,
        });
    }

    let (replaced, renamed_target) = if policy == ConflictPolicy::Overwrite {
        (
            Some(dest_root.move_to_trash(to.relative_path(), kind.trash_reason())?),
            None,
        )
    } else {
        let renamed_relative = dest_root.generate_non_conflicting_relative_path(
            parent_relative,
            destination_name,
            source_kind,
        )?;
        let renamed_to = dest_root.resolve_non_root(&renamed_relative)?;
        let renamed_segments = parse_non_root_segments(renamed_to.relative_path())?;
        let (renamed_parent, renamed_leaf) =
            dir_cache.open_dest_parent(dest_root, &renamed_segments, renamed_to.relative_path())?;
        (None, Some((renamed_to, renamed_parent, renamed_leaf)))
    };

    let (target_to, target_parent, target_leaf) = match &renamed_target {
        Some((renamed_to, renamed_parent, renamed_leaf)) => {
            (renamed_to, renamed_parent.as_ref(), renamed_leaf.as_str())
        }
        None => (to, to_parent, to_leaf),
    };
    let trash_id = replaced.as_ref().map(|item| item.id.clone());
    match run_direct_cross_volume(
        source_root,
        dest_root,
        kind,
        from,
        from_segments,
        from_parent,
        from_leaf,
        source_kind,
        source_size,
        target_to,
        target_parent,
        target_leaf,
        Some(policy),
        trash_id,
        buffer,
        defer_source_removal,
        progress,
    ) {
        Ok((entry, deferred_source)) => Ok(SingleStep::Completed {
            entry,
            deferred_source,
        }),
        Err(TransferStepError::Cancelled) => {
            let restored = replaced.as_ref().map_or(0, |item| {
                u64::from(dest_root.rollback_trashed_entry(item).is_ok())
            });
            Ok(SingleStep::Cancelled {
                restored_in_flight_trash: restored,
            })
        }
        Err(TransferStepError::Error(error)) => {
            if let Some(item) = &replaced {
                let _ = dest_root.rollback_trashed_entry(item);
            }
            Err(error)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_direct_cross_volume(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    kind: CrossVolumeKind,
    from: &ValidatedPath,
    from_segments: &[&str],
    from_parent: &Dir,
    from_leaf: &str,
    source_kind: StorageEntryKind,
    source_size: u64,
    to: &ValidatedPath,
    to_parent: &Dir,
    to_leaf: &str,
    applied_policy: Option<ConflictPolicy>,
    overwritten_trash_item_id: Option<TrashItemId>,
    buffer: &mut [u8],
    defer_source_removal: bool,
    progress: Option<&ActiveTransferHandle>,
) -> Result<(TransferEntryOutcome, Option<String>), TransferStepError> {
    let report = copy_entry_between_roots(
        source_root,
        dest_root,
        kind.durability(),
        from,
        from_segments,
        from_parent,
        from_leaf,
        source_kind,
        source_size,
        to,
        to_parent,
        to_leaf,
        buffer,
        progress,
    )?;

    if kind == CrossVolumeKind::Copy {
        return Ok((
            TransferEntryOutcome::Copied {
                report,
                applied_policy,
                overwritten_trash_item_id,
            },
            None,
        ));
    }

    let deferred_source = if defer_source_removal {
        Some(from.relative_path().to_owned())
    } else {
        remove_entry_in_dir(from_parent, from_leaf, from.relative_path())?;
        sync_dir_handle(from_parent, from.relative_path())?;
        None
    };

    Ok((
        TransferEntryOutcome::Moved {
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
        },
        deferred_source,
    ))
}

#[allow(clippy::too_many_arguments)]
fn copy_entry_between_roots(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    durability: TransferDurability,
    from: &ValidatedPath,
    from_segments: &[&str],
    from_parent: &Dir,
    from_leaf: &str,
    source_kind: StorageEntryKind,
    source_size: u64,
    to: &ValidatedPath,
    to_parent: &Dir,
    to_leaf: &str,
    buffer: &mut [u8],
    progress: Option<&ActiveTransferHandle>,
) -> Result<CopyReport, TransferStepError> {
    if source_kind == StorageEntryKind::File {
        let mut source_file =
            open_regular_file_read_fast(from_parent, from_leaf, from.relative_path())?;
        let sync_dirs = durability == TransferDurability::DurableMove;
        let bytes_copied = dest_root.copy_stream_into_dir_cancellable(
            to_parent,
            to_leaf,
            to.relative_path(),
            &mut source_file,
            Some(source_size),
            buffer,
            PublishMode::CreateNewOnly,
            durability,
            sync_dirs,
            None,
            progress,
        )?;
        drop(source_file);
        if let Some(handle) = progress {
            handle.add_completed_entries(1);
        }
        return Ok(CopyReport {
            source_relative_path: from.relative_path().to_owned(),
            destination_relative_path: to.relative_path().to_owned(),
            files_copied: 1,
            directories_created: 0,
            bytes_copied,
        });
    }

    if source_kind == StorageEntryKind::Directory {
        let source_dir = open_regular_subdir(
            from_parent,
            from_leaf,
            from.relative_path(),
            "source path is not a directory",
        )?;
        let source_owned: Vec<String> = from_segments.iter().map(|seg| (*seg).to_owned()).collect();
        let (mut stage_guard, report) = stage_cross_volume_directory(
            source_root,
            dest_root,
            durability,
            source_dir,
            source_owned,
            from.relative_path(),
            to.relative_path(),
            buffer,
            progress,
        )?;
        if progress.is_some_and(ActiveTransferHandle::is_cancelled) {
            return Err(TransferStepError::Cancelled);
        }
        let sync_dirs = durability == TransferDurability::DurableMove;
        stage_guard.publish_new_with_sync(to_parent, to_leaf, to.relative_path(), sync_dirs)?;
        return Ok(report);
    }

    Err(ZeexError::InvalidPath {
        path: from.relative_path().to_owned(),
        reason: String::from("unsupported filesystem entry type for cross-volume copy"),
    }
    .into())
}
