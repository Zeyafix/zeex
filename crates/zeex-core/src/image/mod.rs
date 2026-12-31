pub(crate) mod audio_meta;
mod avi_decode;
mod avi_demux;
mod base64_serde;
mod cache;
mod detect;
mod exif;
mod gif_codec;
mod heif_codec;
mod jpeg_codec;
mod jpeg_dct;
mod jpeg_progressive;
mod png_codec;
mod preview_job;
mod siblings;
mod svg_codec;
mod thumbnail;
mod thumbnail_disk_cache;
mod thumbnail_disk_codec;
mod thumbnail_disk_store;
mod transform;
mod types;
pub(crate) mod video_meta;
mod webp_codec;

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use cap_std::fs::Metadata as CapMetadata;

use crate::contracts::ZeexError;
use crate::fs::path::parse_non_root_segments;
use crate::fs::{StorageRoot, VolumeId, VolumeRegistry};
use crate::image::detect::{detect_supported_format, map_fs_error};
use crate::image::gif_codec::{decode_gif_animation, decode_gif_preview, inspect_gif_header};
use crate::image::heif_codec::{decode_heif_preview, inspect_heif_header};
use crate::image::jpeg_codec::{decode_jpeg_preview, inspect_jpeg_header, rotate_jpeg_bytes};
use crate::image::png_codec::{decode_png_preview, inspect_png_header, rotate_png_bytes};
use crate::image::svg_codec::{decode_svg_preview, inspect_svg_header};
use crate::image::webp_codec::{decode_webp_animation, decode_webp_preview, inspect_webp_header};

pub use audio_meta::AudioFormat;
pub use cache::{ImagePreviewCache, PreviewCacheKey, PreviewCacheStats};
pub use preview_job::{ImageAnimationJob, ImagePreviewJob};
pub use siblings::{
    ImageNavigationDirection, ImageSiblings, resolve_image_siblings, step_image_siblings,
    step_image_siblings_by,
};
pub use thumbnail::{
    DEFAULT_THUMBNAIL_CACHE_MAX_BYTES, DEFAULT_THUMBNAIL_MAX_DIMENSION, DecodedVideoThumbnail,
    ElementaryVideoFrame, EntryThumbnail, EntryThumbnailJob, MAX_THUMBNAIL_DIMENSION,
    MAX_THUMBNAIL_RGBA_BYTES, MIN_THUMBNAIL_DIMENSION, ThumbnailCache, ThumbnailCacheKey,
    ThumbnailCacheStats, ThumbnailMediaKind, VideoElementaryCodec, VideoFormat,
    VideoThumbnailProvider,
};
pub use thumbnail_disk_cache::{
    DEFAULT_ORPHAN_CHECK_BATCH_SIZE, DEFAULT_THUMBNAIL_DISK_CACHE_MAX_BYTES,
    MAX_THUMBNAIL_DISK_CACHE_MAX_BYTES, MIN_THUMBNAIL_DISK_CACHE_MAX_BYTES, OrphanPruneReport,
    ThumbnailDiskCache, ThumbnailDiskCacheDiagnostics, ThumbnailDiskCacheSettings,
    ThumbnailDiskCacheStatus,
};
pub use thumbnail_disk_codec::{
    DEFAULT_THUMBNAIL_WEBP_QUALITY, SourceFingerprint, ThumbnailDiskFormat,
    ThumbnailEncoderProvider,
};
pub(crate) use types::clamp_frame_delay_ms;
pub use types::{
    DEFAULT_ANIMATION_FRAME_DELAY_MS, DEFAULT_PREVIEW_CACHE_MAX_BYTES, ExifOrientation,
    ImageAnimation, ImageAnimationFrame, ImageChangeEvent, ImageEngineConfig, ImageFormat,
    ImageMetadata, ImagePreview, ImageRotationReport, JpegRotationMode,
    MAX_ANIMATION_FRAME_DELAY_MS, MAX_ANIMATION_FRAMES, MAX_ANIMATION_PREVIEW_DIMENSION,
    MAX_ANIMATION_TOTAL_RGBA_BYTES, MAX_GIF_DECODE_BYTES, MAX_HEIF_CANVAS_PIXELS,
    MAX_HEIF_DECODE_BYTES, MAX_HEIF_SINGLE_DECODE_PIXELS, MAX_JPEG_DCT_ROTATION_MEMORY_BYTES,
    MAX_JPEG_PREVIEW_DECODE_BYTES, MAX_PNG_ROTATION_RGBA_BYTES, MAX_PREVIEW_DIMENSION,
    MAX_PREVIEW_RGBA_BYTES, MAX_SVG_ELEMENTS, MAX_SVG_FILE_BYTES, MAX_SVG_FILTER_ELEMENTS,
    MAX_SVG_USE_ELEMENTS, MAX_SVG_XML_DEPTH, MAX_WEBP_DECODE_BYTES, MIN_ANIMATION_FRAME_DELAY_MS,
    MIN_PREVIEW_DIMENSION, PreviewRequest, RotationDirection,
};

