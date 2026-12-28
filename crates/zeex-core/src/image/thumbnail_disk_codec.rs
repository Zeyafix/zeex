use std::io::Cursor;
use std::time::UNIX_EPOCH;

use cap_std::fs::Metadata as CapMetadata;
use image_webp::WebPDecoder;
use png::{BitDepth, ColorType, Compression, Decoder, Encoder, Limits, Transformations};
use serde::{Deserialize, Serialize};

use crate::fs::VolumeId;
use crate::image::{MAX_THUMBNAIL_DIMENSION, MAX_THUMBNAIL_RGBA_BYTES};
use crate::text::hash_bytes_hex;

pub const DEFAULT_THUMBNAIL_WEBP_QUALITY: u8 = 80;
const MAX_CACHED_DECODE_BYTES: usize = MAX_THUMBNAIL_RGBA_BYTES * 2;
const PNG_STREAM_LIMIT_BYTES: usize = 2 * 1024 * 1024;

pub trait ThumbnailEncoderProvider: Send + Sync + std::fmt::Debug {
    fn encode_lossy_webp(
        &self,
        width: u32,
        height: u32,
        rgba_bytes: &[u8],
        quality: u8,
    ) -> Option<Vec<u8>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThumbnailDiskFormat {
    Png,
    Webp,
}

impl ThumbnailDiskFormat {
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Webp => "webp",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceFingerprint {
    pub size_bytes: u64,
    pub modified_secs: u64,
    pub modified_nanos: u32,
}

impl SourceFingerprint {
    #[must_use]
    pub fn from_cap_metadata(metadata: &CapMetadata) -> Self {
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.into_std().duration_since(UNIX_EPOCH).ok());
        Self {
            size_bytes: metadata.len(),
            modified_secs: modified.map_or(0, |d| d.as_secs()),
            modified_nanos: modified.map_or(0, |d| d.subsec_nanos()),
        }
    }
}

#[must_use]
pub(crate) fn relative_cache_file_name(
    volume_id: &VolumeId,
    relative_path: &str,
    max_size: u32,
    format: ThumbnailDiskFormat,
) -> (String, String) {
    let raw = format!("{}|{}|{}", volume_id.as_str(), relative_path, max_size);
    let hex = hash_bytes_hex(raw.as_bytes());
    let shard = hex.get(0..2).unwrap_or("00").to_owned();
    let ext = format.extension();
    let file_rel = format!("{shard}/{hex}.{ext}");
    (shard, file_rel)
}

#[must_use]
pub(crate) fn is_valid_webp_payload(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && bytes.get(0..4) == Some(b"RIFF") && bytes.get(8..12) == Some(b"WEBP")
}

pub(crate) fn encode_thumbnail_payload(
    encoder: Option<&dyn ThumbnailEncoderProvider>,
    width: u32,
    height: u32,
    rgba_bytes: &[u8],
) -> Option<(ThumbnailDiskFormat, Vec<u8>)> {
    if !validate_rgba_dimensions(width, height, rgba_bytes.len()) {
        return None;
    }
    if let Some(provider) = encoder
        && let Some(webp) =
            provider.encode_lossy_webp(width, height, rgba_bytes, DEFAULT_THUMBNAIL_WEBP_QUALITY)
        && is_valid_webp_payload(&webp)
    {
        return Some((ThumbnailDiskFormat::Webp, webp));
    }
    encode_png_fast(width, height, rgba_bytes).map(|bytes| (ThumbnailDiskFormat::Png, bytes))
}

pub(crate) fn decode_thumbnail_payload(
    format: ThumbnailDiskFormat,
    bytes: &[u8],
) -> Option<(u32, u32, Vec<u8>)> {
    match format {
        ThumbnailDiskFormat::Png => decode_png_rgba(bytes),
        ThumbnailDiskFormat::Webp => decode_webp_rgba(bytes),
    }
}

fn validate_rgba_dimensions(width: u32, height: u32, rgba_len: usize) -> bool {
    if width == 0
        || height == 0
        || width > MAX_THUMBNAIL_DIMENSION
        || height > MAX_THUMBNAIL_DIMENSION
    {
        return false;
    }
    let expected = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|px| px.checked_mul(4));
    expected.is_some_and(|len| len <= MAX_THUMBNAIL_RGBA_BYTES && len == rgba_len)
}

