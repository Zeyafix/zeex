use crate::contracts::{ConflictPolicy, ConflictResolution, CoreEvent, SessionId, ZeexError};
use crate::fs::cross_volume::{
    execute_cross_volume_batch_cancellable, remove_cross_volume_move_sources,
};
use crate::fs::{StorageRoot, VolumeId};
use crate::runtime::pending::{PendingConflict, PendingConflictKind, PendingTransferBatch};
use crate::runtime::{
    CoreRuntime, collect_parent_directories, collect_transfer_mutation_paths,
    collect_transfer_mutation_paths_by_side, count_as_u64, join_relative_path,
    validate_existing_directory,
};
use crate::session::{ClipboardMode, FsChangeKind, SessionClipboard};
use crate::transfer::{
    ActiveTransferHandle, BatchTransferExecution, RollbackReport, TransferProgress, TransferSource,
    TransferStatus, TransferStepError, rollback_transfer_entries, scan_transfer_totals,
};
use crate::trash::{
    ConflictActionInput, ConflictOperation, ConflictPrompt, TransferEntryOutcome, TransferItem,
};

#[derive(Debug, Clone)]
pub(super) struct TransferBatchContext {
    pub(super) session_id: SessionId,
    pub(super) operation: ConflictOperation,
    pub(super) source_volume_id: VolumeId,
    pub(super) destination_volume_id: VolumeId,
    pub(super) clear_clipboard_on_complete: bool,
}

#[derive(Debug)]
pub struct TransferJob {
    context: TransferBatchContext,
    source_root: StorageRoot,
    dest_root: StorageRoot,
    items: Vec<TransferItem>,
    input: ConflictActionInput,
    prior_completed: Vec<TransferEntryOutcome>,
    prior_deferred_source_removals: Vec<String>,
    rollback_conflict: Option<(String, PendingConflict)>,
    handle: ActiveTransferHandle,
}

#[derive(Debug)]
enum TransferRunResult {
    Completed {
        entries: Vec<TransferEntryOutcome>,
        applied_to_all_policy: Option<ConflictPolicy>,
    },
    PendingConflict {
        completed: Vec<TransferEntryOutcome>,
        conflict: ConflictPrompt,
        remaining: Vec<TransferItem>,
        deferred_source_removals: Vec<String>,
    },
    Cancelled {
        rollback: RollbackReport,
        restored_in_flight_trash: u64,
        restored_clipboard_sources: Vec<String>,
    },
    Failed(ZeexError),
}

#[derive(Debug)]
pub struct TransferJobOutcome {
    context: TransferBatchContext,
    prior_completed: Vec<TransferEntryOutcome>,
    rollback_conflict: Option<(String, PendingConflict)>,
    handle: ActiveTransferHandle,
    result: TransferRunResult,
}

fn summarize_completed_progress(entries: &[TransferEntryOutcome]) -> (u64, u64) {
    let mut bytes: u64 = 0;
    let mut count: u64 = 0;
    for entry in entries {
        match entry {
            TransferEntryOutcome::Copied { report, .. } => {
                bytes = bytes.saturating_add(report.bytes_copied);
                count = count.saturating_add(report.files_copied.max(1));
            }
            TransferEntryOutcome::Moved { report, .. } => {
                bytes = bytes.saturating_add(report.bytes_moved);
                count = count.saturating_add(report.files_moved.max(1));
            }
            TransferEntryOutcome::Skipped { .. } => {
                count = count.saturating_add(1);
            }
        }
    }
    (bytes, count)
}

fn collect_all_sources_for_clipboard_restore(
    prior_completed: &[TransferEntryOutcome],
    items: &[TransferItem],
) -> Vec<String> {
    let mut sources = Vec::with_capacity(prior_completed.len() + items.len());
    for entry in prior_completed {
        match entry {
            TransferEntryOutcome::Copied { report, .. } => {
                sources.push(report.source_relative_path.clone());
            }
            TransferEntryOutcome::Moved { report, .. } => {
                sources.push(report.source_relative_path.clone());
            }
            TransferEntryOutcome::Skipped {
                source_relative_path,
                ..
            } => {
                sources.push(source_relative_path.clone());
            }
        }
    }
    for item in items {
        sources.push(item.source_relative_path.clone());
    }
    sources
}