pub(super) const MAX_METADATA_CACHE_ENTRIES: usize = 256;

#[derive(Debug)]
pub(super) struct EngineState {
    pub(super) cache: ImagePreviewCache,
    pub(super) thumbnails: ThumbnailCache,
    pub(super) metadata_cache: HashMap<(VolumeId, String), (u64, ImageMetadata)>,
    pub(super) generations: HashMap<(VolumeId, String), u64>,
    pub(super) video_provider: Option<Arc<dyn VideoThumbnailProvider>>,
    pub(super) thumbnail_encoder: Option<Arc<dyn ThumbnailEncoderProvider>>,
    pub(super) thumbnail_disk_cache: Option<Arc<ThumbnailDiskCache>>,
    pub(super) thumbnail_disk_settings: ThumbnailDiskCacheSettings,
}

#[derive(Debug)]
pub struct ImageEngine {
    config: ImageEngineConfig,
    state: Mutex<EngineState>,
}

impl Default for ImageEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageEngine {
    #[must_use]
    pub fn new() -> Self {
        Self::with_config(ImageEngineConfig::default())
    }

    #[must_use]
    pub fn with_cache_budget(preview_cache_max_bytes: usize) -> Self {
        Self::with_config(ImageEngineConfig {
            preview_cache_max_bytes,
            ..ImageEngineConfig::default()
        })
    }

    #[must_use]
    pub fn with_config(config: ImageEngineConfig) -> Self {
        Self {
            config,
            state: Mutex::new(EngineState {
                cache: ImagePreviewCache::new(config.preview_cache_max_bytes),
                thumbnails: ThumbnailCache::default(),
                metadata_cache: HashMap::new(),
                generations: HashMap::new(),
                video_provider: None,
                thumbnail_encoder: None,
                thumbnail_disk_cache: None,
                thumbnail_disk_settings: ThumbnailDiskCacheSettings::default(),
            }),
        }
    }

    pub fn configure_thumbnail_disk_cache(
        &self,
        cache_dir: impl Into<PathBuf>,
        settings: ThumbnailDiskCacheSettings,
    ) -> Result<(), ZeexError> {
        settings.validate()?;
        let disk = Arc::new(ThumbnailDiskCache::open(cache_dir, settings)?);
        let mut guard = self.lock_state()?;
        if let Some(encoder) = guard.thumbnail_encoder.clone() {
            disk.set_encoder_provider(Some(encoder));
        }
        guard.thumbnail_disk_settings = settings;
        guard.thumbnail_disk_cache = Some(disk);
        Ok(())
    }

    pub fn set_thumbnail_encoder_provider(
        &self,
        provider: Option<Arc<dyn ThumbnailEncoderProvider>>,
    ) -> Result<(), ZeexError> {
        let disk = {
            let mut guard = self.lock_state()?;
            guard.thumbnail_encoder.clone_from(&provider);
            guard.thumbnail_disk_cache.clone()
        };
        if let Some(disk_cache) = disk {
            disk_cache.set_encoder_provider(provider);
        }
        Ok(())
    }

    pub fn thumbnail_disk_cache_status(&self) -> Result<ThumbnailDiskCacheStatus, ZeexError> {
        let (disk, settings) = {
            let guard = self.lock_state()?;
            (
                guard.thumbnail_disk_cache.clone(),
                guard.thumbnail_disk_settings,
            )
        };
        Ok(disk.map_or(
            ThumbnailDiskCacheStatus {
                enabled: settings.enabled,
                used_bytes: 0,
                max_bytes: settings.max_bytes,
                entry_count: 0,
                hits: 0,
                misses: 0,
                evictions: 0,
                orphan_removals: 0,
            },
            |disk_cache| disk_cache.status(),
        ))
    }

    pub fn update_thumbnail_disk_cache_settings(
        &self,
        settings: ThumbnailDiskCacheSettings,
    ) -> Result<ThumbnailDiskCacheStatus, ZeexError> {
        settings.validate()?;
        let disk = {
            let mut guard = self.lock_state()?;
            guard.thumbnail_disk_settings = settings;
            guard.thumbnail_disk_cache.clone()
        };
        match disk {
            Some(disk_cache) => disk_cache.update_settings(settings),
            None => Ok(ThumbnailDiskCacheStatus {
                enabled: settings.enabled,
                used_bytes: 0,
                max_bytes: settings.max_bytes,
                entry_count: 0,
                hits: 0,
                misses: 0,
                evictions: 0,
                orphan_removals: 0,
            }),
        }
    }

