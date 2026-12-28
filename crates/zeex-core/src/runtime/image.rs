use std::path::PathBuf;
use std::sync::Arc;

use crate::contracts::{CoreEvent, SessionId, ZeexError};
use crate::image::{
    ImageAnimationJob, ImageNavigationDirection, ImagePreviewJob, ImageSiblings, OrphanPruneReport,
    PreviewRequest, RotationDirection, ThumbnailDiskCacheSettings, ThumbnailEncoderProvider,
    VideoThumbnailProvider, resolve_image_siblings, step_image_siblings, step_image_siblings_by,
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

    pub fn set_thumbnail_encoder_provider(
        &self,
        provider: Option<Arc<dyn ThumbnailEncoderProvider>>,
    ) -> Result<(), ZeexError> {
        self.image_engine.set_thumbnail_encoder_provider(provider)
    }

    pub fn configure_thumbnail_disk_cache(
        &mut self,
        cache_dir: impl Into<PathBuf>,
    ) -> Result<(), ZeexError> {
        self.image_engine
            .configure_thumbnail_disk_cache(cache_dir, self.thumbnail_disk_cache_settings)
    }

    pub fn enable_internal_thumbnail_disk_cache(&mut self) -> Result<(), ZeexError> {
        let dir = self.root().internal_temp_dir().join("row_thumbs");
        self.configure_thumbnail_disk_cache(dir)
    }

    #[must_use]
    pub const fn thumbnail_disk_cache_settings(&self) -> ThumbnailDiskCacheSettings {
        self.thumbnail_disk_cache_settings
    }

    pub fn prune_orphaned_thumbnails_batch(
        &self,
        max_paths: usize,
    ) -> Result<OrphanPruneReport, ZeexError> {
        self.image_engine
            .prune_orphaned_thumbnails_batch(self.sessions.volumes(), max_paths)
    }

    pub fn flush_thumbnail_disk_cache(&self) -> Result<(), ZeexError> {
        self.image_engine.flush_thumbnail_disk_cache()
    }

    pub fn thumbnail_disk_cache_diagnostics(
        &self,
    ) -> Result<crate::image::ThumbnailDiskCacheDiagnostics, ZeexError> {
        self.image_engine.thumbnail_disk_cache_diagnostics()
    }

    pub(super) fn handle_get_thumbnail_disk_cache_status(
        &mut self,
        session_id: SessionId,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let status = self.image_engine.thumbnail_disk_cache_status()?;
        Ok(CoreEvent::ThumbnailDiskCacheStatusReported { session_id, status })
    }

    pub(super) fn handle_update_thumbnail_disk_cache_settings(
        &mut self,
        session_id: SessionId,
        settings: ThumbnailDiskCacheSettings,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        settings.validate()?;
        self.thumbnail_disk_cache_settings = settings;
        let status = self
            .image_engine
            .update_thumbnail_disk_cache_settings(settings)?;
        Ok(CoreEvent::ThumbnailDiskCacheUpdated { session_id, status })
    }

    pub(super) fn handle_clear_thumbnail_disk_cache(
        &mut self,
        session_id: SessionId,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let (removed_entries, freed_bytes, status) =
            self.image_engine.clear_thumbnail_disk_cache()?;
        Ok(CoreEvent::ThumbnailDiskCacheCleared {
            session_id,
            removed_entries,
            freed_bytes,
            status,
        })
    }

    pub fn begin_image_preview(
        &self,
        session_id: SessionId,
        path: &str,
        request: PreviewRequest,
    ) -> Result<ImagePreviewJob, ZeexError> {
        let _ = SessionId::new(session_id.as_str())?;
        let volume_id = self
            .sessions
            .active_volume_id(&session_id)
            .unwrap_or_else(|_| self.sessions.volumes().primary_id().clone());
        let root = self.sessions.root_for_volume(&volume_id)?.clone();
        let validated = root.resolve_non_root(path)?;
        let relative_path = validated.relative_path().to_owned();
        Ok(ImagePreviewJob::new(
            session_id,
            volume_id,
            root,
            Arc::clone(&self.image_engine),
            relative_path,
            request,
        ))
    }

    pub fn begin_image_animation(
        &self,
        session_id: SessionId,
        path: &str,
        request: PreviewRequest,
        reduced_motion: bool,
    ) -> Result<ImageAnimationJob, ZeexError> {
        let _ = SessionId::new(session_id.as_str())?;
        let volume_id = self
            .sessions
            .active_volume_id(&session_id)
            .unwrap_or_else(|_| self.sessions.volumes().primary_id().clone());
        let root = self.sessions.root_for_volume(&volume_id)?.clone();
        let validated = root.resolve_non_root(path)?;
        let relative_path = validated.relative_path().to_owned();
        Ok(ImageAnimationJob::new(
            session_id,
            volume_id,
            root,
            Arc::clone(&self.image_engine),
            relative_path,
            request,
            reduced_motion,
        ))
    }

    pub fn open_image_view_deferred_persist(
        &mut self,
        session_id: &SessionId,
        path: &str,
    ) -> Result<bool, ZeexError> {
        let _ = SessionId::new(session_id.as_str())?;
        let _ = self.sessions.open_image_view(session_id, path)?;
        Ok(self.has_state_dir())
    }

    pub fn step_image_sibling_deferred_persist(
        &mut self,
        session_id: &SessionId,
        current_path: &str,
        direction: ImageNavigationDirection,
        steps: u32,
    ) -> Result<(Option<String>, ImageSiblings, bool), ZeexError> {
        let _ = SessionId::new(session_id.as_str())?;
        let volume_id = self
            .sessions
            .active_volume_id(session_id)
            .unwrap_or_else(|_| self.sessions.volumes().primary_id().clone());
        let root = self.sessions.root_for_volume(&volume_id)?.clone();
        let (target_path, siblings) =
            step_image_siblings_by(&root, current_path, direction, steps)?;
        let needs_persist = if let Some(ref target) = target_path {
            let _ = self.sessions.open_image_view(session_id, target);
            self.has_state_dir()
        } else {
            false
        };
        Ok((target_path, siblings, needs_persist))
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
        let (target_path, siblings) = step_image_siblings(&root, current_path, direction)?;
        if let Some(ref target) = target_path {
            let _ = self.sessions.open_image_view(&session_id, target);
        }
        Ok(CoreEvent::ImageSiblingStepped {
            session_id,
            target_path,
            siblings,
        })
    }
}