impl TransferJob {
    #[must_use]
    pub fn handle(&self) -> ActiveTransferHandle {
        self.handle.clone()
    }

    #[must_use]
    pub fn initial_progress(&self) -> TransferProgress {
        self.handle.snapshot().0
    }

    fn execute_batch(&self, same_volume: bool) -> Result<BatchTransferExecution, ZeexError> {
        if same_volume {
            self.dest_root.execute_batch_transfer_cancellable(
                self.context.operation,
                &self.items,
                self.input.clone(),
                Some(&self.handle),
            )
        } else {
            let defer_source_removal = self.context.operation == ConflictOperation::Move;
            execute_cross_volume_batch_cancellable(
                &self.source_root,
                &self.dest_root,
                self.context.operation,
                &self.items,
                self.input.clone(),
                defer_source_removal,
                Some(&self.handle),
            )
        }
    }

    fn finish_failed(self, error: ZeexError) -> TransferJobOutcome {
        TransferJobOutcome {
            context: self.context,
            prior_completed: self.prior_completed,
            rollback_conflict: self.rollback_conflict,
            handle: self.handle,
            result: TransferRunResult::Failed(error),
        }
    }

    #[must_use]
    pub fn run(self) -> TransferJobOutcome {
        let same_volume = self.context.source_volume_id == self.context.destination_volume_id;
        let (prior_bytes, prior_entries) = summarize_completed_progress(&self.prior_completed);
        self.handle.set_status(TransferStatus::Scanning);

        let scan = match scan_transfer_totals(&self.source_root, &self.items, Some(&self.handle)) {
            Ok(summary) => summary,
            Err(TransferStepError::Cancelled) => {
                return self.finish_cancelled(same_volume, Vec::new(), Vec::new(), 0);
            }
            Err(TransferStepError::Error(error)) => return self.finish_failed(error),
        };

        self.handle.set_initial_progress(
            prior_bytes,
            prior_bytes.saturating_add(scan.total_bytes),
            prior_entries,
            prior_entries.saturating_add(scan.total_entries),
        );
        self.handle.set_status(TransferStatus::Running);

        match self.execute_batch(same_volume) {
            Ok(BatchTransferExecution::Completed {
                entries,
                applied_to_all_policy,
                deferred_source_removals,
            }) => {
                if self.handle.is_cancelled() {
                    return self.finish_cancelled(
                        same_volume,
                        entries,
                        deferred_source_removals,
                        0,
                    );
                }
                if !same_volume && self.context.operation == ConflictOperation::Move {
                    let mut all_sources = self.prior_deferred_source_removals.clone();
                    all_sources.extend(deferred_source_removals);
                    if let Err(error) =
                        remove_cross_volume_move_sources(&self.source_root, &all_sources)
                    {
                        return self.finish_failed(error);
                    }
                }
                TransferJobOutcome {
                    context: self.context,
                    prior_completed: self.prior_completed,
                    rollback_conflict: self.rollback_conflict,
                    handle: self.handle,
                    result: TransferRunResult::Completed {
                        entries,
                        applied_to_all_policy,
                    },
                }
            }
            Ok(BatchTransferExecution::PendingConflict {
                completed,
                conflict,
                remaining,
                deferred_source_removals,
            }) => {
                if self.handle.is_cancelled() {
                    return self.finish_cancelled(
                        same_volume,
                        completed,
                        deferred_source_removals,
                        0,
                    );
                }
                let mut all_deferred = self.prior_deferred_source_removals;
                all_deferred.extend(deferred_source_removals);
                TransferJobOutcome {
                    context: self.context,
                    prior_completed: self.prior_completed,
                    rollback_conflict: self.rollback_conflict,
                    handle: self.handle,
                    result: TransferRunResult::PendingConflict {
                        completed,
                        conflict,
                        remaining,
                        deferred_source_removals: all_deferred,
                    },
                }
            }
            Ok(BatchTransferExecution::Cancelled {
                completed,
                deferred_source_removals,
                restored_in_flight_trash,
            }) => self.finish_cancelled(
                same_volume,
                completed,
                deferred_source_removals,
                restored_in_flight_trash,
            ),
            Err(error) => self.finish_failed(error),
        }
    }