    pub fn clear_thumbnail_disk_cache(
        &self,
    ) -> Result<(u64, u64, ThumbnailDiskCacheStatus), ZeexError> {
        let (disk, settings) = {
            let guard = self.lock_state()?;
            (
                guard.thumbnail_disk_cache.clone(),
                guard.thumbnail_disk_settings,
            )
        };
        match disk {
            Some(disk_cache) => disk_cache.clear(),
            None => Ok((
                0,
                0,
                ThumbnailDiskCacheStatus {
                    enabled: settings.enabled,
                    used_bytes: 0,
                    max_bytes: settings.max_bytes,
                    entry_count: 0,
                    hits: 0,
                    misses: 0,
                    evictions: 0,
                    orphan_removals: 0,
                },
            )),
        }
    }

    pub fn flush_thumbnail_disk_cache(&self) -> Result<(), ZeexError> {
        let disk = {
            let guard = self.lock_state()?;
            guard.thumbnail_disk_cache.clone()
        };
        if let Some(disk_cache) = disk {
            disk_cache.flush_pending_writes();
        }
        Ok(())
    }

    pub fn thumbnail_disk_cache_diagnostics(
        &self,
    ) -> Result<ThumbnailDiskCacheDiagnostics, ZeexError> {
        let disk = {
            let guard = self.lock_state()?;
            guard.thumbnail_disk_cache.clone()
        };
        Ok(disk.map_or_else(ThumbnailDiskCacheDiagnostics::default, |d| d.diagnostics()))
    }

    pub fn prune_orphaned_thumbnails_batch(
        &self,
        volumes: &VolumeRegistry,
        max_paths: usize,
    ) -> Result<OrphanPruneReport, ZeexError> {
        let disk = {
            let guard = self.lock_state()?;
            guard.thumbnail_disk_cache.clone()
        };
        Ok(disk.map_or_else(OrphanPruneReport::default, |d| {
            d.prune_orphans_batch(volumes, max_paths)
        }))
    }

    #[must_use]
    pub const fn config(&self) -> ImageEngineConfig {
        self.config
    }

    pub(crate) fn video_thumbnail_provider(&self) -> Option<Arc<dyn VideoThumbnailProvider>> {
        self.lock_state()
            .ok()
            .and_then(|guard| guard.video_provider.clone())
    }

    pub fn cache_stats(&self) -> Result<PreviewCacheStats, ZeexError> {
        let guard = self.lock_state()?;
        Ok(guard.cache.stats())
    }

    pub fn invalidate_path(&self, relative_path: &str) -> Result<usize, ZeexError> {
        self.invalidate_path_in_volume(&VolumeId::primary(), relative_path)
    }

    pub fn invalidate_path_in_volume(
        &self,
        volume_id: &VolumeId,
        relative_path: &str,
    ) -> Result<usize, ZeexError> {
        let (removed, disk) = {
            let mut guard = self.lock_state()?;
            let removed = guard
                .cache
                .invalidate_path_in_volume(volume_id, relative_path);
            let _ = guard
                .thumbnails
                .invalidate_path_in_volume(volume_id, relative_path);
            guard
                .metadata_cache
                .remove(&(volume_id.clone(), relative_path.to_owned()));
            let counter = guard
                .generations
                .entry((volume_id.clone(), relative_path.to_owned()))
                .or_insert(0);
            *counter = counter.saturating_add(1);
            (removed, guard.thumbnail_disk_cache.clone())
        };
        if let Some(disk_cache) = disk {
            let _ = disk_cache.invalidate_path_in_volume(volume_id, relative_path);
        }
        Ok(removed)
    }

    pub fn invalidate_path_or_prefix(&self, relative_path: &str) -> Result<usize, ZeexError> {
        self.invalidate_path_or_prefix_in_volume(&VolumeId::primary(), relative_path)
    }

    pub fn invalidate_path_or_prefix_in_volume(
        &self,
        volume_id: &VolumeId,
        relative_path: &str,
    ) -> Result<usize, ZeexError> {
        let (removed, disk) = {
            let mut guard = self.lock_state()?;
            let removed = guard
                .cache
                .invalidate_path_or_prefix_in_volume(volume_id, relative_path);
            let _ = guard
                .thumbnails
                .invalidate_path_or_prefix_in_volume(volume_id, relative_path);
            if relative_path.is_empty() {
                guard
                    .metadata_cache
                    .retain(|(key_volume, _), _| key_volume != volume_id);
                for ((key_volume, _), counter) in &mut guard.generations {
                    if key_volume == volume_id {
                        *counter = counter.saturating_add(1);
                    }
                }
            } else {
                let meta_prefix = format!("{relative_path}/");
                guard.metadata_cache.retain(|(key_volume, path), _| {
                    key_volume != volume_id
                        || (path.as_str() != relative_path && !path.starts_with(&meta_prefix))
                });
                let prefix = format!("{relative_path}/");
                let matching_keys: Vec<(VolumeId, String)> = guard
                    .generations
                    .keys()
                    .filter(|(key_volume, path)| {
                        key_volume == volume_id
                            && (path.as_str() == relative_path || path.starts_with(&prefix))
                    })
                    .cloned()
                    .collect();
                for key in matching_keys {
                    if let Some(counter) = guard.generations.get_mut(&key) {
                        *counter = counter.saturating_add(1);
                    }
                }
                let entry = guard
                    .generations
                    .entry((volume_id.clone(), relative_path.to_owned()))
                    .or_insert(0);
                if *entry == 0 {
                    *entry = 1;
                }
            }
            (removed, guard.thumbnail_disk_cache.clone())
        };
        if let Some(disk_cache) = disk {
            let _ = disk_cache.invalidate_path_or_prefix_in_volume(volume_id, relative_path);
        }
        Ok(removed)
    }

