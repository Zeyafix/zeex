use tokio::sync::{OwnedSemaphorePermit, oneshot};
use zeex_core::{
    CoreEvent, DirectoryRange, DirectoryReadResult, EntryInspectionResult, PreviewRequest,
    SessionId, TabId, ZeexError,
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
}
