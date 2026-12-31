use std::path::{Path, PathBuf};
use std::sync::mpsc;

use zeex_client::{BatchUploadOutcome, Client, RemoteFailure};
use zeex_core::{ConflictResolution, CoreEvent, StorageRoot, TransferEntryOutcome, TrashItemId};
use zeex_ui::{
    ConflictDialogView, TransferProgressView, cancel_conflict_command, operation_error_message,
    resolve_conflict_command, resume_transfer_conflict_command,
};

use super::{TransferCancel, Update};

pub(super) enum TransferRefresh {
    None,
    Folder,
    TrashAndFolder,
}

pub(super) struct TransferContext<'a> {
    pub(super) client: &'a Client,
    pub(super) output: &'a mpsc::Sender<Update>,
    pub(super) cancel: &'a TransferCancel,
}

enum PendingConflict {
    Core {
        conflict_id: String,
        from_trash: bool,
    },
    Upload {
        destination_dir: String,
        remaining: Vec<PathBuf>,
        overwritten_ids: Vec<TrashItemId>,
    },
}

pub(super) struct TransferQueue {
    pending_conflict: Option<PendingConflict>,
}

impl TransferQueue {
    pub(super) const fn new() -> Self {
        Self {
            pending_conflict: None,
        }
    }

    pub(super) fn handle_core_transfer_event(
        &mut self,
        output: &mpsc::Sender<Update>,
        event: CoreEvent,
        from_trash: bool,
    ) -> TransferRefresh {
        match event {
            CoreEvent::ConflictRequired {
                conflict_id,
                prompt,
                remaining_items,
                ..
            } => {
                let view = ConflictDialogView::from_core(&prompt, remaining_items);
                self.pending_conflict = Some(PendingConflict::Core {
                    conflict_id,
                    from_trash,
                });
                let _ = output.send(Update::Conflict(view));
                TransferRefresh::None
            }
            CoreEvent::TransferCompleted { entries, .. } => {
                let overwritten: Vec<TrashItemId> = entries
                    .iter()
                    .filter_map(|entry| match entry {
                        TransferEntryOutcome::Copied {
                            overwritten_trash_item_id,
                            ..
                        }
                        | TransferEntryOutcome::Moved {
                            overwritten_trash_item_id,
                            ..
                        } => overwritten_trash_item_id.clone(),
                        TransferEntryOutcome::Skipped { .. } => None,
                    })
                    .collect();
                if !overwritten.is_empty() {
                    let count = overwritten.len();
                    let _ = output.send(Update::UndoAvailable {
                        message: format!("Replaced {count} existing item(s) — saved in Trash"),
                        item_ids: overwritten,
                    });
                }
                TransferRefresh::Folder
            }
            CoreEvent::TrashRestored { entries, .. } => {
                let count = entries.len();
                let _ = output.send(Update::Notice(format!(
                    "Restored {count} item(s) from Trash."
                )));
                if from_trash {
                    TransferRefresh::TrashAndFolder
                } else {
                    TransferRefresh::Folder
                }
            }
            CoreEvent::ConflictCancelled { .. } => {
                let _ = output.send(Update::Notice("Conflict cancelled.".into()));
                if from_trash {
                    TransferRefresh::TrashAndFolder
                } else {
                    TransferRefresh::Folder
                }
            }
            CoreEvent::TransferCancelled {
                rolled_back_entries,
                restored_trash_entries,
                ..
            } => {
                let message = if rolled_back_entries > 0 || restored_trash_entries > 0 {
                    "Transfer cancelled — destination restored."
                } else {
                    "Transfer cancelled."
                };
                let _ = output.send(Update::Notice(message.into()));
                TransferRefresh::Folder
            }
            CoreEvent::CommandFailed { error, .. } => {
                let _ = output.send(Update::Notice(describe_operation_error(
                    &RemoteFailure::Core(error),
                )));
                TransferRefresh::Folder
            }
            _ => {
                if from_trash {
                    TransferRefresh::TrashAndFolder
                } else {
                    TransferRefresh::Folder
                }
            }
        }
    }

