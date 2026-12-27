use std::io::{Seek, SeekFrom};
use std::sync::Arc;

use cap_std::fs::Metadata as CapMetadata;

use crate::contracts::{CoreEvent, SessionId, ZeexError};
use crate::fs::path::classify_path_protection;
use crate::fs::{PathProtection, StorageRoot, VolumeId};
use crate::image::detect::{detect_supported_format, map_fs_error};
use crate::image::transform::{
    compute_animation_dimensions, compute_preview_dimensions, compute_vector_preview_dimensions,
};
use crate::image::{
    ImageEngine, ImageMetadata, ImagePreview, MAX_METADATA_CACHE_ENTRIES, PreviewCacheKey,
    PreviewRequest, compute_file_revision, inspect_format_header_with_config,
};

#[derive(Debug)]
pub struct ImagePreviewJob {
    session_id: SessionId,
    volume_id: VolumeId,
    root: StorageRoot,
    image_engine: Arc<ImageEngine>,
    path: String,
    request: PreviewRequest,
}

impl ImagePreviewJob {
    pub(crate) fn new(
        session_id: SessionId,
        volume_id: VolumeId,
        root: StorageRoot,
        image_engine: Arc<ImageEngine>,
        path: String,
        request: PreviewRequest,
    ) -> Self {
        Self {
            session_id,
            volume_id,
            root,
            image_engine,
            path,
            request,
        }
    }

    pub fn run(self, cancelled: impl Fn() -> bool) -> Result<CoreEvent, ZeexError> {
        if cancelled() {
            return Err(ZeexError::StaleDirectory { path: self.path });
        }
        let (preview, cache_hit) = self
            .image_engine
            .decode_preview_with_cache_status_for_volume(
                &self.volume_id,
                &self.root,
                &self.path,
                self.request,
            )?;
        if cancelled() {
            return Err(ZeexError::StaleDirectory { path: self.path });
        }
        Ok(CoreEvent::ImagePreviewLoaded {
            session_id: self.session_id,
            relative_path: self.path,
            preview,
            cache_hit,
        })
    }
}

#[derive(Debug)]
pub struct ImageAnimationJob {
    session_id: SessionId,
    volume_id: VolumeId,
    root: StorageRoot,
    image_engine: Arc<ImageEngine>,
    path: String,
    request: PreviewRequest,
    reduced_motion: bool,
}

impl ImageAnimationJob {
    pub(crate) fn new(
        session_id: SessionId,
        volume_id: VolumeId,
        root: StorageRoot,
        image_engine: Arc<ImageEngine>,
        path: String,
        request: PreviewRequest,
        reduced_motion: bool,
    ) -> Self {
        Self {
            session_id,
            volume_id,
            root,
            image_engine,
            path,
            request,
            reduced_motion,
        }
    }

    pub fn run(self, cancelled: impl Fn() -> bool) -> Result<CoreEvent, ZeexError> {
        if cancelled() {
            return Err(ZeexError::StaleDirectory { path: self.path });
        }
        let animation = self.image_engine.decode_animation_for_volume(
            &self.volume_id,
            &self.root,
            &self.path,
            self.request,
            self.reduced_motion,
        )?;
        if cancelled() {
            return Err(ZeexError::StaleDirectory { path: self.path });
        }
        Ok(CoreEvent::ImageAnimationLoaded {
            session_id: self.session_id,
            relative_path: self.path,
            animation,
        })
    }
}