    pub fn invalidate_volume(&self, volume_id: &VolumeId) -> Result<usize, ZeexError> {
        let mut guard = self.lock_state()?;
        let removed = guard.cache.invalidate_volume(volume_id);
        let _ = guard.thumbnails.invalidate_volume(volume_id);
        guard
            .metadata_cache
            .retain(|(key_volume, _), _| key_volume != volume_id);
        guard
            .generations
            .retain(|(key_volume, _), _| key_volume != volume_id);
        Ok(removed)
    }

    pub fn clear_cache(&self) -> Result<(), ZeexError> {
        let mut guard = self.lock_state()?;
        guard.cache.clear();
        guard.thumbnails.clear();
        guard.metadata_cache.clear();
        Ok(())
    }

    pub fn inspect_image(
        &self,
        root: &StorageRoot,
        relative_path: &str,
    ) -> Result<ImageMetadata, ZeexError> {
        self.inspect_image_in_volume(&VolumeId::primary(), root, relative_path)
    }

    pub fn inspect_image_in_volume(
        &self,
        volume_id: &VolumeId,
        root: &StorageRoot,
        relative_path: &str,
    ) -> Result<ImageMetadata, ZeexError> {
        let validated = root.resolve_non_root(relative_path)?;
        let canonical_relative = validated.relative_path();
        let (mut file, file_meta) = root.open_regular_file_with_metadata(canonical_relative)?;
        let generation = self.path_generation(volume_id, canonical_relative)?;
        let revision = compute_file_revision(&file_meta, generation);
        self.inspect_with_open_file(
            volume_id,
            root,
            canonical_relative,
            &mut file,
            &file_meta,
            revision,
        )
    }

    pub fn estimate_preview_rgba_bytes(
        &self,
        root: &StorageRoot,
        relative_path: &str,
        request: PreviewRequest,
    ) -> Result<usize, ZeexError> {
        self.estimate_preview_rgba_bytes_for_volume(
            &VolumeId::primary(),
            root,
            relative_path,
            request,
        )
    }

    pub fn estimate_animation_rgba_bytes(
        &self,
        root: &StorageRoot,
        relative_path: &str,
        request: PreviewRequest,
        reduced_motion: bool,
    ) -> Result<usize, ZeexError> {
        self.estimate_animation_rgba_bytes_for_volume(
            &VolumeId::primary(),
            root,
            relative_path,
            request,
            reduced_motion,
        )
    }

    pub fn decode_preview(
        &self,
        root: &StorageRoot,
        relative_path: &str,
        request: PreviewRequest,
    ) -> Result<ImagePreview, ZeexError> {
        let (preview, _) = self.decode_preview_with_cache_status(root, relative_path, request)?;
        Ok(preview)
    }

    pub fn decode_preview_with_cache_status(
        &self,
        root: &StorageRoot,
        relative_path: &str,
        request: PreviewRequest,
    ) -> Result<(ImagePreview, bool), ZeexError> {
        self.decode_preview_with_cache_status_for_volume(
            &VolumeId::primary(),
            root,
            relative_path,
            request,
        )
    }