    pub(super) async fn run_upload_queue(
        &mut self,
        ctx: &TransferContext<'_>,
        destination_dir: String,
        paths: Vec<PathBuf>,
        mut resolution: Option<ConflictResolution>,
        mut overwritten_ids: Vec<TrashItemId>,
    ) -> TransferRefresh {
        ctx.cancel.reset();
        let mut sticky = None;
        let mut uploaded_count = 0_usize;

        for (index, local_path) in paths.iter().enumerate() {
            let active_resolution = sticky.or(resolution);
            let outcome =
                match upload_single_local(ctx, local_path, &destination_dir, active_resolution)
                    .await
                {
                    Ok(Some(batch)) => batch,
                    Ok(None) => continue,
                    Err(message) => {
                        let _ = ctx.output.send(Update::TransferFinished(message));
                        return TransferRefresh::Folder;
                    }
                };

            match outcome {
                BatchUploadOutcome::Completed {
                    entries,
                    applied_to_all_policy,
                } => {
                    if let Some(policy) = applied_to_all_policy {
                        sticky = Some(ConflictResolution {
                            policy,
                            apply_to_all: true,
                        });
                    } else if resolution.is_some_and(|r| r.apply_to_all) {
                        sticky = resolution;
                    }
                    resolution = None;
                    for entry in entries {
                        uploaded_count += 1;
                        if let zeex_core::UploadOutcome::Stored {
                            overwritten_trash_item_id: Some(id),
                            ..
                        } = entry
                        {
                            overwritten_ids.push(id);
                        }
                    }
                }
                BatchUploadOutcome::ConflictRequired {
                    source,
                    destination,
                    ..
                } => {
                    let remaining = paths.get(index..).unwrap_or_default().to_vec();
                    let view = ConflictDialogView::from_upload(
                        &source,
                        &destination,
                        u64::try_from(remaining.len()).unwrap_or(1),
                    );
                    self.pending_conflict = Some(PendingConflict::Upload {
                        destination_dir,
                        remaining,
                        overwritten_ids,
                    });
                    let _ = ctx.output.send(Update::Conflict(view));
                    return TransferRefresh::Folder;
                }
            }
        }

        if !overwritten_ids.is_empty() {
            let count = overwritten_ids.len();
            let _ = ctx.output.send(Update::UndoAvailable {
                message: format!("Replaced {count} existing item(s) on upload — saved in Trash"),
                item_ids: overwritten_ids,
            });
        }
        let _ = ctx.output.send(Update::TransferFinished(format!(
            "Uploaded {uploaded_count} item(s)."
        )));
        TransferRefresh::Folder
    }

    pub(super) async fn resolve_conflict(
        &mut self,
        ctx: &TransferContext<'_>,
        resolution: ConflictResolution,
    ) -> (TransferRefresh, Option<String>) {
        let Some(pending) = self.pending_conflict.take() else {
            return (TransferRefresh::None, None);
        };
        match pending {
            PendingConflict::Core {
                conflict_id,
                from_trash: false,
            } => {
                let cmd = resume_transfer_conflict_command(
                    ctx.client.session_id().clone(),
                    conflict_id,
                    resolution,
                );
                match ctx.client.execute(&cmd).await {
                    Ok(CoreEvent::TransferStarted { progress, .. }) => {
                        let id = progress.transfer_id.clone();
                        let _ = ctx.output.send(Update::RemoteTransferProgress(
                            TransferProgressView::from_progress(&progress),
                        ));
                        (TransferRefresh::None, Some(id))
                    }
                    Ok(event) => (
                        self.handle_core_transfer_event(ctx.output, event, false),
                        None,
                    ),
                    Err(error) => {
                        let _ = ctx
                            .output
                            .send(Update::Notice(describe_operation_error(&error)));
                        (TransferRefresh::Folder, None)
                    }
                }
            }
            PendingConflict::Core {
                conflict_id,
                from_trash: true,
            } => {
                let cmd =
                    resolve_conflict_command(ctx.client.session_id(), conflict_id, resolution);
                match ctx.client.execute(&cmd).await {
                    Ok(event) => (
                        self.handle_core_transfer_event(ctx.output, event, true),
                        None,
                    ),
                    Err(error) => {
                        let _ = ctx.output.send(Update::Notice(error.to_string()));
                        (TransferRefresh::Folder, None)
                    }
                }
            }
            PendingConflict::Upload {
                destination_dir,
                remaining,
                overwritten_ids,
            } => (
                self.run_upload_queue(
                    ctx,
                    destination_dir,
                    remaining,
                    Some(resolution),
                    overwritten_ids,
                )
                .await,
                None,
            ),
        }
    }

