use std::sync::Arc;

use crate::contracts::{CoreEvent, SessionId, ZeexError};
use crate::image::{
    ImageNavigationDirection, PreviewRequest, RotationDirection, VideoThumbnailProvider,
    resolve_image_siblings,
};
use crate::runtime::{CoreRuntime, collect_parent_directories};
use crate::session::FsChangeKind;

impl CoreRuntime {
    pub fn set_video_thumbnail_provider(
        &self,
        provider: Option<Arc<dyn VideoThumbnailProvider>>,
    ) -> Result<(), ZeexError> {
        self.image_engine.set_video_thumbnail_provider(provider)
    }
    pub(super) fn handle_inspect_image(
        &mut self,
        session_id: SessionId,
        path: &str,
    ) -> Result<CoreEvent, ZeexError> {
        let _ = SessionId::new(session_id.as_str())?;
        let volume_id = self
            .sessions
            .active_volume_id(&session_id)
            .unwrap_or_else(|_| self.sessions.volumes().primary_id().clone());
        let root = self.sessions.root_for_volume(&volume_id)?.clone();
        let metadata = self
            .image_engine
            .inspect_image_in_volume(&volume_id, &root, path)?;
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
        let volume_id = self
            .sessions
            .active_volume_id(&session_id)
            .unwrap_or_else(|_| self.sessions.volumes().primary_id().clone());
        let root = self.sessions.root_for_volume(&volume_id)?.clone();
        let validated = root.resolve_non_root(path)?;
        let relative_path = validated.relative_path().to_owned();
        let (preview, cache_hit) = self
            .image_engine
            .decode_preview_with_cache_status_for_volume(
                &volume_id,
                &root,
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

    pub(super) fn handle_load_image_animation(
        &mut self,
        session_id: SessionId,
        path: &str,
        request: PreviewRequest,
        reduced_motion: bool,
    ) -> Result<CoreEvent, ZeexError> {
        let _ = SessionId::new(session_id.as_str())?;
        let volume_id = self
            .sessions
            .active_volume_id(&session_id)
            .unwrap_or_else(|_| self.sessions.volumes().primary_id().clone());
        let root = self.sessions.root_for_volume(&volume_id)?.clone();
        let validated = root.resolve_non_root(path)?;
        let relative_path = validated.relative_path().to_owned();
        let animation = self.image_engine.decode_animation_for_volume(
            &volume_id,
            &root,
            &relative_path,
            request,
            reduced_motion,
        )?;
        Ok(CoreEvent::ImageAnimationLoaded {
            session_id,
            relative_path,
            animation,
        })
    }

    pub(super) fn handle_rotate_image(
        &mut self,
        session_id: SessionId,
        path: &str,
        direction: RotationDirection,
    ) -> Result<CoreEvent, ZeexError> {
        let _ = SessionId::new(session_id.as_str())?;
        let volume_id = self
            .sessions
            .active_volume_id(&session_id)
            .unwrap_or_else(|_| self.sessions.volumes().primary_id().clone());
        let root = self.sessions.root_for_volume(&volume_id)?.clone();
        let report = self
            .image_engine
            .rotate_image_for_volume(&volume_id, &root, path, direction)?;
        let affected_paths = vec![report.relative_path.clone()];
        self.invalidate_image_dimensions_for_paths_in_volume(&volume_id, &affected_paths);
        let parent_dirs = collect_parent_directories(&affected_paths);
        self.sessions.publish_fs_change_in_volume(
            &session_id,
            &volume_id,
            FsChangeKind::Modified,
            affected_paths,
            parent_dirs,
        );
        Ok(CoreEvent::ImageRotated { session_id, report })
    }

    pub(super) fn handle_resolve_image_siblings(
        &mut self,
        session_id: SessionId,
        path: &str,
    ) -> Result<CoreEvent, ZeexError> {
        let _ = SessionId::new(session_id.as_str())?;
        let volume_id = self
            .sessions
            .active_volume_id(&session_id)
            .unwrap_or_else(|_| self.sessions.volumes().primary_id().clone());
        let root = self.sessions.root_for_volume(&volume_id)?.clone();
        let siblings = resolve_image_siblings(&root, path)?;
        Ok(CoreEvent::ImageSiblingsResolved {
            session_id,
            siblings,
        })
    }

    pub(super) fn handle_step_image_sibling(
        &mut self,
        session_id: SessionId,
        current_path: &str,
        direction: ImageNavigationDirection,
    ) -> Result<CoreEvent, ZeexError> {
        let _ = SessionId::new(session_id.as_str())?;
        let volume_id = self
            .sessions
            .active_volume_id(&session_id)
            .unwrap_or_else(|_| self.sessions.volumes().primary_id().clone());
        let root = self.sessions.root_for_volume(&volume_id)?.clone();
        let current = resolve_image_siblings(&root, current_path)?;
        let candidate = match direction {
            ImageNavigationDirection::Previous => current.previous_path.clone(),
            ImageNavigationDirection::Next => current.next_path.clone(),
        };
        if let Some(target_path) = candidate {
            let _ = self.sessions.open_image_view(&session_id, &target_path);
            let siblings = resolve_image_siblings(&root, &target_path)?;
            Ok(CoreEvent::ImageSiblingStepped {
                session_id,
                target_path: Some(target_path),
                siblings,
            })
        } else {
            Ok(CoreEvent::ImageSiblingStepped {
                session_id,
                target_path: None,
                siblings: current,
            })
        }
    }
}
