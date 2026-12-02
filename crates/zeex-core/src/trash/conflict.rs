use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::Path;

use crate::contracts::{ConflictPolicy, ConflictResolution, StorageEntryKind, ZeexError};
use crate::fs::atomic::ensure_parent_directory;
use crate::fs::error::map_io_error;
use crate::fs::metadata::kind_from_metadata;
use crate::fs::operations::{is_case_only_same_entry_rename, is_directory_target_inside_source};
use crate::fs::path::{StorageRoot, ValidatedPath};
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

fn is_same_entry(
    from: &ValidatedPath,
    to: &ValidatedPath,
    from_symlink_meta: &fs::Metadata,
    existing_meta: &fs::Metadata,
    from_canonical: &Path,
) -> bool {
    let from_is_symlink = from_symlink_meta.file_type().is_symlink();
    let to_is_symlink = existing_meta.file_type().is_symlink();
    if from_is_symlink || to_is_symlink {
        return from_is_symlink && to_is_symlink && from.resolved_path() == to.resolved_path();
    }
    fs::canonicalize(to.resolved_path()).is_ok_and(|to_canonical| to_canonical == from_canonical)
}

fn determine_source_kind(
    kind: TransferKind,
    from: &ValidatedPath,
    from_symlink_meta: &fs::Metadata,
    from_target_meta: &fs::Metadata,
) -> Result<StorageEntryKind, ZeexError> {
    match kind {
        TransferKind::Copy => {
            if from_target_meta.is_file() {
                Ok(StorageEntryKind::File)
            } else if from_target_meta.is_dir() {
                Ok(StorageEntryKind::Directory)
            } else {
                Err(ZeexError::InvalidPath {
                    path: from.relative_path().to_owned(),
                    reason: String::from("unsupported filesystem entry type for copy"),
                })
            }
        }
        TransferKind::Move => Ok(kind_from_metadata(from_symlink_meta)),
    }
}

impl StorageRoot {
    pub fn copy_entry_with_conflict(
        &self,
        from_relative: &str,
        to_relative: &str,
        resolution: Option<ConflictResolution>,
    ) -> Result<SingleTransferOutcome, ZeexError> {
        let mut queue = ConflictQueue::from_option(resolution);
        self.execute_single_transfer(TransferKind::Copy, from_relative, to_relative, &mut queue)
    }