    pub(super) async fn cancel_conflict(&mut self, ctx: &TransferContext<'_>) -> TransferRefresh {
        let Some(pending) = self.pending_conflict.take() else {
            return TransferRefresh::None;
        };
        match pending {
            PendingConflict::Core {
                conflict_id,
                from_trash,
            } => {
                let cmd = cancel_conflict_command(ctx.client.session_id(), conflict_id);
                if let Ok(event) = ctx.client.execute(&cmd).await {
                    self.handle_core_transfer_event(ctx.output, event, from_trash)
                } else {
                    TransferRefresh::Folder
                }
            }
            PendingConflict::Upload { .. } => {
                let _ = ctx
                    .output
                    .send(Update::TransferFinished("Upload cancelled.".into()));
                TransferRefresh::Folder
            }
        }
    }
}

async fn upload_single_local(
    ctx: &TransferContext<'_>,
    local_path: &Path,
    destination_dir: &str,
    resolution: Option<ConflictResolution>,
) -> Result<Option<BatchUploadOutcome>, String> {
    let Some((parent, name)) = split_local_path(local_path) else {
        let _ = ctx.output.send(Update::Notice(format!(
            "Skipped invalid local path: {}",
            local_path.display()
        )));
        return Ok(None);
    };
    let root = StorageRoot::new(&parent).map_err(|error| format!("Upload failed: {error}"))?;
    let label = format!("Uploading {name}");
    let output = ctx.output;
    let cancel = ctx.cancel;
    let upload_fut = ctx.client.upload_entries(
        &root,
        std::slice::from_ref(&name),
        destination_dir,
        resolution,
        |_, progress| {
            if cancel.is_cancelled() {
                return Err(RemoteFailure::Core(zeex_core::ZeexError::Internal {
                    detail: "cancelled".into(),
                }));
            }
            let _ = output.send(Update::TransferProgress {
                label: label.clone(),
                done_bytes: progress.sent_bytes,
                total_bytes: progress.total_bytes,
            });
            Ok(())
        },
    );
    let outcome = tokio::select! {
        biased;
        () = ctx.cancel.cancelled() => return Err("Upload cancelled.".into()),
        result = upload_fut => result,
    };
    match outcome {
        Ok(batch) => Ok(Some(batch)),
        Err(_) if ctx.cancel.is_cancelled() => Err("Upload cancelled.".into()),
        Err(error) => Err(format!(
            "Upload failed: {}",
            describe_operation_error(&error)
        )),
    }
}

pub(super) async fn run_download(
    ctx: &TransferContext<'_>,
    remote_path: &str,
    folder: bool,
    local_destination: &Path,
) {
    let Some((parent, file_name)) = split_local_path(local_destination) else {
        let _ = ctx.output.send(Update::TransferFinished(
            "Invalid download destination.".into(),
        ));
        return;
    };
    if local_destination.exists() {
        let _ = std::fs::remove_file(local_destination);
    }
    let root = match StorageRoot::new(&parent) {
        Ok(root) => root,
        Err(error) => {
            let _ = ctx.output.send(Update::TransferFinished(format!(
                "Cannot open destination folder: {error}"
            )));
            return;
        }
    };
    ctx.cancel.reset();
    let label = format!("Downloading {file_name}");
    let output = ctx.output;
    let cancel = ctx.cancel;
    let result = if folder {
        let fut = ctx
            .client
            .download_folder(remote_path, &root, &file_name, |progress| {
                if cancel.is_cancelled() {
                    return Err(RemoteFailure::Core(zeex_core::ZeexError::Internal {
                        detail: "cancelled".into(),
                    }));
                }
                let _ = output.send(Update::TransferProgress {
                    label: label.clone(),
                    done_bytes: progress.received_bytes,
                    total_bytes: progress.total_bytes,
                });
                Ok(())
            });
        tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => {
                let _ = ctx.output.send(Update::TransferFinished("Download cancelled.".into()));
                return;
            }
            res = fut => res,
        }
    } else {
        let fut = ctx
            .client
            .download_file(remote_path, &root, &file_name, None, |progress| {
                if cancel.is_cancelled() {
                    return Err(RemoteFailure::Core(zeex_core::ZeexError::Internal {
                        detail: "cancelled".into(),
                    }));
                }
                let _ = output.send(Update::TransferProgress {
                    label: label.clone(),
                    done_bytes: progress.received_bytes,
                    total_bytes: progress.total_bytes,
                });
                Ok(())
            });
        tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => {
                let _ = ctx.output.send(Update::TransferFinished("Download cancelled.".into()));
                return;
            }
            res = fut => res,
        }
    };

    match result {
        Ok(_) => {
            let _ = ctx
                .output
                .send(Update::TransferFinished(format!("Saved {file_name}.")));
        }
        Err(_) if ctx.cancel.is_cancelled() => {
            let _ = ctx
                .output
                .send(Update::TransferFinished("Download cancelled.".into()));
        }
        Err(error) => {
            let _ = ctx.output.send(Update::TransferFinished(format!(
                "Download failed: {error}"
            )));
        }
    }
}