    pub fn decode_preview_with_cache_status_for_volume(
        &self,
        volume_id: &VolumeId,
        root: &StorageRoot,
        relative_path: &str,
        request: PreviewRequest,
    ) -> Result<(ImagePreview, bool), ZeexError> {
        let validated = root.resolve_non_root(relative_path)?;
        let canonical_relative = validated.relative_path();
        let (mut file, file_meta) = root.open_regular_file_with_metadata(canonical_relative)?;
        let clamped_request = request.clamped();
        let generation = self.path_generation(volume_id, canonical_relative)?;
        let revision = compute_file_revision(&file_meta, generation);

        let cache_key = PreviewCacheKey::for_volume(
            volume_id.clone(),
            canonical_relative,
            clamped_request.max_width,
            clamped_request.max_height,
            revision,
        );

        {
            let mut guard = self.lock_state()?;
            if let Some(cached) = guard.cache.get(&cache_key) {
                return Ok((cached, true));
            }
        }

        let format = detect_supported_format(&mut file, canonical_relative)?;
        let _ = file
            .seek(SeekFrom::Start(0))
            .map_err(|error| map_fs_error(canonical_relative, &error))?;

        let preview = self.decode_preview_uncached(
            &mut file,
            format,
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

        Ok((preview, false))
    }

    pub(super) fn decode_preview_uncached<R: Read + Seek>(
        &self,
        file: &mut R,
        format: ImageFormat,
        canonical_relative: &str,
        clamped_request: PreviewRequest,
        revision: u64,
    ) -> Result<ImagePreview, ZeexError> {
        let (width, height, rgba_bytes, source_width, source_height) = match format {
            ImageFormat::Png | ImageFormat::Jpeg => self.decode_legacy_raster_preview(
                file,
                format,
                canonical_relative,
                clamped_request,
            )?,
            ImageFormat::Webp
            | ImageFormat::Avif
            | ImageFormat::Heif
            | ImageFormat::Gif
            | ImageFormat::Svg => self.decode_extended_format_preview(
                file,
                format,
                canonical_relative,
                clamped_request,
            )?,
        };

        Ok(ImagePreview {
            width,
            height,
            rgba_bytes,
            source_width,
            source_height,
            format,
            revision,
        })
    }

    fn decode_legacy_raster_preview<R: Read + Seek>(
        &self,
        file: &mut R,
        format: ImageFormat,
        canonical_relative: &str,
        clamped_request: PreviewRequest,
    ) -> Result<(u32, u32, Vec<u8>, u32, u32), ZeexError> {
        match format {
            ImageFormat::Png => {
                let header = inspect_png_header(&mut *file, canonical_relative)?;
                let _ = file
                    .seek(SeekFrom::Start(0))
                    .map_err(|error| map_fs_error(canonical_relative, &error))?;
                let (src_w, src_h) = header
                    .orientation
                    .oriented_dimensions(header.width, header.height);
                let (w, h, rgba) = decode_png_preview(
                    &mut *file,
                    canonical_relative,
                    &header,
                    clamped_request,
                    self.config.max_preview_rgba_bytes,
                )?;
                Ok((w, h, rgba, src_w, src_h))
            }
            ImageFormat::Jpeg => {
                let header = inspect_jpeg_header(&mut *file, canonical_relative)?;
                let _ = file
                    .seek(SeekFrom::Start(0))
                    .map_err(|error| map_fs_error(canonical_relative, &error))?;
                let (src_w, src_h) = header
                    .orientation
                    .oriented_dimensions(header.width, header.height);
                let (w, h, rgba) = decode_jpeg_preview(
                    &mut *file,
                    canonical_relative,
                    &header,
                    clamped_request,
                    self.config.max_preview_rgba_bytes,
                    self.config.max_jpeg_preview_decode_bytes,
                )?;
                Ok((w, h, rgba, src_w, src_h))
            }
            _ => Err(ZeexError::Internal {
                detail: String::from("unexpected format in legacy raster decoder"),
            }),
        }
    }

    fn decode_extended_format_preview<R: Read + Seek>(
        &self,
        file: &mut R,
        format: ImageFormat,
        canonical_relative: &str,
        clamped_request: PreviewRequest,
    ) -> Result<(u32, u32, Vec<u8>, u32, u32), ZeexError> {
        match format {
            ImageFormat::Webp => {
                let header = inspect_webp_header(
                    &mut *file,
                    canonical_relative,
                    self.config.max_webp_decode_bytes,
                )?;
                let _ = file
                    .seek(SeekFrom::Start(0))
                    .map_err(|error| map_fs_error(canonical_relative, &error))?;
                let (src_w, src_h) = header
                    .orientation
                    .oriented_dimensions(header.width, header.height);
                let (w, h, rgba) = decode_webp_preview(
                    &mut *file,
                    canonical_relative,
                    &header,
                    clamped_request,
                    self.config.max_preview_rgba_bytes,
                    self.config.max_webp_decode_bytes,
                )?;
                Ok((w, h, rgba, src_w, src_h))
            }
            ImageFormat::Avif | ImageFormat::Heif => {
                let header = inspect_heif_header(
                    &mut *file,
                    format,
                    canonical_relative,
                    self.config.max_heif_decode_bytes,
                )?;
                let _ = file
                    .seek(SeekFrom::Start(0))
                    .map_err(|error| map_fs_error(canonical_relative, &error))?;
                let (w, h, rgba) = decode_heif_preview(
                    &mut *file,
                    canonical_relative,
                    header,
                    clamped_request,
                    self.config.max_preview_rgba_bytes,
                    self.config.max_heif_decode_bytes,
                )?;
                Ok((w, h, rgba, header.width, header.height))
            }
            ImageFormat::Gif => {
                let header = inspect_gif_header(
                    &mut *file,
                    canonical_relative,
                    self.config.max_gif_decode_bytes,
                )?;
                let _ = file
                    .seek(SeekFrom::Start(0))
                    .map_err(|error| map_fs_error(canonical_relative, &error))?;
                let (w, h, rgba) = decode_gif_preview(
                    &mut *file,
                    canonical_relative,
                    &header,
                    clamped_request,
                    self.config.max_preview_rgba_bytes,
                    self.config.max_gif_decode_bytes,
                )?;
                Ok((w, h, rgba, header.width, header.height))
            }
            ImageFormat::Svg => {
                let (w, h, src_w, src_h, rgba) = decode_svg_preview(
                    &mut *file,
                    canonical_relative,
                    clamped_request,
                    self.config.max_preview_rgba_bytes,
                    self.config.max_svg_file_bytes,
                )?;
                Ok((w, h, rgba, src_w, src_h))
            }
            ImageFormat::Png | ImageFormat::Jpeg => Err(ZeexError::Internal {
                detail: String::from("unexpected format in extended image decoder"),
            }),
        }
    }

    pub fn decode_animation(
        &self,
        root: &StorageRoot,
        relative_path: &str,
        request: PreviewRequest,
        reduced_motion: bool,
    ) -> Result<ImageAnimation, ZeexError> {
        self.decode_animation_for_volume(
            &VolumeId::primary(),
            root,
            relative_path,
            request,
            reduced_motion,
        )
    }

    pub fn decode_animation_for_volume(
        &self,
        volume_id: &VolumeId,
        root: &StorageRoot,
        relative_path: &str,
        request: PreviewRequest,
        reduced_motion: bool,
    ) -> Result<ImageAnimation, ZeexError> {
        let validated = root.resolve_non_root(relative_path)?;
        let canonical_relative = validated.relative_path();
        let (mut file, file_meta) = root.open_regular_file_with_metadata(canonical_relative)?;
        let format = detect_supported_format(&mut file, canonical_relative)?;
        let clamped_request = request.clamped();
        let generation = self.path_generation(volume_id, canonical_relative)?;
        let revision = compute_file_revision(&file_meta, generation);
        let _ = file
            .seek(SeekFrom::Start(0))
            .map_err(|error| map_fs_error(canonical_relative, &error))?;

        match format {
            ImageFormat::Gif => self.decode_gif_animation_result(
                &mut file,
                canonical_relative,
                clamped_request,
                reduced_motion,
                revision,
            ),
            ImageFormat::Webp => self.decode_webp_animation_result(
                &mut file,
                canonical_relative,
                clamped_request,
                reduced_motion,
                revision,
            ),
            ImageFormat::Png
            | ImageFormat::Jpeg
            | ImageFormat::Avif
            | ImageFormat::Heif
            | ImageFormat::Svg => {
                drop(file);
                let (preview, _) = self.decode_preview_with_cache_status_for_volume(
                    volume_id,
                    root,
                    canonical_relative,
                    clamped_request,
                )?;
                Ok(static_preview_as_animation(preview))
            }
        }
    }

    fn decode_gif_animation_result<R: Read + Seek>(
        &self,
        file: &mut R,
        canonical_relative: &str,
        clamped_request: PreviewRequest,
        reduced_motion: bool,
        revision: u64,
    ) -> Result<ImageAnimation, ZeexError> {
        let header = inspect_gif_header(
            &mut *file,
            canonical_relative,
            self.config.max_gif_decode_bytes,
        )?;
        let _ = file
            .seek(SeekFrom::Start(0))
            .map_err(|error| map_fs_error(canonical_relative, &error))?;
        let decoded = decode_gif_animation(
            file,
            canonical_relative,
            &header,
            clamped_request,
            reduced_motion,
            self.config.max_preview_rgba_bytes,
            self.config.max_gif_decode_bytes,
            self.config.max_animation_total_rgba_bytes,
            self.config.max_animation_frames,
        )?;
        Ok(ImageAnimation {
            width: decoded.width,
            height: decoded.height,
            source_width: decoded.source_width,
            source_height: decoded.source_height,
            format: ImageFormat::Gif,
            revision,
            total_frame_count: decoded.total_frame_count,
            loop_count: decoded.loop_count,
            truncated: decoded.truncated,
            static_fallback: decoded.static_fallback,
            frames: decoded.frames,
        })
    }

    fn decode_webp_animation_result<R: Read + Seek>(
        &self,
        file: &mut R,
        canonical_relative: &str,
        clamped_request: PreviewRequest,
        reduced_motion: bool,
        revision: u64,
    ) -> Result<ImageAnimation, ZeexError> {
        let header = inspect_webp_header(
            &mut *file,
            canonical_relative,
            self.config.max_webp_decode_bytes,
        )?;
        let _ = file
            .seek(SeekFrom::Start(0))
            .map_err(|error| map_fs_error(canonical_relative, &error))?;
        let decoded = decode_webp_animation(
            file,
            canonical_relative,
            &header,
            clamped_request,
            reduced_motion,
            self.config.max_preview_rgba_bytes,
            self.config.max_webp_decode_bytes,
            self.config.max_animation_total_rgba_bytes,
            self.config.max_animation_frames,
        )?;
        Ok(ImageAnimation {
            width: decoded.width,
            height: decoded.height,
            source_width: decoded.source_width,
            source_height: decoded.source_height,
            format: ImageFormat::Webp,
            revision,
            total_frame_count: decoded.total_frame_count,
            loop_count: decoded.loop_count,
            truncated: decoded.truncated,
            static_fallback: decoded.static_fallback,
            frames: decoded.frames,
        })
    }

    pub fn rotate_image(
        &self,
        root: &StorageRoot,
        relative_path: &str,
        direction: RotationDirection,
    ) -> Result<ImageRotationReport, ZeexError> {
        self.rotate_image_for_volume(&VolumeId::primary(), root, relative_path, direction)
    }

    pub fn rotate_image_for_volume(
        &self,
        volume_id: &VolumeId,
        root: &StorageRoot,
        relative_path: &str,
        direction: RotationDirection,
    ) -> Result<ImageRotationReport, ZeexError> {
        let validated = root.resolve_non_root(relative_path)?;
        let canonical_relative = validated.relative_path();
        let segments = parse_non_root_segments(canonical_relative)?;
        root.ensure_writable_existing_entry(&segments, canonical_relative, "rotate image")?;
        let (mut file, file_meta) = root.open_regular_file_with_metadata(canonical_relative)?;
        let format = detect_supported_format(&mut file, canonical_relative)?;
        if !format.supports_lossless_rotation() {
            return Err(ZeexError::UnsupportedImageFormat {
                path: canonical_relative.to_owned(),
                reason: String::from("lossless rotation is only supported for PNG and JPEG images"),
            });
        }
        let _ = file
            .seek(SeekFrom::Start(0))
            .map_err(|error| map_fs_error(canonical_relative, &error))?;

        let (jpeg_rotation_mode, width, height, orientation, output_bytes) = match format {
            ImageFormat::Png => {
                let header = inspect_png_header(&mut file, canonical_relative)?;
                let _ = file
                    .seek(SeekFrom::Start(0))
                    .map_err(|error| map_fs_error(canonical_relative, &error))?;
                let (out_w, out_h, bytes) = rotate_png_bytes(
                    &mut file,
                    canonical_relative,
                    &header,
                    direction,
                    self.config.max_png_rotation_rgba_bytes,
                )?;
                (None, out_w, out_h, ExifOrientation::Normal, bytes)
            }
            ImageFormat::Jpeg => {
                let header = inspect_jpeg_header(&mut file, canonical_relative)?;
                let _ = file
                    .seek(SeekFrom::Start(0))
                    .map_err(|error| map_fs_error(canonical_relative, &error))?;
                let rotated = rotate_jpeg_bytes(
                    &mut file,
                    file_meta.len(),
                    canonical_relative,
                    &header,
                    direction,
                    self.config.max_jpeg_dct_rotation_memory_bytes,
                )?;
                (
                    Some(rotated.mode),
                    rotated.width,
                    rotated.height,
                    rotated.orientation,
                    rotated.bytes,
                )
            }
            ImageFormat::Webp
            | ImageFormat::Avif
            | ImageFormat::Heif
            | ImageFormat::Gif
            | ImageFormat::Svg => {
                return Err(ZeexError::UnsupportedImageFormat {
                    path: canonical_relative.to_owned(),
                    reason: String::from(
                        "lossless rotation is only supported for PNG and JPEG images",
                    ),
                });
            }
        };

        drop(file);
        let updated_meta = root.atomic_write_bytes_and_metadata(&validated, &output_bytes)?;

        let (invalidated_cache_entries, new_generation, disk) = {
            let mut guard = self.lock_state()?;
            let invalidated = guard
                .cache
                .invalidate_path_in_volume(volume_id, canonical_relative);
            let _ = guard
                .thumbnails
                .invalidate_path_in_volume(volume_id, canonical_relative);
            guard
                .metadata_cache
                .remove(&(volume_id.clone(), canonical_relative.to_owned()));
            let counter = guard
                .generations
                .entry((volume_id.clone(), canonical_relative.to_owned()))
                .or_insert(0);
            *counter = counter.saturating_add(1);
            (invalidated, *counter, guard.thumbnail_disk_cache.clone())
        };
        if let Some(disk_cache) = disk {
            let _ = disk_cache.invalidate_path_in_volume(volume_id, canonical_relative);
        }

        let revision = compute_file_revision(&updated_meta, new_generation);

        Ok(ImageRotationReport {
            relative_path: canonical_relative.to_owned(),
            format,
            direction,
            jpeg_rotation_mode,
            width,
            height,
            orientation,
            file_size_bytes: updated_meta.len(),
            revision,
            invalidated_cache_entries: u64::try_from(invalidated_cache_entries).unwrap_or(u64::MAX),
        })
    }

    pub(super) fn lock_state(&self) -> Result<std::sync::MutexGuard<'_, EngineState>, ZeexError> {
        self.state.lock().map_err(|_| ZeexError::Internal {
            detail: String::from("image engine state lock poisoned"),
        })
    }