    pub fn move_entry_with_conflict(
        &self,
        from_relative: &str,
        to_relative: &str,
        resolution: Option<ConflictResolution>,
    ) -> Result<SingleTransferOutcome, ZeexError> {
        let mut queue = ConflictQueue::from_option(resolution);
        self.execute_single_transfer(TransferKind::Move, from_relative, to_relative, &mut queue)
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

    fn execute_batch_transfer(
        &self,
        kind: TransferKind,
        items: &[TransferItem],
        input: ConflictActionInput,
    ) -> Result<BatchTransferOutcome, ZeexError> {
        for item in items {
            let _ = self.resolve_non_root(&item.source_relative_path)?;
            let _ = self.resolve_non_root(&item.destination_relative_path)?;
        }

        let mut queue = ConflictQueue::from_input(input);
        let mut completed = Vec::with_capacity(items.len());

        for (index, item) in items.iter().enumerate() {
            match self.execute_single_transfer(
                kind,
                &item.source_relative_path,
                &item.destination_relative_path,
                &mut queue,
            )? {
                SingleTransferOutcome::Completed { entry } => completed.push(entry),
                SingleTransferOutcome::Conflict { prompt } => {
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

    fn execute_single_transfer(
        &self,
        kind: TransferKind,
        from_relative: &str,
        to_relative: &str,
        queue: &mut ConflictQueue,
    ) -> Result<SingleTransferOutcome, ZeexError> {
        let from = self.resolve_non_root(from_relative)?;
        let to = self.resolve_non_root(to_relative)?;

        let from_symlink_meta = fs::symlink_metadata(from.resolved_path())
            .map_err(|error| map_io_error(from.relative_path(), &error))?;
        let from_canonical =
            self.canonicalize_within_root(from.resolved_path(), from.relative_path())?;
        let from_target_meta = fs::metadata(&from_canonical)
            .map_err(|error| map_io_error(from.relative_path(), &error))?;
        let source_kind =
            determine_source_kind(kind, &from, &from_symlink_meta, &from_target_meta)?;

        let _ = ensure_parent_directory(&to)?;

        match fs::symlink_metadata(to.resolved_path()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if from_target_meta.is_dir()
                    && is_directory_target_inside_source(&from_canonical, &to)
                {
                    return Err(ZeexError::InvalidPath {
                        path: to.relative_path().to_owned(),
                        reason: kind.self_containment_reason(),
                    });
                }
                let entry = self.execute_direct_transfer(
                    kind,
                    from.relative_path(),
                    to.relative_path(),
                    None,
                    None,
                )?;
                Ok(SingleTransferOutcome::Completed { entry })
            }
            Ok(existing_meta) => {
                if kind == TransferKind::Move
                    && is_case_only_same_entry_rename(&from, &to, &from_canonical)
                {
                    let entry = self.execute_direct_transfer(
                        kind,
                        from.relative_path(),
                        to.relative_path(),
                        None,
                        None,
                    )?;
                    return Ok(SingleTransferOutcome::Completed { entry });
                }

                let same_entry = is_same_entry(
                    &from,
                    &to,
                    &from_symlink_meta,
                    &existing_meta,
                    &from_canonical,
                );
                if from_target_meta.is_dir()
                    && !same_entry
                    && is_directory_target_inside_source(&from_canonical, &to)
                {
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
                    existing_kind: kind_from_metadata(&existing_meta),
                    same_entry,
                };
                self.resolve_transfer_conflict(&context, queue)
            }
            Err(error) => Err(map_io_error(to.relative_path(), &error)),
        }
    }

    fn resolve_transfer_conflict(
        &self,
        context: &TransferConflictContext<'_>,
        queue: &mut ConflictQueue,
    ) -> Result<SingleTransferOutcome, ZeexError> {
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
            return Ok(SingleTransferOutcome::Conflict {
                prompt: ConflictPrompt {
                    operation: context.kind.conflict_operation(),
                    source_relative_path: context.from.relative_path().to_owned(),
                    destination_relative_path: context.to.relative_path().to_owned(),
                    source_kind: context.source_kind,
                    existing_kind: context.existing_kind,
                    suggested_rename_relative_path,
                    trash_item_id: None,
                },
            });
        };

        match policy {
            ConflictPolicy::Skip => Ok(SingleTransferOutcome::Completed {
                entry: TransferEntryOutcome::Skipped {
                    source_relative_path: context.from.relative_path().to_owned(),
                    destination_relative_path: context.to.relative_path().to_owned(),
                },
            }),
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
                    context.from.relative_path(),
                    context.to.relative_path(),
                    Some(ConflictPolicy::Overwrite),
                    Some(replaced.id.clone()),
                ) {
                    Ok(entry) => Ok(SingleTransferOutcome::Completed { entry }),
                    Err(transfer_error) => {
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
                let entry = self.execute_direct_transfer(
                    context.kind,
                    context.from.relative_path(),
                    &renamed_relative,
                    Some(ConflictPolicy::Rename),
                    None,
                )?;
                Ok(SingleTransferOutcome::Completed { entry })
            }
        }
    }

    fn execute_direct_transfer(
        &self,
        kind: TransferKind,
        from_relative: &str,
        to_relative: &str,
        applied_policy: Option<ConflictPolicy>,
        overwritten_trash_item_id: Option<TrashItemId>,
    ) -> Result<TransferEntryOutcome, ZeexError> {
        match kind {
            TransferKind::Copy => {
                let report = self.copy_entry(from_relative, to_relative)?;
                Ok(TransferEntryOutcome::Copied {
                    report,
                    applied_policy,
                    overwritten_trash_item_id,
                })
            }
            TransferKind::Move => {
                let report = self.move_entry(from_relative, to_relative)?;
                Ok(TransferEntryOutcome::Moved {
                    report,
                    applied_policy,
                    overwritten_trash_item_id,
                })
            }
        }
    }
}