pub(super) async fn run_stage_external_open(
    ctx: &TransferContext<'_>,
    remote_path: &str,
    local_destination: &Path,
    choose_app: bool,
) {
    let Some((parent, file_name)) = split_local_path(local_destination) else {
        let _ = ctx.output.send(Update::Notice(
            "Cannot prepare temporary copy for external app.".into(),
        ));
        return;
    };
    if local_destination.exists() {
        let _ = std::fs::remove_file(local_destination);
    }
    let root = match StorageRoot::new(&parent) {
        Ok(root) => root,
        Err(error) => {
            let _ = ctx.output.send(Update::Notice(format!(
                "Cannot open temporary folder: {error}"
            )));
            return;
        }
    };
    ctx.cancel.reset();
    let max_bytes = crate::file_open_store::MAX_EXTERNAL_OPEN_BYTES;
    let label = format!("Preparing {file_name}");
    let output = ctx.output;
    let cancel = ctx.cancel;
    let fut = ctx
        .client
        .download_file(remote_path, &root, &file_name, None, |progress| {
            if cancel.is_cancelled() {
                return Err(RemoteFailure::Core(zeex_core::ZeexError::Internal {
                    detail: "cancelled".into(),
                }));
            }
            if progress.total_bytes > max_bytes || progress.received_bytes > max_bytes {
                return Err(RemoteFailure::Core(zeex_core::ZeexError::Internal {
                    detail: "File exceeds the 64 MB temporary external-open limit. Use Download instead."
                        .into(),
                }));
            }
            let _ = output.send(Update::TransferProgress {
                label: label.clone(),
                done_bytes: progress.received_bytes,
                total_bytes: progress.total_bytes,
            });
            Ok(())
        });
    let result = tokio::select! {
        biased;
        () = ctx.cancel.cancelled() => {
            let _ = ctx.output.send(Update::TransferFinished("External open cancelled.".into()));
            return;
        }
        res = fut => res,
    };
    match result {
        Ok(_) => {
            let _ = ctx.output.send(Update::ExternalOpenReady {
                local_path: local_destination.to_path_buf(),
                file_name,
                choose_app,
            });
        }
        Err(_) if ctx.cancel.is_cancelled() => {
            let _ = ctx
                .output
                .send(Update::TransferFinished("External open cancelled.".into()));
        }
        Err(error) => {
            let _ = ctx.output.send(Update::TransferFinished(format!(
                "Cannot prepare external copy: {error}"
            )));
        }
    }
}

pub(super) fn describe_operation_error(error: &RemoteFailure) -> String {
    match error {
        RemoteFailure::Core(core_err) => {
            operation_error_message(core_err).unwrap_or_else(|| core_err.to_string())
        }
        RemoteFailure::Api { error, .. } => error.message.clone(),
        RemoteFailure::Transport(err) => err.message.clone(),
    }
}

fn split_local_path(path: &Path) -> Option<(PathBuf, String)> {
    let parent = path.parent()?;
    if parent.as_os_str().is_empty() {
        return None;
    }
    let name = path.file_name()?.to_str()?.to_owned();
    if name.is_empty() {
        return None;
    }
    Some((parent.to_path_buf(), name))
}