fn encode_png_fast(width: u32, height: u32, rgba_bytes: &[u8]) -> Option<Vec<u8>> {
    let has_transparency = rgba_bytes
        .as_chunks::<4>()
        .0
        .iter()
        .any(|&[_, _, _, a]| a != 255);
    let mut out = Vec::new();
    let mut encoder = Encoder::new(&mut out, width, height);
    encoder.set_depth(BitDepth::Eight);
    encoder.set_compression(Compression::Fast);
    if has_transparency {
        encoder.set_color(ColorType::Rgba);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(rgba_bytes).ok()?;
    } else {
        encoder.set_color(ColorType::Rgb);
        let pixel_count = rgba_bytes.len() / 4;
        let mut rgb = Vec::with_capacity(pixel_count.saturating_mul(3));
        for &[r, g, b, _] in rgba_bytes.as_chunks::<4>().0 {
            rgb.extend_from_slice(&[r, g, b]);
        }
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&rgb).ok()?;
    }
    Some(out)
}

fn decode_png_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = Decoder::new_with_limits(
        Cursor::new(bytes),
        Limits {
            bytes: PNG_STREAM_LIMIT_BYTES,
        },
    );
    decoder.set_transformations(Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let (color_type, bit_depth) = reader.output_color_type();
    if bit_depth != BitDepth::Eight {
        return None;
    }
    let buf_size = reader.output_buffer_size()?;
    if buf_size > MAX_CACHED_DECODE_BYTES {
        return None;
    }
    let mut buf = vec![0_u8; buf_size];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.width == 0
        || info.height == 0
        || info.width > MAX_THUMBNAIL_DIMENSION
        || info.height > MAX_THUMBNAIL_DIMENSION
    {
        return None;
    }
    let raw = buf.get(..info.buffer_size())?;
    let rgba = expand_to_rgba(raw, color_type, info.width, info.height)?;
    validate_rgba_dimensions(info.width, info.height, rgba.len()).then_some((
        info.width,
        info.height,
        rgba,
    ))
}

fn expand_to_rgba(raw: &[u8], color_type: ColorType, width: u32, height: u32) -> Option<Vec<u8>> {
    let pixels = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?;
    let out_len = pixels.checked_mul(4)?;
    if out_len > MAX_THUMBNAIL_RGBA_BYTES {
        return None;
    }
    match color_type {
        ColorType::Rgba => (raw.len() == out_len).then(|| raw.to_vec()),
        ColorType::Rgb => {
            if raw.len() != pixels.checked_mul(3)? {
                return None;
            }
            let mut rgba = Vec::with_capacity(out_len);
            for &[r, g, b] in raw.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
            Some(rgba)
        }
        ColorType::Grayscale => {
            if raw.len() != pixels {
                return None;
            }
            let mut rgba = Vec::with_capacity(out_len);
            for &g in raw {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
            Some(rgba)
        }
        ColorType::GrayscaleAlpha => {
            if raw.len() != pixels.checked_mul(2)? {
                return None;
            }
            let mut rgba = Vec::with_capacity(out_len);
            for &[g, a] in raw.as_chunks::<2>().0 {
                rgba.extend_from_slice(&[g, g, g, a]);
            }
            Some(rgba)
        }
        ColorType::Indexed => None,
    }
}

fn decode_webp_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if !is_valid_webp_payload(bytes) {
        return None;
    }
    let mut decoder = WebPDecoder::new(Cursor::new(bytes)).ok()?;
    decoder.set_memory_limit(MAX_CACHED_DECODE_BYTES);
    let (width, height) = decoder.dimensions();
    if width == 0
        || height == 0
        || width > MAX_THUMBNAIL_DIMENSION
        || height > MAX_THUMBNAIL_DIMENSION
    {
        return None;
    }
    let has_alpha = decoder.has_alpha();
    let buf_size = decoder.output_buffer_size()?;
    if buf_size > MAX_CACHED_DECODE_BYTES {
        return None;
    }
    let mut raw = vec![0_u8; buf_size];
    decoder.read_image(&mut raw).ok()?;
    let color_type = if has_alpha {
        ColorType::Rgba
    } else {
        ColorType::Rgb
    };
    let rgba = expand_to_rgba(&raw, color_type, width, height)?;
    validate_rgba_dimensions(width, height, rgba.len()).then_some((width, height, rgba))
}