    pub(super) fn path_generation(
        &self,
        volume_id: &VolumeId,
        relative_path: &str,
    ) -> Result<u64, ZeexError> {
        let guard = self.lock_state()?;
        Ok(guard
            .generations
            .get(&(volume_id.clone(), relative_path.to_owned()))
            .copied()
            .unwrap_or(0))
    }
}

pub(super) fn inspect_format_header_with_config<R: Read + Seek>(
    config: ImageEngineConfig,
    file: &mut R,
    format: ImageFormat,
    canonical_relative: &str,
) -> Result<(u32, u32, ExifOrientation, bool, u32), ZeexError> {
    match format {
        ImageFormat::Png => {
            let header = inspect_png_header(file, canonical_relative)?;
            Ok((header.width, header.height, header.orientation, false, 1))
        }
        ImageFormat::Jpeg => {
            let header = inspect_jpeg_header(file, canonical_relative)?;
            Ok((header.width, header.height, header.orientation, false, 1))
        }
        ImageFormat::Webp => {
            let header =
                inspect_webp_header(file, canonical_relative, config.max_webp_decode_bytes)?;
            Ok((
                header.width,
                header.height,
                header.orientation,
                header.is_animated,
                header.frame_count,
            ))
        }
        ImageFormat::Avif | ImageFormat::Heif => {
            let header = inspect_heif_header(
                file,
                format,
                canonical_relative,
                config.max_heif_decode_bytes,
            )?;
            Ok((
                header.width,
                header.height,
                ExifOrientation::Normal,
                false,
                1,
            ))
        }
        ImageFormat::Gif => {
            let header = inspect_gif_header(file, canonical_relative, config.max_gif_decode_bytes)?;
            Ok((
                header.width,
                header.height,
                ExifOrientation::Normal,
                header.is_animated,
                header.frame_count,
            ))
        }
        ImageFormat::Svg => {
            let header = inspect_svg_header(file, canonical_relative, config.max_svg_file_bytes)?;
            Ok((
                header.width,
                header.height,
                ExifOrientation::Normal,
                false,
                1,
            ))
        }
    }
}

