use std::collections::VecDeque;
use std::io;

use cap_std::fs::Metadata as CapMetadata;

use crate::contracts::{ConflictPolicy, ConflictResolution, StorageEntryKind, ZeexError};
use crate::fs::TRANSFER_COPY_BUFFER_BYTES;
use crate::fs::atomic::TransferDurability;
use crate::fs::confined::{
    is_case_only_same_entry, is_segment_path_same_or_descendant, is_symlink_or_reparse_point,
    open_parent_for_segments,
};
use crate::fs::error::map_io_error;
use crate::fs::metadata::kind_from_cap_metadata;
use crate::fs::path::{StorageRoot, ValidatedPath, parse_non_root_segments};
use crate::transfer::{ActiveTransferHandle, BatchTransferExecution, TransferStepError};
use crate::trash::types::{
    BatchTransferOutcome, BatchTransferReport, ConflictActionInput, ConflictOperation,
    ConflictPrompt, SingleTransferOutcome, TransferEntryOutcome, TransferItem, TrashItemId,
    TrashReason,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransferKind {
    Copy,
    Move,
}

impl TransferKind {
    const fn conflict_operation(self) -> ConflictOperation {
        match self {
            Self::Copy => ConflictOperation::Copy,
            Self::Move => ConflictOperation::Move,
        }
    }

    const fn overwrite_trash_reason(self) -> TrashReason {
        match self {
            Self::Copy => TrashReason::OverwrittenByCopy,
            Self::Move => TrashReason::OverwrittenByMove,
        }
    }

    fn self_containment_reason(self) -> String {
        match self {
            Self::Copy => String::from("cannot copy a directory into itself or its descendant"),
            Self::Move => String::from("cannot move a directory into itself or its descendant"),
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

    fn from_option(resolution: Option<ConflictResolution>) -> Self {
        match resolution {
            Some(chosen) => Self::from_input(ConflictActionInput::Single(chosen)),
            None => Self::from_input(ConflictActionInput::Prompt),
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

struct TransferConflictContext<'a> {
    kind: TransferKind,
    from: &'a ValidatedPath,
    to: &'a ValidatedPath,
    source_kind: StorageEntryKind,
    existing_kind: StorageEntryKind,
    same_entry: bool,
}

fn determine_source_kind(
    kind: TransferKind,
    from: &ValidatedPath,
    from_meta: &CapMetadata,
) -> Result<StorageEntryKind, ZeexError> {
    match kind {
        TransferKind::Copy => {
            if from_meta.is_file() {
                Ok(StorageEntryKind::File)
            } else if from_meta.is_dir() {
                Ok(StorageEntryKind::Directory)
            } else {
                Err(ZeexError::InvalidPath {
                    path: from.relative_path().to_owned(),
                    reason: String::from("unsupported filesystem entry type for copy"),
                })
            }
        }
        TransferKind::Move => Ok(kind_from_cap_metadata(from_meta)),
    }
}

enum InternalSingleOutcome {
    Completed(TransferEntryOutcome),
    Conflict(ConflictPrompt),
    Cancelled { restored_in_flight_trash: u64 },
}

impl StorageRoot {
    pub fn copy_entry_with_conflict(
        &self,
        from_relative: &str,
        to_relative: &str,
        resolution: Option<ConflictResolution>,
    ) -> Result<SingleTransferOutcome, ZeexError> {
        let mut queue = ConflictQueue::from_option(resolution);
        let mut buffer = vec![0_u8; TRANSFER_COPY_BUFFER_BYTES];
        match self.execute_single_transfer(
            TransferKind::Copy,
            from_relative,
            to_relative,
            &mut queue,
            &mut buffer,
            None,
        )? {
            InternalSingleOutcome::Completed(entry) => {
                Ok(SingleTransferOutcome::Completed { entry })
            }
            InternalSingleOutcome::Conflict(prompt) => {
                Ok(SingleTransferOutcome::Conflict { prompt })
            }
            InternalSingleOutcome::Cancelled { .. } => Err(ZeexError::Internal {
                detail: String::from("transfer unexpectedly cancelled without handle"),
            }),
        }
    }

    pub fn move_entry_with_conflict(
        &self,
        from_relative: &str,
        to_relative: &str,
        resolution: Option<ConflictResolution>,
    ) -> Result<SingleTransferOutcome, ZeexError> {
        let mut queue = ConflictQueue::from_option(resolution);
        let mut buffer = vec![0_u8; TRANSFER_COPY_BUFFER_BYTES];
        match self.execute_single_transfer(
            TransferKind::Move,
            from_relative,
            to_relative,
            &mut queue,
            &mut buffer,
            None,
        )? {
            InternalSingleOutcome::Completed(entry) => {
                Ok(SingleTransferOutcome::Completed { entry })
            }
            InternalSingleOutcome::Conflict(prompt) => {
                Ok(SingleTransferOutcome::Conflict { prompt })
            }
            InternalSingleOutcome::Cancelled { .. } => Err(ZeexError::Internal {
                detail: String::from("transfer unexpectedly cancelled without handle"),
            }),
        }
    }

    pub fn copy_entries_with_conflicts(
        &self,
        items: &[TransferItem],
        input: ConflictActionInput,
    ) -> Result<BatchTransferOutcome, ZeexError> {
        self.execute_batch_transfer(TransferKind::Copy, items, input)
    }

    pub fn move_entries_with_conflicts(
        &self,
        items: &[TransferItem],
        input: ConflictActionInput,
    ) -> Result<BatchTransferOutcome, ZeexError> {
        self.execute_batch_transfer(TransferKind::Move, items, input)
    }

    pub(crate) fn execute_batch_transfer_cancellable(
        &self,
        operation: ConflictOperation,
        items: &[TransferItem],
        input: ConflictActionInput,
        progress: Option<&ActiveTransferHandle>,
    ) -> Result<BatchTransferExecution, ZeexError> {
        let kind = match operation {
            ConflictOperation::Copy => TransferKind::Copy,
            ConflictOperation::Move => TransferKind::Move,
            ConflictOperation::Restore => {
                return Err(ZeexError::Internal {
                    detail: String::from("restore operation cannot execute as transfer batch"),
                });
            }
        };
        for item in items {
            let _ = self.resolve_non_root(&item.source_relative_path)?;
            let _ = self.resolve_non_root(&item.destination_relative_path)?;
        }

        let mut queue = ConflictQueue::from_input(input);
        let mut completed = Vec::with_capacity(items.len());
        let mut buffer = vec![0_u8; TRANSFER_COPY_BUFFER_BYTES];

        for (index, item) in items.iter().enumerate() {
            if progress.is_some_and(ActiveTransferHandle::is_cancelled) {
                return Ok(BatchTransferExecution::Cancelled {
                    completed,
                    deferred_source_removals: Vec::new(),
                    restored_in_flight_trash: 0,
                });
            }
            if let Some(handle) = progress {
                let item_name = item
                    .source_relative_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&item.source_relative_path);
                handle.set_active_item(Some(item_name.to_owned()));
            }
            match self.execute_single_transfer(
                kind,
                &item.source_relative_path,
                &item.destination_relative_path,
                &mut queue,
                &mut buffer,
                progress,
            )? {
                InternalSingleOutcome::Completed(entry) => completed.push(entry),
                InternalSingleOutcome::Conflict(prompt) => {
                    let remaining = items
                        .get(index..)
                        .map_or_else(Vec::new, <[TransferItem]>::to_vec);
                    return Ok(BatchTransferExecution::PendingConflict {
                        completed,
                        conflict: prompt,
                        remaining,
                        deferred_source_removals: Vec::new(),
                    });
                }
                InternalSingleOutcome::Cancelled {
                    restored_in_flight_trash,
                } => {
                    return Ok(BatchTransferExecution::Cancelled {
                        completed,
                        deferred_source_removals: Vec::new(),
                        restored_in_flight_trash,
                    });
                }
            }
        }

        Ok(BatchTransferExecution::Completed {
            entries: completed,
            applied_to_all_policy: queue.sticky_policy(),
            deferred_source_removals: Vec::new(),
        })
    }

    fn execute_batch_transfer(
        &self,
        kind: TransferKind,
        items: &[TransferItem],
        input: ConflictActionInput,
    ) -> Result<BatchTransferOutcome, ZeexError> {
        match self.execute_batch_transfer_cancellable(
            kind.conflict_operation(),
            items,
            input,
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

    fn execute_single_transfer(
        &self,
        kind: TransferKind,
        from_relative: &str,
        to_relative: &str,
        queue: &mut ConflictQueue,
        buffer: &mut [u8],
        progress: Option<&ActiveTransferHandle>,
    ) -> Result<InternalSingleOutcome, ZeexError> {
        let from = self.resolve_non_root(from_relative)?;
        let to = self.resolve_non_root(to_relative)?;
        let from_segments = parse_non_root_segments(from.relative_path())?;
        let to_segments = parse_non_root_segments(to.relative_path())?;
        if kind == TransferKind::Move {
            self.ensure_writable_existing_entry(&from_segments, from.relative_path(), "move")?;
            self.ensure_writable_target(&to_segments, to.relative_path(), "move")?;
        } else {
            self.ensure_writable_target(&to_segments, to.relative_path(), "copy")?;
        }

        let (from_parent, from_leaf) =
            open_parent_for_segments(self.root_dir(), &from_segments, from.relative_path())?;
        let from_meta = from_parent
            .symlink_metadata(&from_leaf)
            .map_err(|error| map_io_error(from.relative_path(), &error))?;
        if is_symlink_or_reparse_point(&from_meta) {
            return Err(ZeexError::InvalidPath {
                path: from.relative_path().to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }
        let source_kind = determine_source_kind(kind, &from, &from_meta)?;

        let (to_parent, to_leaf) =
            open_parent_for_segments(self.root_dir(), &to_segments, to.relative_path())?;

        match to_parent.symlink_metadata(&to_leaf) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if from_meta.is_dir()
                    && is_segment_path_same_or_descendant(
                        self.root_dir(),
                        &from_segments,
                        &to_segments,
                        to.relative_path(),
                    )?
                {
                    return Err(ZeexError::InvalidPath {
                        path: to.relative_path().to_owned(),
                        reason: kind.self_containment_reason(),
                    });
                }
                match self.execute_direct_transfer(kind, &from, &to, None, None, buffer, progress) {
                    Ok(entry) => Ok(InternalSingleOutcome::Completed(entry)),
                    Err(TransferStepError::Cancelled) => Ok(InternalSingleOutcome::Cancelled {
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
                if kind == TransferKind::Move
                    && is_case_only_same_entry(&from_segments, &to_segments, &from_parent)
                {
                    return match self
                        .execute_direct_transfer(kind, &from, &to, None, None, buffer, progress)
                    {
                        Ok(entry) => Ok(InternalSingleOutcome::Completed(entry)),
                        Err(TransferStepError::Cancelled) => Ok(InternalSingleOutcome::Cancelled {
                            restored_in_flight_trash: 0,
                        }),
                        Err(TransferStepError::Error(error)) => Err(error),
                    };
                }

                let target_within_source = is_segment_path_same_or_descendant(
                    self.root_dir(),
                    &from_segments,
                    &to_segments,
                    to.relative_path(),
                )?;
                let same_entry = from_segments.len() == to_segments.len() && target_within_source;
                if from_meta.is_dir() && !same_entry && target_within_source {
                    return Err(ZeexError::InvalidPath {
                        path: to.relative_path().to_owned(),
                        reason: kind.self_containment_reason(),
                    });
                }

                let context = TransferConflictContext {
                    kind,
                    from: &from,
                    to: &to,
                    source_kind,
                    existing_kind: kind_from_cap_metadata(&existing_meta),
                    same_entry,
                };
                self.resolve_transfer_conflict(&context, queue, buffer, progress)
            }
            Err(error) => Err(map_io_error(to.relative_path(), &error)),
        }
    }

    fn resolve_transfer_conflict(
        &self,
        context: &TransferConflictContext<'_>,
        queue: &mut ConflictQueue,
        buffer: &mut [u8],
        progress: Option<&ActiveTransferHandle>,
    ) -> Result<InternalSingleOutcome, ZeexError> {
        let parent_relative = context.to.parent_relative_path().unwrap_or_default();
        let destination_name = context
            .to
            .file_name()
            .ok_or_else(|| ZeexError::InvalidPath {
                path: context.to.relative_path().to_owned(),
                reason: String::from("destination path does not have an entry name"),
            })?;

        let Some(policy) = queue.next_policy() else {
            let suggested_rename_relative_path = self.generate_non_conflicting_relative_path(
                parent_relative,
                destination_name,
                context.source_kind,
            )?;
            return Ok(InternalSingleOutcome::Conflict(ConflictPrompt {
                operation: context.kind.conflict_operation(),
                source_relative_path: context.from.relative_path().to_owned(),
                destination_relative_path: context.to.relative_path().to_owned(),
                source_kind: context.source_kind,
                existing_kind: context.existing_kind,
                suggested_rename_relative_path,
                trash_item_id: None,
            }));
        };

        match policy {
            ConflictPolicy::Skip => {
                if let Some(handle) = progress {
                    handle.add_completed_entries(1);
                }
                Ok(InternalSingleOutcome::Completed(
                    TransferEntryOutcome::Skipped {
                        source_relative_path: context.from.relative_path().to_owned(),
                        destination_relative_path: context.to.relative_path().to_owned(),
                    },
                ))
            }
            ConflictPolicy::Overwrite => {
                if context.same_entry {
                    return Err(ZeexError::InvalidPath {
                        path: context.to.relative_path().to_owned(),
                        reason: String::from("cannot overwrite an entry with itself"),
                    });
                }
                let replaced = self.move_to_trash(
                    context.to.relative_path(),
                    context.kind.overwrite_trash_reason(),
                )?;
                match self.execute_direct_transfer(
                    context.kind,
                    context.from,
                    context.to,
                    Some(ConflictPolicy::Overwrite),
                    Some(replaced.id.clone()),
                    buffer,
                    progress,
                ) {
                    Ok(entry) => Ok(InternalSingleOutcome::Completed(entry)),
                    Err(TransferStepError::Cancelled) => {
                        let restored = u64::from(self.rollback_trashed_entry(&replaced).is_ok());
                        Ok(InternalSingleOutcome::Cancelled {
                            restored_in_flight_trash: restored,
                        })
                    }
                    Err(TransferStepError::Error(transfer_error)) => {
                        let _ = self.rollback_trashed_entry(&replaced);
                        Err(transfer_error)
                    }
                }
            }
            ConflictPolicy::Rename => {
                let renamed_relative = self.generate_non_conflicting_relative_path(
                    parent_relative,
                    destination_name,
                    context.source_kind,
                )?;
                let renamed_to = self.resolve_non_root(&renamed_relative)?;
                match self.execute_direct_transfer(
                    context.kind,
                    context.from,
                    &renamed_to,
                    Some(ConflictPolicy::Rename),
                    None,
                    buffer,
                    progress,
                ) {
                    Ok(entry) => Ok(InternalSingleOutcome::Completed(entry)),
                    Err(TransferStepError::Cancelled) => Ok(InternalSingleOutcome::Cancelled {
                        restored_in_flight_trash: 0,
                    }),
                    Err(TransferStepError::Error(error)) => Err(error),
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_direct_transfer(
        &self,
        kind: TransferKind,
        from: &ValidatedPath,
        to: &ValidatedPath,
        applied_policy: Option<ConflictPolicy>,
        overwritten_trash_item_id: Option<TrashItemId>,
        buffer: &mut [u8],
        progress: Option<&ActiveTransferHandle>,
    ) -> Result<TransferEntryOutcome, TransferStepError> {
        match kind {
            TransferKind::Copy => {
                let report = self.copy_validated_entry_cancellable(
                    from,
                    to,
                    buffer,
                    TransferDurability::BestEffortCopy,
                    progress,
                )?;
                Ok(TransferEntryOutcome::Copied {
                    report,
                    applied_policy,
                    overwritten_trash_item_id,
                })
            }
            TransferKind::Move => {
                let report = self.move_entry(from.relative_path(), to.relative_path())?;
                if let Some(handle) = progress {
                    handle.add_bytes_copied(report.bytes_moved);
                    handle.add_completed_entries(report.files_moved.max(1));
                }
                Ok(TransferEntryOutcome::Moved {
                    report,
                    applied_policy,
                    overwritten_trash_item_id,
                })
            }
        }
    }
}