    fn finish_cancelled(
        self,
        same_volume: bool,
        completed: Vec<TransferEntryOutcome>,
        deferred_source_removals: Vec<String>,
        restored_in_flight_trash: u64,
    ) -> TransferJobOutcome {
        self.handle.set_status(TransferStatus::Cancelling);
        self.handle.set_active_item(None);

        let restored_clipboard_sources = if self.context.clear_clipboard_on_complete {
            collect_all_sources_for_clipboard_restore(&self.prior_completed, &self.items)
        } else {
            Vec::new()
        };

        let mut all_completed = self.prior_completed;
        all_completed.extend(completed);
        let mut all_deferred = self.prior_deferred_source_removals;
        all_deferred.extend(deferred_source_removals);

        let rollback = rollback_transfer_entries(
            &self.source_root,
            &self.dest_root,
            same_volume,
            &all_completed,
            &all_deferred,
        );

        TransferJobOutcome {
            context: self.context,
            prior_completed: Vec::new(),
            rollback_conflict: None,
            handle: self.handle,
            result: TransferRunResult::Cancelled {
                rollback,
                restored_in_flight_trash,
                restored_clipboard_sources,
            },
        }
    }
}

impl CoreRuntime {
    pub fn begin_transfer_job(
        &mut self,
        session_id: SessionId,
        source: TransferSource,
        destination_dir: &str,
        conflict_resolution: Option<ConflictResolution>,
    ) -> Result<TransferJob, ZeexError> {
        self.ensure_session(&session_id)?;
        match source {
            TransferSource::Clipboard => {
                let clipboard = self
                    .sessions
                    .clipboard(&session_id)?
                    .filter(|clip| !clip.is_empty())
                    .ok_or_else(|| ZeexError::NotFound {
                        path: String::from("clipboard"),
                    })?;
                let source_volume_id =
                    clipboard.effective_volume_id(self.sessions.volumes().primary_id());
                let destination_volume_id = self.sessions.active_volume_id(&session_id)?;
                let (operation, clear_clipboard_on_complete) = match clipboard.mode {
                    ClipboardMode::Copy => (ConflictOperation::Copy, false),
                    ClipboardMode::Cut => (ConflictOperation::Move, true),
                };
                let context = TransferBatchContext {
                    session_id,
                    operation,
                    source_volume_id,
                    destination_volume_id,
                    clear_clipboard_on_complete,
                };
                self.prepare_transfer_job_in_context(
                    context,
                    &clipboard.entries,
                    destination_dir,
                    conflict_resolution,
                )
            }
            TransferSource::CopyEntries { sources } => {
                let volume_id = self.sessions.active_volume_id(&session_id)?;
                let context = TransferBatchContext {
                    session_id,
                    operation: ConflictOperation::Copy,
                    source_volume_id: volume_id.clone(),
                    destination_volume_id: volume_id,
                    clear_clipboard_on_complete: false,
                };
                self.prepare_transfer_job_in_context(
                    context,
                    &sources,
                    destination_dir,
                    conflict_resolution,
                )
            }
            TransferSource::MoveEntries { sources } => {
                let volume_id = self.sessions.active_volume_id(&session_id)?;
                let context = TransferBatchContext {
                    session_id,
                    operation: ConflictOperation::Move,
                    source_volume_id: volume_id.clone(),
                    destination_volume_id: volume_id,
                    clear_clipboard_on_complete: false,
                };
                self.prepare_transfer_job_in_context(
                    context,
                    &sources,
                    destination_dir,
                    conflict_resolution,
                )
            }
            TransferSource::ResumeConflict {
                conflict_id,
                resolution,
            } => self.prepare_resume_conflict_transfer_job(session_id, &conflict_id, resolution),
        }
    }

