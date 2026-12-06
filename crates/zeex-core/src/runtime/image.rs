use crate::contracts::{CoreEvent, SessionId, ZeexError};
use crate::image::{PreviewRequest, RotationDirection};
use crate::runtime::{CoreRuntime, collect_parent_directories};
use crate::session::FsChangeKind;

impl CoreRuntime {
    pub(super) fn handle_inspect_image(
        &mut self,
        session_id: SessionId,
        path: &str,
    ) -> Result<CoreEvent, ZeexError> {
        let _ = SessionId::new(session_id.as_str())?;
        let metadata = self
            .image_engine
            .inspect_image(self.sessions.root(), path)?;
        Ok(CoreEvent::ImageInspected {
            session_id,
            metadata,
        })
    }

    pub(super) fn handle_load_image_preview(
        &mut self,
        session_id: SessionId,
        path: &str,
        request: PreviewRequest,
    ) -> Result<CoreEvent, ZeexError> {
        let _ = SessionId::new(session_id.as_str())?;
        let validated = self.sessions.root().resolve_non_root(path)?;
        let relative_path = validated.relative_path().to_owned();
        let (preview, cache_hit) = self.image_engine.decode_preview_with_cache_status(
            self.sessions.root(),
            &relative_path,
            request,
        )?;
        Ok(CoreEvent::ImagePreviewLoaded {
            session_id,
            relative_path,
            preview,
            cache_hit,
        })
    }

    pub(super) fn handle_rotate_image(
        &mut self,
        session_id: SessionId,
        path: &str,
        direction: RotationDirection,
    ) -> Result<CoreEvent, ZeexError> {
        let _ = SessionId::new(session_id.as_str())?;
        let report = self
            .image_engine
            .rotate_image(self.sessions.root(), path, direction)?;
        let affected_paths = vec![report.relative_path.clone()];
        let parent_dirs = collect_parent_directories(&affected_paths);
        self.sessions.publish_fs_change(
            &session_id,
            FsChangeKind::Modified,
            affected_paths,
            parent_dirs,
        );
        Ok(CoreEvent::ImageRotated { session_id, report })
    }
}
