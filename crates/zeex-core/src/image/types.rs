use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::fs::PathProtection;

pub const DEFAULT_PREVIEW_CACHE_MAX_BYTES: usize = 24 * 1024 * 1024;
pub const MIN_PREVIEW_DIMENSION: u32 = 1;
pub const MAX_PREVIEW_DIMENSION: u32 = 4_096;
pub const MAX_PREVIEW_RGBA_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_PNG_ROTATION_RGBA_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_JPEG_PREVIEW_DECODE_BYTES: usize = 48 * 1024 * 1024;
pub const MAX_JPEG_DCT_ROTATION_MEMORY_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_WEBP_DECODE_BYTES: usize = 48 * 1024 * 1024;
pub const MAX_GIF_DECODE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_HEIF_DECODE_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_HEIF_CANVAS_PIXELS: u64 = 250_000_000;
pub const MAX_HEIF_SINGLE_DECODE_PIXELS: u64 = 16_000_000;
pub const MAX_SVG_FILE_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_SVG_XML_DEPTH: u32 = 64;
pub const MAX_SVG_ELEMENTS: usize = 10_000;
pub const MAX_SVG_USE_ELEMENTS: usize = 256;
pub const MAX_SVG_FILTER_ELEMENTS: usize = 128;
pub const MAX_ANIMATION_FRAMES: u32 = 60;
pub const MAX_ANIMATION_TOTAL_RGBA_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_ANIMATION_PREVIEW_DIMENSION: u32 = 800;
pub const MIN_ANIMATION_FRAME_DELAY_MS: u32 = 20;
pub const DEFAULT_ANIMATION_FRAME_DELAY_MS: u32 = 100;
pub const MAX_ANIMATION_FRAME_DELAY_MS: u32 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImageFormat {
    Png,
    Jpeg,
    Webp,
    Avif,
    Heif,
    Gif,
    Svg,
}

impl ImageFormat {
    #[must_use]
    pub fn from_extension(ext: &str) -> Option<Self> {
        if ext.eq_ignore_ascii_case("png") {
            Some(Self::Png)
        } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
            Some(Self::Jpeg)
        } else if ext.eq_ignore_ascii_case("webp") {
            Some(Self::Webp)
        } else if ext.eq_ignore_ascii_case("avif") {
            Some(Self::Avif)
        } else if ext.eq_ignore_ascii_case("heif") || ext.eq_ignore_ascii_case("heic") {
            Some(Self::Heif)
        } else if ext.eq_ignore_ascii_case("gif") {
            Some(Self::Gif)
        } else if ext.eq_ignore_ascii_case("svg") {
            Some(Self::Svg)
        } else {
            None
        }
    }

    #[must_use]
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        Self::from_extension(ext)
    }

    #[must_use]
    pub const fn supports_lossless_rotation(self) -> bool {
        matches!(self, Self::Png | Self::Jpeg)
    }

    #[must_use]
    pub const fn is_vector(self) -> bool {
        matches!(self, Self::Svg)
    }

    #[must_use]
    pub const fn supports_animation(self) -> bool {
        matches!(self, Self::Gif | Self::Webp)
    }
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

const fn default_frame_count() -> u32 {
    1
}

#[allow(clippy::struct_excessive_bools)]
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
    #[serde(default)]
    pub supports_lossless_rotation: bool,
    #[serde(default)]
    pub is_animated: bool,
    #[serde(default)]
    pub is_vector: bool,
    #[serde(default = "default_frame_count")]
    pub frame_count: u32,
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
pub struct ImageAnimationFrame {
    #[serde(with = "crate::image::base64_serde")]
    #[schemars(with = "String")]
    pub rgba_bytes: Vec<u8>,
    pub delay_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageAnimation {
    pub width: u32,
    pub height: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub format: ImageFormat,
    pub revision: u64,
    pub total_frame_count: u32,
    pub loop_count: Option<u32>,
    pub truncated: bool,
    pub static_fallback: bool,
    pub frames: Vec<ImageAnimationFrame>,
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
    pub max_webp_decode_bytes: usize,
    pub max_gif_decode_bytes: usize,
    pub max_heif_decode_bytes: usize,
    pub max_svg_file_bytes: u64,
    pub max_animation_total_rgba_bytes: usize,
    pub max_animation_frames: u32,
}

impl Default for ImageEngineConfig {
    fn default() -> Self {
        Self {
            preview_cache_max_bytes: DEFAULT_PREVIEW_CACHE_MAX_BYTES,
            max_preview_rgba_bytes: MAX_PREVIEW_RGBA_BYTES,
            max_png_rotation_rgba_bytes: MAX_PNG_ROTATION_RGBA_BYTES,
            max_jpeg_preview_decode_bytes: MAX_JPEG_PREVIEW_DECODE_BYTES,
            max_jpeg_dct_rotation_memory_bytes: MAX_JPEG_DCT_ROTATION_MEMORY_BYTES,
            max_webp_decode_bytes: MAX_WEBP_DECODE_BYTES,
            max_gif_decode_bytes: MAX_GIF_DECODE_BYTES,
            max_heif_decode_bytes: MAX_HEIF_DECODE_BYTES,
            max_svg_file_bytes: MAX_SVG_FILE_BYTES,
            max_animation_total_rgba_bytes: MAX_ANIMATION_TOTAL_RGBA_BYTES,
            max_animation_frames: MAX_ANIMATION_FRAMES,
        }
    }
}

#[must_use]
pub(crate) fn clamp_frame_delay_ms(raw_ms: u32) -> u32 {
    if raw_ms == 0 {
        DEFAULT_ANIMATION_FRAME_DELAY_MS
    } else {
        raw_ms.clamp(MIN_ANIMATION_FRAME_DELAY_MS, MAX_ANIMATION_FRAME_DELAY_MS)
    }
}