    fn prepare_transfer_job_in_context(
        &self,
        context: TransferBatchContext,
        sources: &[String],
        destination_dir: &str,
        conflict_resolution: Option<ConflictResolution>,
    ) -> Result<TransferJob, ZeexError> {
        let source_root = self
            .sessions
            .root_for_volume(&context.source_volume_id)?
            .clone();
        let dest_root = self
            .sessions
            .root_for_volume(&context.destination_volume_id)?
            .clone();
        let validated_dest_dir = validate_existing_directory(&dest_root, destination_dir)?;
        if dest_root.is_path_read_only(&validated_dest_dir) {
            return Err(ZeexError::ReadOnlyPath {
                path: validated_dest_dir,
                reason: String::from("cannot write into read-only folder"),
            });
        }
        let mut items = Vec::with_capacity(sources.len());
        for source in sources {
            let validated_source = source_root.resolve_non_root(source)?;
            let entry_name =
                validated_source
                    .file_name()
                    .ok_or_else(|| ZeexError::InvalidPath {
                        path: source.clone(),
                        reason: String::from("source path does not have an entry name"),
                    })?;
            let dest_relative = join_relative_path(&validated_dest_dir, entry_name);
            items.push(TransferItem::new(
                validated_source.relative_path().to_owned(),
                dest_relative,
            ));
        }

        let input = match conflict_resolution {
            Some(resolution) => ConflictActionInput::Single(resolution),
            None => ConflictActionInput::Prompt,
        };
        let handle = self
            .active_transfers
            .register(context.session_id.clone(), context.operation)?;
        Ok(TransferJob {
            context,
            source_root,
            dest_root,
            items,
            input,
            prior_completed: Vec::new(),
            prior_deferred_source_removals: Vec::new(),
            rollback_conflict: None,
            handle,
        })
    }

