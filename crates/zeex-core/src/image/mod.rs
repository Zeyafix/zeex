mod base64_serde;
mod cache;
mod exif;
mod jpeg_codec;
mod jpeg_dct;
mod png_codec;
mod transform;

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use cap_std::fs::Metadata as CapMetadata;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contracts::ZeexError;
use crate::fs::path::{classify_path_protection, parse_non_root_segments};
use crate::fs::{PathProtection, StorageRoot, VolumeId};
use crate::image::jpeg_codec::{
    JPEG_SOI_SIGNATURE, decode_jpeg_preview, inspect_jpeg_header, rotate_jpeg_bytes,
};
use crate::image::png_codec::{
    PNG_SIGNATURE, decode_png_preview, inspect_png_header, rotate_png_bytes,
};

pub use cache::{ImagePreviewCache, PreviewCacheKey, PreviewCacheStats};

pub const DEFAULT_PREVIEW_CACHE_MAX_BYTES: usize = 24 * 1024 * 1024;
pub const MIN_PREVIEW_DIMENSION: u32 = 1;
pub const MAX_PREVIEW_DIMENSION: u32 = 4_096;
pub const MAX_PREVIEW_RGBA_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_PNG_ROTATION_RGBA_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_JPEG_PREVIEW_DECODE_BYTES: usize = 48 * 1024 * 1024;
pub const MAX_JPEG_DCT_ROTATION_MEMORY_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImageFormat {
    Png,
    Jpeg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RotationDirection {
    Left90,
    Right90,
}

impl RotationDirection {
    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Left90 => Self::Right90,
            Self::Right90 => Self::Left90,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExifOrientation {
    Normal,
    FlipHorizontal,
    Rotate180,
    FlipVertical,
    Transpose,
    Rotate90Cw,
    Transverse,
    Rotate270Cw,
}

impl ExifOrientation {
    #[must_use]
    pub const fn from_exif_tag(tag: u16) -> Option<Self> {
        match tag {
            1 => Some(Self::Normal),
            2 => Some(Self::FlipHorizontal),
            3 => Some(Self::Rotate180),
            4 => Some(Self::FlipVertical),
            5 => Some(Self::Transpose),
            6 => Some(Self::Rotate90Cw),
            7 => Some(Self::Transverse),
            8 => Some(Self::Rotate270Cw),
            _ => None,
        }
    }

    #[must_use]
    pub const fn to_exif_tag(self) -> u16 {
        match self {
            Self::Normal => 1,
            Self::FlipHorizontal => 2,
            Self::Rotate180 => 3,
            Self::FlipVertical => 4,
            Self::Transpose => 5,
            Self::Rotate90Cw => 6,
            Self::Transverse => 7,
            Self::Rotate270Cw => 8,
        }
    }

    #[must_use]
    pub const fn swaps_dimensions(self) -> bool {
        matches!(
            self,
            Self::Transpose | Self::Rotate90Cw | Self::Transverse | Self::Rotate270Cw
        )
    }

    #[must_use]
    pub const fn oriented_dimensions(self, width: u32, height: u32) -> (u32, u32) {
        if self.swaps_dimensions() {
            (height, width)
        } else {
            (width, height)
        }
    }

    #[must_use]
    pub const fn compose_rotation(self, direction: RotationDirection) -> Self {
        match (self, direction) {
            (Self::Normal, RotationDirection::Right90)
            | (Self::Rotate180, RotationDirection::Left90) => Self::Rotate90Cw,
            (Self::Normal, RotationDirection::Left90)
            | (Self::Rotate180, RotationDirection::Right90) => Self::Rotate270Cw,
            (Self::FlipHorizontal, RotationDirection::Right90)
            | (Self::FlipVertical, RotationDirection::Left90) => Self::Transverse,
            (Self::FlipHorizontal, RotationDirection::Left90)
            | (Self::FlipVertical, RotationDirection::Right90) => Self::Transpose,
            (Self::Transpose, RotationDirection::Right90)
            | (Self::Transverse, RotationDirection::Left90) => Self::FlipHorizontal,
            (Self::Transpose, RotationDirection::Left90)
            | (Self::Transverse, RotationDirection::Right90) => Self::FlipVertical,
            (Self::Rotate90Cw, RotationDirection::Right90)
            | (Self::Rotate270Cw, RotationDirection::Left90) => Self::Rotate180,
            (Self::Rotate90Cw, RotationDirection::Left90)
            | (Self::Rotate270Cw, RotationDirection::Right90) => Self::Normal,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JpegRotationMode {
    LosslessDct,
    LosslessExifOrientation,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageMetadata {
    pub relative_path: String,
    pub format: ImageFormat,
    pub stored_width: u32,
    pub stored_height: u32,
    pub display_width: u32,
    pub display_height: u32,
    pub orientation: ExifOrientation,
    pub file_size_bytes: u64,
    pub revision: u64,
    #[serde(default)]
    pub readonly: bool,
    #[serde(default)]
    pub protection: PathProtection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PreviewRequest {
    pub max_width: u32,
    pub max_height: u32,
}

impl PreviewRequest {
    #[must_use]
    pub const fn new(max_width: u32, max_height: u32) -> Self {
        Self {
            max_width,
            max_height,
        }
    }

    #[must_use]
    pub const fn clamped(self) -> Self {
        Self {
            max_width: clamp_dimension(self.max_width),
            max_height: clamp_dimension(self.max_height),
        }
    }
}

#[must_use]
const fn clamp_dimension(value: u32) -> u32 {
    if value < MIN_PREVIEW_DIMENSION {
        MIN_PREVIEW_DIMENSION
    } else if value > MAX_PREVIEW_DIMENSION {
        MAX_PREVIEW_DIMENSION
    } else {
        value
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImagePreview {
    pub width: u32,
    pub height: u32,
    #[serde(with = "crate::image::base64_serde")]
    #[schemars(with = "String")]
    pub rgba_bytes: Vec<u8>,
    pub source_width: u32,
    pub source_height: u32,
    pub format: ImageFormat,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageChangeEvent {
    pub relative_path: String,
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
    pub file_size_bytes: u64,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageRotationReport {
    pub relative_path: String,
    pub format: ImageFormat,
    pub direction: RotationDirection,
    pub jpeg_rotation_mode: Option<JpegRotationMode>,
    pub width: u32,
    pub height: u32,
    pub orientation: ExifOrientation,
    pub file_size_bytes: u64,
    pub revision: u64,
    pub invalidated_cache_entries: u64,
}

impl ImageRotationReport {
    #[must_use]
    pub fn change_event(&self) -> ImageChangeEvent {
        ImageChangeEvent {
            relative_path: self.relative_path.clone(),
            format: self.format,
            width: self.width,
            height: self.height,
            file_size_bytes: self.file_size_bytes,
            revision: self.revision,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageEngineConfig {
    pub preview_cache_max_bytes: usize,
    pub max_preview_rgba_bytes: usize,
    pub max_png_rotation_rgba_bytes: usize,
    pub max_jpeg_preview_decode_bytes: usize,
    pub max_jpeg_dct_rotation_memory_bytes: usize,
}

impl Default for ImageEngineConfig {
    fn default() -> Self {
        Self {
            preview_cache_max_bytes: DEFAULT_PREVIEW_CACHE_MAX_BYTES,
            max_preview_rgba_bytes: MAX_PREVIEW_RGBA_BYTES,
            max_png_rotation_rgba_bytes: MAX_PNG_ROTATION_RGBA_BYTES,
            max_jpeg_preview_decode_bytes: MAX_JPEG_PREVIEW_DECODE_BYTES,
            max_jpeg_dct_rotation_memory_bytes: MAX_JPEG_DCT_ROTATION_MEMORY_BYTES,
        }
    }
}

#[derive(Debug)]
struct EngineState {
    cache: ImagePreviewCache,
    generations: HashMap<(VolumeId, String), u64>,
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
                generations: HashMap::new(),
            }),
        }
    }

    #[must_use]
    pub const fn config(&self) -> ImageEngineConfig {
        self.config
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
        let mut guard = self.lock_state()?;
        let removed = guard
            .cache
            .invalidate_path_in_volume(volume_id, relative_path);
        let counter = guard
            .generations
            .entry((volume_id.clone(), relative_path.to_owned()))
            .or_insert(0);
        *counter = counter.saturating_add(1);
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
        let mut guard = self.lock_state()?;
        let removed = guard
            .cache
            .invalidate_path_or_prefix_in_volume(volume_id, relative_path);
        if relative_path.is_empty() {
            for ((key_volume, _), counter) in &mut guard.generations {
                if key_volume == volume_id {
                    *counter = counter.saturating_add(1);
                }
            }
            return Ok(removed);
        }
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
        Ok(removed)
    }

    pub fn invalidate_volume(&self, volume_id: &VolumeId) -> Result<usize, ZeexError> {
        let mut guard = self.lock_state()?;
        let removed = guard.cache.invalidate_volume(volume_id);
        guard
            .generations
            .retain(|(key_volume, _), _| key_volume != volume_id);
        Ok(removed)
    }

    pub fn clear_cache(&self) -> Result<(), ZeexError> {
        let mut guard = self.lock_state()?;
        guard.cache.clear();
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
        let format = detect_supported_format(&mut file, canonical_relative)?;
        let generation = self.path_generation(volume_id, canonical_relative)?;
        let revision = compute_file_revision(&file_meta, generation);
        let _ = file
            .seek(SeekFrom::Start(0))
            .map_err(|error| map_fs_error(canonical_relative, &error))?;

        let path_protection = root.path_protection(canonical_relative);
        let protection = if path_protection == PathProtection::None {
            classify_path_protection(canonical_relative, &file_meta)
        } else {
            path_protection
        };
        let readonly = protection != PathProtection::None;

        match format {
            ImageFormat::Png => {
                let header = inspect_png_header(&mut file, canonical_relative)?;
                let (display_width, display_height) = header
                    .orientation
                    .oriented_dimensions(header.width, header.height);
                Ok(ImageMetadata {
                    relative_path: canonical_relative.to_owned(),
                    format,
                    stored_width: header.width,
                    stored_height: header.height,
                    display_width,
                    display_height,
                    orientation: header.orientation,
                    file_size_bytes: file_meta.len(),
                    revision,
                    readonly,
                    protection,
                })
            }
            ImageFormat::Jpeg => {
                let header = inspect_jpeg_header(&mut file, canonical_relative)?;
                let (display_width, display_height) = header
                    .orientation
                    .oriented_dimensions(header.width, header.height);
                Ok(ImageMetadata {
                    relative_path: canonical_relative.to_owned(),
                    format,
                    stored_width: header.width,
                    stored_height: header.height,
                    display_width,
                    display_height,
                    orientation: header.orientation,
                    file_size_bytes: file_meta.len(),
                    revision,
                    readonly,
                    protection,
                })
            }
        }
    }

    pub fn estimate_preview_rgba_bytes(
        &self,
        root: &StorageRoot,
        relative_path: &str,
        request: PreviewRequest,
    ) -> Result<usize, ZeexError> {
        let metadata = self.inspect_image(root, relative_path)?;
        let (target_width, target_height) = transform::compute_preview_dimensions(
            metadata.display_width,
            metadata.display_height,
            request,
            self.config.max_preview_rgba_bytes,
        )?;
        let pixel_bytes = u64::from(target_width)
            .saturating_mul(u64::from(target_height))
            .saturating_mul(4);
        usize::try_from(pixel_bytes).map_err(|_| ZeexError::ImageMemoryLimitExceeded {
            path: metadata.relative_path,
            required_bytes: pixel_bytes,
            limit_bytes: u64::try_from(self.config.max_preview_rgba_bytes).unwrap_or(u64::MAX),
        })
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
        let format = detect_supported_format(&mut file, canonical_relative)?;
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

        let _ = file
            .seek(SeekFrom::Start(0))
            .map_err(|error| map_fs_error(canonical_relative, &error))?;

        let preview = match format {
            ImageFormat::Png => {
                let header = inspect_png_header(&mut file, canonical_relative)?;
                let _ = file
                    .seek(SeekFrom::Start(0))
                    .map_err(|error| map_fs_error(canonical_relative, &error))?;
                let (source_width, source_height) = header
                    .orientation
                    .oriented_dimensions(header.width, header.height);
                let (width, height, rgba_bytes) = decode_png_preview(
                    &mut file,
                    canonical_relative,
                    &header,
                    clamped_request,
                    self.config.max_preview_rgba_bytes,
                )?;
                ImagePreview {
                    width,
                    height,
                    rgba_bytes,
                    source_width,
                    source_height,
                    format,
                    revision,
                }
            }
            ImageFormat::Jpeg => {
                let header = inspect_jpeg_header(&mut file, canonical_relative)?;
                let _ = file
                    .seek(SeekFrom::Start(0))
                    .map_err(|error| map_fs_error(canonical_relative, &error))?;
                let (source_width, source_height) = header
                    .orientation
                    .oriented_dimensions(header.width, header.height);
                let (width, height, rgba_bytes) = decode_jpeg_preview(
                    &mut file,
                    canonical_relative,
                    &header,
                    clamped_request,
                    self.config.max_preview_rgba_bytes,
                    self.config.max_jpeg_preview_decode_bytes,
                )?;
                ImagePreview {
                    width,
                    height,
                    rgba_bytes,
                    source_width,
                    source_height,
                    format,
                    revision,
                }
            }
        };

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
        };

        drop(file);
        let updated_meta = root.atomic_write_bytes_and_metadata(&validated, &output_bytes)?;

        let (invalidated_cache_entries, new_generation) = {
            let mut guard = self.lock_state()?;
            let invalidated = guard
                .cache
                .invalidate_path_in_volume(volume_id, canonical_relative);
            let counter = guard
                .generations
                .entry((volume_id.clone(), canonical_relative.to_owned()))
                .or_insert(0);
            *counter = counter.saturating_add(1);
            (invalidated, *counter)
        };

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

    fn lock_state(&self) -> Result<std::sync::MutexGuard<'_, EngineState>, ZeexError> {
        self.state.lock().map_err(|_| ZeexError::Internal {
            detail: String::from("image engine state lock poisoned"),
        })
    }

    fn path_generation(&self, volume_id: &VolumeId, relative_path: &str) -> Result<u64, ZeexError> {
        let guard = self.lock_state()?;
        Ok(guard
            .generations
            .get(&(volume_id.clone(), relative_path.to_owned()))
            .copied()
            .unwrap_or(0))
    }
}

fn detect_supported_format<R: Read>(
    reader: &mut R,
    reported_path: &str,
) -> Result<ImageFormat, ZeexError> {
    let expected_format = format_from_extension(Path::new(reported_path)).ok_or_else(|| {
        ZeexError::UnsupportedImageFormat {
            path: reported_path.to_owned(),
            reason: String::from(
                "unsupported image format: only .png, .jpeg, and .jpg are supported",
            ),
        }
    })?;

    let mut header_bytes = [0_u8; 8];
    let bytes_read = read_up_to(reader, &mut header_bytes)
        .map_err(|error| map_fs_error(reported_path, &error))?;
    let magic = header_bytes
        .get(..bytes_read)
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("header byte count exceeded buffer length"),
        })?;

    match expected_format {
        ImageFormat::Png => {
            if magic != PNG_SIGNATURE {
                return Err(ZeexError::InvalidImageData {
                    path: reported_path.to_owned(),
                    reason: String::from("file content does not match PNG signature"),
                });
            }
            Ok(ImageFormat::Png)
        }
        ImageFormat::Jpeg => {
            if magic.get(..2) != Some(&JPEG_SOI_SIGNATURE) {
                return Err(ZeexError::InvalidImageData {
                    path: reported_path.to_owned(),
                    reason: String::from("file content does not match JPEG signature"),
                });
            }
            Ok(ImageFormat::Jpeg)
        }
    }
}

fn format_from_extension(path: &Path) -> Option<ImageFormat> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("png") {
        Some(ImageFormat::Png)
    } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
        Some(ImageFormat::Jpeg)
    } else {
        None
    }
}

fn read_up_to<R: Read>(reader: &mut R, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0_usize;
    while total < buffer.len() {
        let Some(slice) = buffer.get_mut(total..) else {
            break;
        };
        match reader.read(slice) {
            Ok(0) => break,
            Ok(count) => total += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(total)
}

fn compute_file_revision(metadata: &CapMetadata, generation: u64) -> u64 {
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

fn map_fs_error(reported_path: &str, error: &std::io::Error) -> ZeexError {
    match error.kind() {
        std::io::ErrorKind::NotFound => ZeexError::NotFound {
            path: reported_path.to_owned(),
        },
        std::io::ErrorKind::PermissionDenied => ZeexError::PermissionDenied {
            path: reported_path.to_owned(),
        },
        std::io::ErrorKind::InvalidInput
        | std::io::ErrorKind::NotADirectory
        | std::io::ErrorKind::IsADirectory => ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: error.to_string(),
        },
        _ => ZeexError::Internal {
            detail: format!("{reported_path}: {error}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::exif::{
        build_minimal_exif_app1_payload, parse_exif_orientation_from_app1,
        update_exif_app1_orientation,
    };
    use crate::image::transform::apply_orientation_to_pixels;

    #[test]
    fn exif_orientation_rotation_composition_forms_reversible_group() {
        let all = [
            ExifOrientation::Normal,
            ExifOrientation::FlipHorizontal,
            ExifOrientation::Rotate180,
            ExifOrientation::FlipVertical,
            ExifOrientation::Transpose,
            ExifOrientation::Rotate90Cw,
            ExifOrientation::Transverse,
            ExifOrientation::Rotate270Cw,
        ];

        for orientation in all {
            assert_eq!(
                orientation
                    .compose_rotation(RotationDirection::Right90)
                    .compose_rotation(RotationDirection::Left90),
                orientation
            );
            assert_eq!(
                orientation
                    .compose_rotation(RotationDirection::Left90)
                    .compose_rotation(RotationDirection::Right90),
                orientation
            );
            let four_right = orientation
                .compose_rotation(RotationDirection::Right90)
                .compose_rotation(RotationDirection::Right90)
                .compose_rotation(RotationDirection::Right90)
                .compose_rotation(RotationDirection::Right90);
            assert_eq!(four_right, orientation);
        }
    }

    #[test]
    fn pixel_orientation_matches_composed_rotations_across_all_eight_states()
    -> Result<(), Box<dyn std::error::Error>> {
        let pixels = vec![10_u8, 20, 30, 40, 50, 60];
        let all = [
            ExifOrientation::Normal,
            ExifOrientation::FlipHorizontal,
            ExifOrientation::Rotate180,
            ExifOrientation::FlipVertical,
            ExifOrientation::Transpose,
            ExifOrientation::Rotate90Cw,
            ExifOrientation::Transverse,
            ExifOrientation::Rotate270Cw,
        ];

        for orientation in all {
            let (w1, h1, oriented) = apply_orientation_to_pixels(&pixels, 3, 2, 1, orientation)?;
            let (w_right_seq, h_right_seq, right_seq) =
                apply_orientation_to_pixels(&oriented, w1, h1, 1, ExifOrientation::Rotate90Cw)?;
            let composed_right = orientation.compose_rotation(RotationDirection::Right90);
            let (w_right_cmp, h_right_cmp, right_cmp) =
                apply_orientation_to_pixels(&pixels, 3, 2, 1, composed_right)?;
            assert_eq!(
                (w_right_seq, h_right_seq, right_seq),
                (w_right_cmp, h_right_cmp, right_cmp)
            );

            let (w_left_seq, h_left_seq, left_seq) =
                apply_orientation_to_pixels(&oriented, w1, h1, 1, ExifOrientation::Rotate270Cw)?;
            let composed_left = orientation.compose_rotation(RotationDirection::Left90);
            let (w_left_cmp, h_left_cmp, left_cmp) =
                apply_orientation_to_pixels(&pixels, 3, 2, 1, composed_left)?;
            assert_eq!(
                (w_left_seq, h_left_seq, left_seq),
                (w_left_cmp, h_left_cmp, left_cmp)
            );
        }

        Ok(())
    }

    #[test]
    fn exif_app1_updater_updates_in_place_and_relocates_when_tag_missing() {
        let minimal = build_minimal_exif_app1_payload(ExifOrientation::Rotate90Cw);
        assert_eq!(
            parse_exif_orientation_from_app1(&minimal),
            Some(ExifOrientation::Rotate90Cw)
        );
        let updated = update_exif_app1_orientation(&minimal, ExifOrientation::Rotate270Cw);
        assert_eq!(
            updated
                .as_deref()
                .and_then(parse_exif_orientation_from_app1),
            Some(ExifOrientation::Rotate270Cw)
        );

        let mut big_endian_no_orientation = Vec::new();
        big_endian_no_orientation.extend_from_slice(b"Exif\0\0");
        big_endian_no_orientation.extend_from_slice(b"MM");
        big_endian_no_orientation.extend_from_slice(&0x002A_u16.to_be_bytes());
        big_endian_no_orientation.extend_from_slice(&8_u32.to_be_bytes());
        big_endian_no_orientation.extend_from_slice(&1_u16.to_be_bytes());
        big_endian_no_orientation.extend_from_slice(&0x010F_u16.to_be_bytes());
        big_endian_no_orientation.extend_from_slice(&2_u16.to_be_bytes());
        big_endian_no_orientation.extend_from_slice(&4_u32.to_be_bytes());
        big_endian_no_orientation.extend_from_slice(b"ZEX\0");
        big_endian_no_orientation.extend_from_slice(&0_u32.to_be_bytes());

        assert_eq!(
            parse_exif_orientation_from_app1(&big_endian_no_orientation),
            None
        );
        let relocated =
            update_exif_app1_orientation(&big_endian_no_orientation, ExifOrientation::Rotate180);
        assert_eq!(
            relocated
                .as_deref()
                .and_then(parse_exif_orientation_from_app1),
            Some(ExifOrientation::Rotate180)
        );
    }
}