pub(crate) fn inspect_image_dimensions_header_only<R: Read + Seek>(
    config: ImageEngineConfig,
    file: &mut R,
    canonical_relative: &str,
) -> Option<(u32, u32)> {
    let format = detect_supported_format(file, canonical_relative).ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;
    let (stored_width, stored_height, orientation, _, _) =
        inspect_format_header_with_config(config, file, format, canonical_relative).ok()?;
    let (display_width, display_height) =
        orientation.oriented_dimensions(stored_width, stored_height);
    (display_width > 0 && display_height > 0).then_some((display_width, display_height))
}

fn static_preview_as_animation(preview: ImagePreview) -> ImageAnimation {
    ImageAnimation {
        width: preview.width,
        height: preview.height,
        source_width: preview.source_width,
        source_height: preview.source_height,
        format: preview.format,
        revision: preview.revision,
        total_frame_count: 1,
        loop_count: Some(1),
        truncated: false,
        static_fallback: false,
        frames: vec![ImageAnimationFrame {
            rgba_bytes: preview.rgba_bytes,
            delay_ms: DEFAULT_ANIMATION_FRAME_DELAY_MS,
        }],
    }
}

pub(super) fn compute_file_revision(metadata: &CapMetadata, generation: u64) -> u64 {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.into_std().duration_since(UNIX_EPOCH).ok());
    let secs = modified.map_or(0, |duration| duration.as_secs());
    let subsec_nanos = modified.map_or(0, |duration| u64::from(duration.subsec_nanos()));

    let mut hash = 0xCBF2_9CE4_8422_2325_u64;
    for value in [metadata.len(), secs, subsec_nanos, generation] {
        for byte in value.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01B3);
        }
    }
    hash
}

#[cfg(test)]
mod tests;