impl ImageEngine {
    pub(super) fn inspect_with_open_file(
        &self,
        volume_id: &VolumeId,
        root: &StorageRoot,
        canonical_relative: &str,
        file: &mut cap_std::fs::File,
        file_meta: &CapMetadata,
        revision: u64,
    ) -> Result<ImageMetadata, ZeexError> {
        let meta_key = (volume_id.clone(), canonical_relative.to_owned());
        {
            let guard = self.lock_state()?;
            if let Some((cached_rev, cached_meta)) = guard.metadata_cache.get(&meta_key)
                && *cached_rev == revision
            {
                return Ok(cached_meta.clone());
            }
        }

        let format = detect_supported_format(file, canonical_relative)?;
        let _ = file
            .seek(SeekFrom::Start(0))
            .map_err(|error| map_fs_error(canonical_relative, &error))?;

        let path_protection = root.path_protection(canonical_relative);
        let protection = if path_protection == PathProtection::None {
            classify_path_protection(canonical_relative, file_meta)
        } else {
            path_protection
        };
        let readonly = protection != PathProtection::None;

        let (stored_width, stored_height, orientation, is_animated, frame_count) =
            inspect_format_header_with_config(self.config, file, format, canonical_relative)?;
        let (display_width, display_height) =
            orientation.oriented_dimensions(stored_width, stored_height);

        let metadata = ImageMetadata {
            relative_path: canonical_relative.to_owned(),
            format,
            stored_width,
            stored_height,
            display_width,
            display_height,
            orientation,
            file_size_bytes: file_meta.len(),
            revision,
            readonly,
            protection,
            supports_lossless_rotation: format.supports_lossless_rotation(),
            is_animated,
            is_vector: format.is_vector(),
            frame_count,
        };

        {
            let mut guard = self.lock_state()?;
            if guard.metadata_cache.len() >= MAX_METADATA_CACHE_ENTRIES
                && !guard.metadata_cache.contains_key(&meta_key)
            {
                guard.metadata_cache.clear();
            }
            guard
                .metadata_cache
                .insert(meta_key, (revision, metadata.clone()));
        }

        Ok(metadata)
    }

    pub fn estimate_preview_rgba_bytes_for_volume(
        &self,
        volume_id: &VolumeId,
        root: &StorageRoot,
        relative_path: &str,
        request: PreviewRequest,
    ) -> Result<usize, ZeexError> {
        let metadata = self.inspect_image_in_volume(volume_id, root, relative_path)?;
        self.estimate_rgba_from_metadata(&metadata, request)
    }

    pub fn estimate_animation_rgba_bytes_for_volume(
        &self,
        volume_id: &VolumeId,
        root: &StorageRoot,
        relative_path: &str,
        request: PreviewRequest,
        reduced_motion: bool,
    ) -> Result<usize, ZeexError> {
        let metadata = self.inspect_image_in_volume(volume_id, root, relative_path)?;
        if reduced_motion || !metadata.is_animated || !metadata.format.supports_animation() {
            return self.estimate_rgba_from_metadata(&metadata, request);
        }
        let capped_frames = metadata
            .frame_count
            .min(self.config.max_animation_frames.max(1));
        let (target_width, target_height) = compute_animation_dimensions(
            metadata.display_width,
            metadata.display_height,
            request,
            capped_frames,
            self.config.max_animation_total_rgba_bytes,
        )?;
        let estimated = u64::from(target_width)
            .saturating_mul(u64::from(target_height))
            .saturating_mul(4)
            .saturating_mul(u64::from(capped_frames))
            .min(u64::try_from(self.config.max_animation_total_rgba_bytes).unwrap_or(u64::MAX));
        Ok(usize::try_from(estimated).unwrap_or(self.config.max_animation_total_rgba_bytes))
    }

    pub fn inspect_and_decode_static_preview_for_volume(
        &self,
        volume_id: &VolumeId,
        root: &StorageRoot,
        relative_path: &str,
        request: PreviewRequest,
    ) -> Result<(ImageMetadata, Option<(ImagePreview, bool)>), ZeexError> {
        let validated = root.resolve_non_root(relative_path)?;
        let canonical_relative = validated.relative_path();
        let (mut file, file_meta) = root.open_regular_file_with_metadata(canonical_relative)?;
        let generation = self.path_generation(volume_id, canonical_relative)?;
        let revision = compute_file_revision(&file_meta, generation);
        let clamped_request = request.clamped();
        let cache_key = PreviewCacheKey::for_volume(
            volume_id.clone(),
            canonical_relative,
            clamped_request.max_width,
            clamped_request.max_height,
            revision,
        );

        let metadata = self.inspect_with_open_file(
            volume_id,
            root,
            canonical_relative,
            &mut file,
            &file_meta,
            revision,
        )?;

        if metadata.is_animated && metadata.format.supports_animation() {
            return Ok((metadata, None));
        }

        {
            let mut guard = self.lock_state()?;
            if let Some(cached) = guard.cache.get(&cache_key) {
                return Ok((metadata, Some((cached, true))));
            }
        }

        let _ = file
            .seek(SeekFrom::Start(0))
            .map_err(|error| map_fs_error(canonical_relative, &error))?;

        let preview = self.decode_preview_uncached(
            &mut file,
            metadata.format,
            canonical_relative,
            clamped_request,
            revision,
        )?;

        {
            let mut guard = self.lock_state()?;
            let current_generation = guard
                .generations
                .get(&(volume_id.clone(), canonical_relative.to_owned()))
                .copied()
                .unwrap_or(0);
            if current_generation == generation {
                let _ = guard.cache.insert(cache_key, preview.clone());
            }
        }

        Ok((metadata, Some((preview, false))))
    }

