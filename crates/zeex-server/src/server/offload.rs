use tokio::sync::{OwnedSemaphorePermit, oneshot};
use zeex_core::{
    CoreEvent, DirectoryRange, DirectoryReadResult, EmptyTrashCompletion, EntryInspectionResult,
    PreviewRequest, SessionId, TabId, ThumbnailDiskCacheSettings, ZeexError,
};

use crate::server::router::AppState;

impl AppState {
    pub(super) async fn run_listing(
        &self,
        session: SessionId,
        tab: TabId,
        path: String,
        range: DirectoryRange,
    ) -> Result<(DirectoryReadResult, OwnedSemaphorePermit), ZeexError> {
        let read = self
            .runtime
            .write()
            .await
            .sessions_mut()
            .begin_directory_read(session, tab, path, range)?;
        let stopped = || ZeexError::Internal {
            detail: "directory worker stopped".into(),
        };
        let permit = self
            .listing_slot
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| stopped())?;
        let (tx, rx) = oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let result = read.run(|| tx.is_closed());
            let _ = tx.send(result.map(|page| (page, permit)));
        });
        rx.await.map_err(|_| stopped())?
    }

    pub(super) async fn run_entry_inspection(
        &self,
        session: SessionId,
        tab: TabId,
        paths: Vec<String>,
    ) -> Result<(EntryInspectionResult, OwnedSemaphorePermit), ZeexError> {
        let job = self
            .runtime
            .write()
            .await
            .begin_entry_inspection(session, tab, paths)?;
        let stopped = || ZeexError::Internal {
            detail: "entry inspection worker stopped".into(),
        };
        let permit = self
            .listing_slot
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| stopped())?;
        let (tx, rx) = oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let result = job.run(|| tx.is_closed());
            let _ = tx.send(result.map(|details| (details, permit)));
        });
        rx.await.map_err(|_| stopped())?
    }

    pub(super) async fn run_entry_thumbnail(
        &self,
        session: SessionId,
        tab: TabId,
        path: String,
        max_size: u32,
    ) -> Result<(CoreEvent, OwnedSemaphorePermit), ZeexError> {
        let job = self
            .runtime
            .write()
            .await
            .begin_entry_thumbnail(session, tab, &path, max_size)?;
        let stopped = || ZeexError::Internal {
            detail: "thumbnail worker stopped".into(),
        };
        let permit = self
            .thumbnail_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| stopped())?;
        let (tx, rx) = oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let result = job.run(|| tx.is_closed());
            let _ = tx.send(result.map(|event| (event, permit)));
        });
        rx.await.map_err(|_| stopped())?
    }

    pub(super) async fn run_image_preview(
        &self,
        session: SessionId,
        path: String,
        request: PreviewRequest,
    ) -> Result<(CoreEvent, OwnedSemaphorePermit), ZeexError> {
        let job = self
            .runtime
            .read()
            .await
            .begin_image_preview(session, &path, request)?;
        let stopped = || ZeexError::Internal {
            detail: "image preview worker stopped".into(),
        };
        let permit = self
            .preview_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| stopped())?;
        let (tx, rx) = oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let result = job.run(|| tx.is_closed());
            let _ = tx.send(result.map(|event| (event, permit)));
        });
        rx.await.map_err(|_| stopped())?
    }

    pub(super) async fn run_image_animation(
        &self,
        session: SessionId,
        path: String,
        request: PreviewRequest,
        reduced_motion: bool,
    ) -> Result<(CoreEvent, OwnedSemaphorePermit), ZeexError> {
        let job = self.runtime.read().await.begin_image_animation(
            session,
            &path,
            request,
            reduced_motion,
        )?;
        let stopped = || ZeexError::Internal {
            detail: "image animation worker stopped".into(),
        };
        let permit = self
            .preview_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| stopped())?;
        let (tx, rx) = oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let result = job.run(|| tx.is_closed());
            let _ = tx.send(result.map(|event| (event, permit)));
        });
        rx.await.map_err(|_| stopped())?
    }

    pub(super) async fn run_thumbnail_disk_cache_status(
        &self,
        session_id: SessionId,
    ) -> Result<CoreEvent, ZeexError> {
        let engine = {
            let runtime = self.runtime.read().await;
            let _ = runtime.sessions().session_snapshot(&session_id)?;
            runtime.image_engine_arc()
        };
        let status = tokio::task::spawn_blocking(move || engine.thumbnail_disk_cache_status())
            .await
            .map_err(|_| ZeexError::Internal {
                detail: String::from("thumbnail cache worker stopped"),
            })??;
        Ok(CoreEvent::ThumbnailDiskCacheStatusReported { session_id, status })
    }

    pub(super) async fn run_thumbnail_disk_cache_update(
        &self,
        session_id: SessionId,
        settings: ThumbnailDiskCacheSettings,
    ) -> Result<CoreEvent, ZeexError> {
        settings.validate()?;
        let engine = {
            let runtime = self.runtime.read().await;
            let _ = runtime.sessions().session_snapshot(&session_id)?;
            runtime.image_engine_arc()
        };
        let status = tokio::task::spawn_blocking(move || {
            engine.update_thumbnail_disk_cache_settings(settings)
        })
        .await
        .map_err(|_| ZeexError::Internal {
            detail: String::from("thumbnail cache worker stopped"),
        })??;
        let should_persist = {
            let mut runtime = self.runtime.write().await;
            let _ = runtime.execute(zeex_core::CoreCommand::UpdateThumbnailDiskCacheSettings {
                session_id: session_id.clone(),
                settings,
            })?;
            runtime.has_state_dir()
        };
        if should_persist {
            self.deferred_persist.schedule();
        }
        Ok(CoreEvent::ThumbnailDiskCacheUpdated { session_id, status })
    }

    pub(super) async fn run_thumbnail_disk_cache_clear(
        &self,
        session_id: SessionId,
    ) -> Result<CoreEvent, ZeexError> {
        let engine = {
            let runtime = self.runtime.read().await;
            let _ = runtime.sessions().session_snapshot(&session_id)?;
            runtime.image_engine_arc()
        };
        let (removed_entries, freed_bytes, status) =
            tokio::task::spawn_blocking(move || engine.clear_thumbnail_disk_cache())
                .await
                .map_err(|_| ZeexError::Internal {
                    detail: String::from("thumbnail cache worker stopped"),
                })??;
        Ok(CoreEvent::ThumbnailDiskCacheCleared {
            session_id,
            removed_entries,
            freed_bytes,
            status,
        })
    }

    pub(super) async fn run_empty_trash(
        &self,
        session_id: SessionId,
    ) -> Result<EmptyTrashCompletion, ZeexError> {
        let job = {
            let mut runtime = self.runtime.write().await;
            runtime.begin_empty_trash(session_id)?
        };
        tokio::task::spawn_blocking(move || job.run())
            .await
            .map_err(|_| ZeexError::Internal {
                detail: String::from("empty trash worker stopped"),
            })?
    }
}
