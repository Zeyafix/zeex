use zeex_core::{
    ConflictResolution, CoreCommand, CoreEvent, SessionId, TransferJobOutcome, TransferSource,
    ZeexError,
};

use crate::server::router::AppState;

impl AppState {
    pub(super) async fn start_background_transfer(
        &self,
        session_id: SessionId,
        source: TransferSource,
        destination_dir: String,
        conflict_resolution: Option<ConflictResolution>,
    ) -> Result<CoreEvent, ZeexError> {
        let job = {
            let mut runtime = self.runtime.write().await;
            runtime.begin_transfer_job(
                session_id.clone(),
                source,
                &destination_dir,
                conflict_resolution,
            )?
        };
        let progress = job.initial_progress();
        let state = self.clone();
        tokio::spawn(async move {
            let outcome = tokio::task::spawn_blocking(move || job.run()).await;
            if let Ok(job_outcome) = outcome {
                let mut runtime = state.runtime.write().await;
                let _ = runtime.finish_transfer_job(job_outcome);
                if runtime.has_state_dir() {
                    state.deferred_persist.schedule();
                }
                state.ws_hub.runtime_changed();
            }
        });
        Ok(CoreEvent::TransferStarted {
            session_id,
            progress,
        })
    }

    pub(super) fn get_transfer_progress(
        &self,
        session_id: SessionId,
        transfer_id: Option<&str>,
    ) -> Result<CoreEvent, ZeexError> {
        let (progress, result) = self.active_transfers.query(&session_id, transfer_id)?;
        Ok(CoreEvent::TransferProgressReported {
            session_id,
            progress,
            result: result.map(Box::new),
        })
    }

    pub(super) fn cancel_transfer(
        &self,
        session_id: SessionId,
        transfer_id: Option<&str>,
    ) -> Result<CoreEvent, ZeexError> {
        let (resolved_id, cancelled) = self
            .active_transfers
            .request_cancel(&session_id, transfer_id)?;
        Ok(CoreEvent::TransferCancelRequested {
            session_id,
            transfer_id: resolved_id,
            cancelled,
        })
    }

    pub(super) async fn run_blocking_transfer(
        &self,
        session_id: SessionId,
        source: TransferSource,
        destination_dir: String,
        conflict_resolution: Option<ConflictResolution>,
    ) -> Result<TransferJobOutcome, ZeexError> {
        let job = {
            let mut runtime = self.runtime.write().await;
            runtime.begin_transfer_job(session_id, source, &destination_dir, conflict_resolution)?
        };
        tokio::task::spawn_blocking(move || job.run())
            .await
            .map_err(|_| ZeexError::Internal {
                detail: String::from("transfer worker stopped"),
            })
    }

    async fn run_and_finish_transfer(
        &self,
        session_id: SessionId,
        source: TransferSource,
        destination_dir: String,
        conflict_resolution: Option<ConflictResolution>,
    ) -> Result<CoreEvent, ZeexError> {
        let outcome = self
            .run_blocking_transfer(session_id, source, destination_dir, conflict_resolution)
            .await?;
        self.finish_transfer_outcome(outcome).await
    }

    pub(super) async fn try_dispatch_phone_transfer(
        &self,
        command: CoreCommand,
    ) -> Result<Result<CoreEvent, CoreCommand>, ZeexError> {
        match command {
            CoreCommand::StartTransfer {
                session_id,
                source,
                destination_dir,
                conflict_resolution,
            } => Ok(Ok(self
                .start_background_transfer(session_id, source, destination_dir, conflict_resolution)
                .await?)),
            CoreCommand::GetTransferProgress {
                session_id,
                transfer_id,
            } => Ok(Ok(
                self.get_transfer_progress(session_id, transfer_id.as_deref())?
            )),
            CoreCommand::CancelTransfer {
                session_id,
                transfer_id,
            } => Ok(Ok(self.cancel_transfer(session_id, transfer_id.as_deref())?)),
            CoreCommand::CopyEntries {
                session_id,
                sources,
                destination_dir,
                conflict_resolution,
            } => Ok(Ok(self
                .run_and_finish_transfer(
                    session_id,
                    TransferSource::CopyEntries { sources },
                    destination_dir,
                    conflict_resolution,
                )
                .await?)),
            CoreCommand::MoveEntries {
                session_id,
                sources,
                destination_dir,
                conflict_resolution,
            } => Ok(Ok(self
                .run_and_finish_transfer(
                    session_id,
                    TransferSource::MoveEntries { sources },
                    destination_dir,
                    conflict_resolution,
                )
                .await?)),
            CoreCommand::PasteClipboard {
                session_id,
                destination_dir,
                conflict_resolution,
            } => Ok(Ok(self
                .run_and_finish_transfer(
                    session_id,
                    TransferSource::Clipboard,
                    destination_dir,
                    conflict_resolution,
                )
                .await?)),
            CoreCommand::ResolveConflict {
                session_id,
                conflict_id,
                resolution,
            } => {
                if !self
                    .runtime
                    .read()
                    .await
                    .is_transfer_conflict(&session_id, &conflict_id)
                {
                    return Ok(Err(CoreCommand::ResolveConflict {
                        session_id,
                        conflict_id,
                        resolution,
                    }));
                }
                Ok(Ok(self
                    .run_and_finish_transfer(
                        session_id,
                        TransferSource::ResumeConflict {
                            conflict_id,
                            resolution,
                        },
                        String::new(),
                        None,
                    )
                    .await?))
            }
            other => Ok(Err(other)),
        }
    }

    async fn finish_transfer_outcome(
        &self,
        outcome: TransferJobOutcome,
    ) -> Result<CoreEvent, ZeexError> {
        let mut runtime = self.runtime.write().await;
        let result = runtime.finish_transfer_job(outcome);
        if result.is_ok() && runtime.has_state_dir() {
            self.deferred_persist.schedule();
        }
        self.ws_hub.runtime_changed();
        result
    }
}