    pub fn prefetch_preview_for_volume(
        &self,
        volume_id: &VolumeId,
        root: &StorageRoot,
        relative_path: &str,
        request: PreviewRequest,
        cancelled: impl Fn() -> bool,
    ) -> Result<bool, ZeexError> {
        if cancelled() {
            return Ok(false);
        }
        let validated = root.resolve_non_root(relative_path)?;
        let canonical_relative = validated.relative_path();
        let (mut file, file_meta) = root.open_regular_file_with_metadata(canonical_relative)?;
        if cancelled() {
            return Ok(false);
        }
        let generation = self.path_generation(volume_id, canonical_relative)?;
        let revision = compute_file_revision(&file_meta, generation);
        let clamped_request = request.clamped();
        let cache_key = PreviewCacheKey::for_volume(
            volume_id.clone(),
            canonical_relative,
            clamped_request.max_width,
            clamped_request.max_height,
            revision,
        );

        let max_budget = {
            let guard = self.lock_state()?;
            if guard.cache.contains_key(&cache_key) {
                return Ok(false);
            }
            guard.cache.max_bytes()
        };

        let metadata = self.inspect_with_open_file(
            volume_id,
            root,
            canonical_relative,
            &mut file,
            &file_meta,
            revision,
        )?;
        if cancelled() || (metadata.is_animated && metadata.format.supports_animation()) {
            return Ok(false);
        }

        let estimated = self.estimate_rgba_from_metadata(&metadata, clamped_request)?;
        if estimated > max_budget / 2 {
            return Ok(false);
        }

        let _ = file
            .seek(SeekFrom::Start(0))
            .map_err(|error| map_fs_error(canonical_relative, &error))?;

        let preview = self.decode_preview_uncached(
            &mut file,
            metadata.format,
            canonical_relative,
            clamped_request,
            revision,
        )?;
        if cancelled() {
            return Ok(false);
        }

        let mut guard = self.lock_state()?;
        let current_generation = guard
            .generations
            .get(&(volume_id.clone(), canonical_relative.to_owned()))
            .copied()
            .unwrap_or(0);
        if current_generation == generation
            && preview.rgba_bytes.len() <= guard.cache.max_bytes() / 2
        {
            let inserted = guard.cache.insert(cache_key, preview);
            return Ok(inserted);
        }
        Ok(false)
    }

    pub(super) fn estimate_rgba_from_metadata(
        &self,
        metadata: &ImageMetadata,
        request: PreviewRequest,
    ) -> Result<usize, ZeexError> {
        let (target_width, target_height) = if metadata.is_vector {
            compute_vector_preview_dimensions(
                metadata.display_width,
                metadata.display_height,
                request,
                self.config.max_preview_rgba_bytes,
            )?
        } else {
            compute_preview_dimensions(
                metadata.display_width,
                metadata.display_height,
                request,
                self.config.max_preview_rgba_bytes,
            )?
        };
        let pixel_bytes = u64::from(target_width)
            .saturating_mul(u64::from(target_height))
            .saturating_mul(4);
        usize::try_from(pixel_bytes).map_err(|_| ZeexError::ImageMemoryLimitExceeded {
            path: metadata.relative_path.clone(),
            required_bytes: pixel_bytes,
            limit_bytes: u64::try_from(self.config.max_preview_rgba_bytes).unwrap_or(u64::MAX),
        })
    }
}