    fn prepare_resume_conflict_transfer_job(
        &mut self,
        session_id: SessionId,
        conflict_id: &str,
        resolution: ConflictResolution,
    ) -> Result<TransferJob, ZeexError> {
        let pending = self.take_owned_pending_conflict(&session_id, conflict_id)?;
        let rollback_copy = pending.clone();
        let PendingConflictKind::Transfer(batch) = pending.kind else {
            self.pending_conflicts
                .insert(conflict_id.to_owned(), rollback_copy);
            return Err(ZeexError::Internal {
                detail: String::from("conflict does not belong to a transfer batch"),
            });
        };

        let source_volume_id = self
            .sessions
            .volumes()
            .resolve_volume_id(batch.source_volume_id.as_ref());
        let destination_volume_id = self
            .sessions
            .volumes()
            .resolve_volume_id(batch.destination_volume_id.as_ref());
        let source_root = match self.sessions.root_for_volume(&source_volume_id) {
            Ok(root) => root.clone(),
            Err(error) => {
                self.pending_conflicts
                    .insert(conflict_id.to_owned(), rollback_copy);
                return Err(error);
            }
        };
        let dest_root = match self.sessions.root_for_volume(&destination_volume_id) {
            Ok(root) => root.clone(),
            Err(error) => {
                self.pending_conflicts
                    .insert(conflict_id.to_owned(), rollback_copy);
                return Err(error);
            }
        };
        let handle = match self
            .active_transfers
            .register(session_id.clone(), batch.operation)
        {
            Ok(handle) => handle,
            Err(error) => {
                self.pending_conflicts
                    .insert(conflict_id.to_owned(), rollback_copy);
                return Err(error);
            }
        };

        let context = TransferBatchContext {
            session_id,
            operation: batch.operation,
            source_volume_id,
            destination_volume_id,
            clear_clipboard_on_complete: batch.clear_clipboard_on_complete,
        };
        Ok(TransferJob {
            context,
            source_root,
            dest_root,
            items: batch.remaining,
            input: ConflictActionInput::Single(resolution),
            prior_completed: batch.completed,
            prior_deferred_source_removals: batch.deferred_source_removals,
            rollback_conflict: Some((conflict_id.to_owned(), rollback_copy)),
            handle,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_pending_transfer_conflict(
        &mut self,
        context: TransferBatchContext,
        mut prior_completed: Vec<TransferEntryOutcome>,
        completed: Vec<TransferEntryOutcome>,
        conflict: ConflictPrompt,
        remaining: Vec<TransferItem>,
        deferred_source_removals: Vec<String>,
        handle: &ActiveTransferHandle,
        transfer_id: &str,
    ) -> CoreEvent {
        self.publish_transfer_effects(&context, &completed);
        if context.clear_clipboard_on_complete {
            let remaining_sources: Vec<String> = remaining
                .iter()
                .map(|item| item.source_relative_path.clone())
                .collect();
            let clip_volume = self
                .sessions
                .volumes()
                .persisted_volume_id(&context.source_volume_id);
            let next_clipboard = if remaining_sources.is_empty() {
                None
            } else {
                Some(SessionClipboard {
                    mode: ClipboardMode::Cut,
                    volume_id: clip_volume,
                    entries: remaining_sources,
                })
            };
            let _ = self
                .sessions
                .replace_clipboard_raw(&context.session_id, next_clipboard);
        }
        prior_completed.extend(completed);
        let completed_count = count_as_u64(prior_completed.len());
        let remaining_items = count_as_u64(remaining.len());
        let conflict_id = self.allocate_conflict_id();
        let persisted_src = self
            .sessions
            .volumes()
            .persisted_volume_id(&context.source_volume_id);
        let persisted_dst = self
            .sessions
            .volumes()
            .persisted_volume_id(&context.destination_volume_id);
        self.pending_conflicts.insert(
            conflict_id.clone(),
            PendingConflict {
                session_id: context.session_id.clone(),
                kind: PendingConflictKind::Transfer(PendingTransferBatch {
                    operation: context.operation,
                    clear_clipboard_on_complete: context.clear_clipboard_on_complete,
                    source_volume_id: persisted_src,
                    destination_volume_id: persisted_dst,
                    completed: prior_completed,
                    remaining,
                    deferred_source_removals,
                }),
            },
        );
        let event = CoreEvent::ConflictRequired {
            session_id: context.session_id,
            conflict_id,
            prompt: conflict,
            completed_count,
            remaining_items,
        };
        handle.finish(TransferStatus::PausedForConflict, event.clone());
        self.active_transfers.mark_finished(transfer_id);
        event
    }

    fn finish_cancelled_transfer_job(
        &mut self,
        context: TransferBatchContext,
        rollback: RollbackReport,
        restored_in_flight_trash: u64,
        restored_clipboard_sources: Vec<String>,
        handle: &ActiveTransferHandle,
        transfer_id: &str,
    ) -> CoreEvent {
        if !rollback.destination_paths.is_empty() {
            let parents = collect_parent_directories(&rollback.destination_paths);
            self.invalidate_image_cache_for_paths_in_volume(
                &context.destination_volume_id,
                &rollback.destination_paths,
            );
            self.sessions.publish_fs_change_in_volume(
                &context.session_id,
                &context.destination_volume_id,
                FsChangeKind::Modified,
                rollback.destination_paths,
                parents,
            );
        }
        if !rollback.source_paths.is_empty() {
            let parents = collect_parent_directories(&rollback.source_paths);
            self.invalidate_image_cache_for_paths_in_volume(
                &context.source_volume_id,
                &rollback.source_paths,
            );
            self.sessions.publish_fs_change_in_volume(
                &context.session_id,
                &context.source_volume_id,
                FsChangeKind::Moved,
                rollback.source_paths,
                parents,
            );
        }
        if context.clear_clipboard_on_complete && !restored_clipboard_sources.is_empty() {
            let clip_volume = self
                .sessions
                .volumes()
                .persisted_volume_id(&context.source_volume_id);
            let _ = self.sessions.replace_clipboard_raw(
                &context.session_id,
                Some(SessionClipboard {
                    mode: ClipboardMode::Cut,
                    volume_id: clip_volume,
                    entries: restored_clipboard_sources,
                }),
            );
        }
        let event = CoreEvent::TransferCancelled {
            session_id: context.session_id,
            transfer_id: transfer_id.to_owned(),
            operation: context.operation,
            rolled_back_entries: rollback.rolled_back_entries,
            restored_trash_entries: rollback
                .restored_trash_entries
                .saturating_add(restored_in_flight_trash),
        };
        handle.finish(TransferStatus::Cancelled, event.clone());
        self.active_transfers.mark_finished(transfer_id);
        event
    }

    pub fn finish_transfer_job(
        &mut self,
        outcome: TransferJobOutcome,
    ) -> Result<CoreEvent, ZeexError> {
        let TransferJobOutcome {
            context,
            mut prior_completed,
            rollback_conflict,
            handle,
            result,
        } = outcome;
        let transfer_id = handle.transfer_id().to_owned();

        let final_result = match result {
            TransferRunResult::Completed {
                entries,
                applied_to_all_policy,
            } => {
                self.publish_transfer_effects(&context, &entries);
                if context.clear_clipboard_on_complete {
                    let _ = self.sessions.clear_clipboard(&context.session_id);
                }
                prior_completed.extend(entries);
                let event = CoreEvent::TransferCompleted {
                    session_id: context.session_id,
                    operation: context.operation,
                    entries: prior_completed,
                    applied_to_all_policy,
                };
                handle.finish(TransferStatus::Completed, event.clone());
                self.active_transfers.mark_finished(&transfer_id);
                Ok(event)
            }
            TransferRunResult::PendingConflict {
                completed,
                conflict,
                remaining,
                deferred_source_removals,
            } => Ok(self.finish_pending_transfer_conflict(
                context,
                prior_completed,
                completed,
                conflict,
                remaining,
                deferred_source_removals,
                &handle,
                &transfer_id,
            )),
            TransferRunResult::Cancelled {
                rollback,
                restored_in_flight_trash,
                restored_clipboard_sources,
            } => Ok(self.finish_cancelled_transfer_job(
                context,
                rollback,
                restored_in_flight_trash,
                restored_clipboard_sources,
                &handle,
                &transfer_id,
            )),
            TransferRunResult::Failed(error) => {
                if let Some((conflict_id, pending)) = rollback_conflict {
                    self.pending_conflicts.insert(conflict_id, pending);
                }
                handle.finish(
                    TransferStatus::Failed,
                    CoreEvent::CommandFailed {
                        session_id: Some(context.session_id),
                        error: error.clone(),
                    },
                );
                self.active_transfers.mark_finished(&transfer_id);
                Err(error)
            }
        };

        if self.has_state_dir() && final_result.is_ok() {
            let _ = self.persist_if_configured();
        }
        final_result
    }

    pub(super) fn handle_start_transfer(
        &mut self,
        session_id: SessionId,
        source: TransferSource,
        destination_dir: &str,
        conflict_resolution: Option<ConflictResolution>,
    ) -> Result<CoreEvent, ZeexError> {
        let job = self.begin_transfer_job(
            session_id.clone(),
            source,
            destination_dir,
            conflict_resolution,
        )?;
        let handle = job.handle();
        let outcome = job.run();
        let _ = self.finish_transfer_job(outcome);
        let (progress, _) = handle.snapshot();
        Ok(CoreEvent::TransferStarted {
            session_id,
            progress,
        })
    }

    pub(super) fn handle_get_transfer_progress(
        &mut self,
        session_id: SessionId,
        transfer_id: Option<&str>,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let (progress, result) = self.active_transfers.query(&session_id, transfer_id)?;
        Ok(CoreEvent::TransferProgressReported {
            session_id,
            progress,
            result: result.map(Box::new),
        })
    }

    pub(super) fn handle_cancel_transfer(
        &mut self,
        session_id: SessionId,
        transfer_id: Option<&str>,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let (resolved_id, cancelled) = self
            .active_transfers
            .request_cancel(&session_id, transfer_id)?;
        Ok(CoreEvent::TransferCancelRequested {
            session_id,
            transfer_id: resolved_id,
            cancelled,
        })
    }

    pub(super) fn handle_paste_clipboard(
        &mut self,
        session_id: SessionId,
        destination_dir: &str,
        conflict_resolution: Option<ConflictResolution>,
    ) -> Result<CoreEvent, ZeexError> {
        let job = self.begin_transfer_job(
            session_id,
            TransferSource::Clipboard,
            destination_dir,
            conflict_resolution,
        )?;
        let outcome = job.run();
        self.finish_transfer_job(outcome)
    }

    pub(super) fn handle_transfer_entries(
        &mut self,
        session_id: SessionId,
        operation: ConflictOperation,
        sources: &[String],
        destination_dir: &str,
        conflict_resolution: Option<ConflictResolution>,
    ) -> Result<CoreEvent, ZeexError> {
        let source = match operation {
            ConflictOperation::Copy => TransferSource::CopyEntries {
                sources: sources.to_vec(),
            },
            ConflictOperation::Move => TransferSource::MoveEntries {
                sources: sources.to_vec(),
            },
            ConflictOperation::Restore => {
                return Err(ZeexError::Internal {
                    detail: String::from("restore operation cannot execute as a transfer batch"),
                });
            }
        };
        let job =
            self.begin_transfer_job(session_id, source, destination_dir, conflict_resolution)?;
        let outcome = job.run();
        self.finish_transfer_job(outcome)
    }

    pub(super) fn is_pending_transfer_conflict(
        &self,
        session_id: &SessionId,
        conflict_id: &str,
    ) -> bool {
        self.pending_conflicts
            .get(conflict_id)
            .is_some_and(|pending| {
                pending.session_id == *session_id
                    && matches!(pending.kind, PendingConflictKind::Transfer(_))
            })
    }

    pub(super) fn finalize_deferred_sources_on_conflict_cancel(
        &self,
        batch: &PendingTransferBatch,
    ) {
        if batch.deferred_source_removals.is_empty() {
            return;
        }
        let source_volume_id = self
            .sessions
            .volumes()
            .resolve_volume_id(batch.source_volume_id.as_ref());
        if let Ok(source_root) = self.sessions.root_for_volume(&source_volume_id) {
            let _ = remove_cross_volume_move_sources(source_root, &batch.deferred_source_removals);
        }
    }

    fn publish_transfer_effects(
        &mut self,
        context: &TransferBatchContext,
        entries: &[TransferEntryOutcome],
    ) {
        let change_kind = match context.operation {
            ConflictOperation::Copy => FsChangeKind::Copied,
            ConflictOperation::Move => FsChangeKind::Moved,
            ConflictOperation::Restore => FsChangeKind::RestoredFromTrash,
        };
        if context.source_volume_id == context.destination_volume_id {
            let (affected_paths, parent_dirs) = collect_transfer_mutation_paths(entries);
            self.invalidate_image_cache_for_paths_in_volume(
                &context.destination_volume_id,
                &affected_paths,
            );
            self.sessions.publish_fs_change_in_volume(
                &context.session_id,
                &context.destination_volume_id,
                change_kind,
                affected_paths,
                parent_dirs,
            );
        } else {
            let mutations = collect_transfer_mutation_paths_by_side(entries);
            self.invalidate_image_cache_for_paths_in_volume(
                &context.destination_volume_id,
                &mutations.destination_paths,
            );
            self.sessions.publish_fs_change_in_volume(
                &context.session_id,
                &context.destination_volume_id,
                change_kind,
                mutations.destination_paths,
                mutations.destination_parents,
            );
            self.invalidate_image_cache_for_paths_in_volume(
                &context.source_volume_id,
                &mutations.source_paths,
            );
            self.sessions.publish_fs_change_in_volume(
                &context.session_id,
                &context.source_volume_id,
                change_kind,
                mutations.source_paths,
                mutations.source_parents,
            );
        }
    }
}
