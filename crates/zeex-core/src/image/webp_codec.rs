use std::io::{BufReader, Read, Seek};

use image_webp::{DecodingError, LoopCount, WebPDecoder};

use crate::contracts::ZeexError;
use crate::image::exif::{parse_exif_orientation_from_app1, parse_exif_orientation_from_tiff};
use crate::image::transform::{
    apply_orientation_to_pixels, compute_animation_dimensions, compute_preview_dimensions,
    downsample_rgba_box,
};
use crate::image::{ExifOrientation, ImageAnimationFrame, PreviewRequest, clamp_frame_delay_ms};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WebpHeaderInfo {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) has_alpha: bool,
    pub(crate) is_animated: bool,
    pub(crate) frame_count: u32,
    pub(crate) loop_count: Option<u32>,
    pub(crate) orientation: ExifOrientation,
}

#[derive(Debug)]
pub(crate) struct DecodedWebpAnimation {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) source_width: u32,
    pub(crate) source_height: u32,
    pub(crate) total_frame_count: u32,
    pub(crate) loop_count: Option<u32>,
    pub(crate) truncated: bool,
    pub(crate) static_fallback: bool,
    pub(crate) frames: Vec<ImageAnimationFrame>,
}

fn webp_error(reported_path: &str, detail: impl Into<String>) -> ZeexError {
    ZeexError::InvalidImageData {
        path: reported_path.to_owned(),
        reason: detail.into(),
    }
}

fn webp_memory_error(reported_path: &str, required_bytes: u64, limit_bytes: u64) -> ZeexError {
    ZeexError::ImageMemoryLimitExceeded {
        path: reported_path.to_owned(),
        required_bytes,
        limit_bytes,
    }
}

fn map_webp_decoding_error(
    reported_path: &str,
    error: &DecodingError,
    limit_bytes: usize,
) -> ZeexError {
    match error {
        DecodingError::MemoryLimitExceeded | DecodingError::ImageTooLarge => webp_memory_error(
            reported_path,
            u64::try_from(limit_bytes)
                .unwrap_or(u64::MAX)
                .saturating_add(1),
            u64::try_from(limit_bytes).unwrap_or(u64::MAX),
        ),
        _ => webp_error(reported_path, format!("corrupt WebP image: {error}")),
    }
}

pub(crate) fn is_webp_signature(magic: &[u8]) -> bool {
    magic.get(0..4) == Some(b"RIFF") && magic.get(8..12) == Some(b"WEBP")
}

pub(crate) fn inspect_webp_header<R: Read + Seek>(
    source: R,
    reported_path: &str,
    max_decode_bytes: usize,
) -> Result<WebpHeaderInfo, ZeexError> {
    let mut decoder = WebPDecoder::new(BufReader::new(source))
        .map_err(|error| map_webp_decoding_error(reported_path, &error, max_decode_bytes))?;
    decoder.set_memory_limit(max_decode_bytes);
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Err(webp_error(
            reported_path,
            "WebP dimensions must be non-zero",
        ));
    }
    let has_alpha = decoder.has_alpha();
    let is_animated = decoder.is_animated();
    let raw_frames = if is_animated {
        decoder.num_frames().max(1)
    } else {
        1
    };
    let loop_count = match decoder.loop_count() {
        LoopCount::Forever => None,
        LoopCount::Times(count) => Some(u32::from(count.get())),
    };
    let orientation = decoder
        .exif_metadata()
        .ok()
        .flatten()
        .and_then(|exif| {
            parse_exif_orientation_from_tiff(&exif)
                .or_else(|| parse_exif_orientation_from_app1(&exif))
        })
        .unwrap_or(ExifOrientation::Normal);

    Ok(WebpHeaderInfo {
        width,
        height,
        has_alpha,
        is_animated: is_animated && raw_frames > 1,
        frame_count: raw_frames,
        loop_count,
        orientation,
    })
}

fn convert_webp_buffer_to_rgba(
    raw: &[u8],
    width: u32,
    height: u32,
    has_alpha: bool,
) -> Result<Vec<u8>, ZeexError> {
    let pixels = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("WebP pixel count overflow"),
        })?;
    if has_alpha {
        let expected = pixels.checked_mul(4).ok_or_else(|| ZeexError::Internal {
            detail: String::from("WebP RGBA buffer size overflow"),
        })?;
        if raw.len() != expected {
            return Err(ZeexError::Internal {
                detail: String::from("decoded WebP RGBA length mismatch"),
            });
        }
        return Ok(raw.to_vec());
    }
    let expected = pixels.checked_mul(3).ok_or_else(|| ZeexError::Internal {
        detail: String::from("WebP RGB buffer size overflow"),
    })?;
    if raw.len() != expected {
        return Err(ZeexError::Internal {
            detail: String::from("decoded WebP RGB length mismatch"),
        });
    }
    let out_len = pixels.checked_mul(4).ok_or_else(|| ZeexError::Internal {
        detail: String::from("WebP RGBA buffer size overflow"),
    })?;
    let mut rgba = Vec::with_capacity(out_len);
    for &[r, g, b] in raw.as_chunks::<3>().0 {
        rgba.extend_from_slice(&[r, g, b, 255]);
    }
    Ok(rgba)
}

fn check_webp_decode_buffer_size(
    decoder: &WebPDecoder<BufReader<impl Read + Seek>>,
    reported_path: &str,
    max_decode_bytes: usize,
) -> Result<usize, ZeexError> {
    let limit_u64 = u64::try_from(max_decode_bytes).unwrap_or(u64::MAX);
    let required = decoder
        .output_buffer_size()
        .ok_or_else(|| webp_memory_error(reported_path, u64::MAX, limit_u64))?;
    if required > max_decode_bytes {
        return Err(webp_memory_error(
            reported_path,
            u64::try_from(required).unwrap_or(u64::MAX),
            limit_u64,
        ));
    }
    Ok(required)
}

pub(crate) fn decode_webp_preview<R: Read + Seek>(
    source: R,
    reported_path: &str,
    header: &WebpHeaderInfo,
    request: PreviewRequest,
    max_rgba_bytes: usize,
    max_decode_bytes: usize,
) -> Result<(u32, u32, Vec<u8>), ZeexError> {
    let (display_w, display_h) = header
        .orientation
        .oriented_dimensions(header.width, header.height);
    let (target_w, target_h) =
        compute_preview_dimensions(display_w, display_h, request, max_rgba_bytes)?;
    let (pre_w, pre_h) = if header.orientation.swaps_dimensions() {
        (target_h, target_w)
    } else {
        (target_w, target_h)
    };

    let mut decoder = WebPDecoder::new(BufReader::new(source))
        .map_err(|error| map_webp_decoding_error(reported_path, &error, max_decode_bytes))?;
    decoder.set_memory_limit(max_decode_bytes);
    let buf_size = check_webp_decode_buffer_size(&decoder, reported_path, max_decode_bytes)?;
    let mut raw = vec![0_u8; buf_size];
    decoder
        .read_image(&mut raw)
        .map_err(|error| map_webp_decoding_error(reported_path, &error, max_decode_bytes))?;

    let full_rgba =
        convert_webp_buffer_to_rgba(&raw, header.width, header.height, header.has_alpha)?;
    let pre_rgba = downsample_rgba_box(&full_rgba, header.width, header.height, pre_w, pre_h)?;
    apply_orientation_to_pixels(&pre_rgba, pre_w, pre_h, 4, header.orientation)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_webp_animation<R: Read + Seek>(
    source: R,
    reported_path: &str,
    header: &WebpHeaderInfo,
    request: PreviewRequest,
    reduced_motion: bool,
    max_preview_rgba_bytes: usize,
    max_decode_bytes: usize,
    max_animation_total_rgba_bytes: usize,
    max_animation_frames: u32,
) -> Result<DecodedWebpAnimation, ZeexError> {
    let (display_w, display_h) = header
        .orientation
        .oriented_dimensions(header.width, header.height);

    if reduced_motion || !header.is_animated {
        let (width, height, rgba_bytes) = decode_webp_preview(
            source,
            reported_path,
            header,
            request,
            max_preview_rgba_bytes,
            max_decode_bytes,
        )?;
        return Ok(DecodedWebpAnimation {
            width,
            height,
            source_width: display_w,
            source_height: display_h,
            total_frame_count: header.frame_count,
            loop_count: header.loop_count,
            truncated: header.is_animated,
            static_fallback: header.is_animated,
            frames: vec![ImageAnimationFrame {
                rgba_bytes,
                delay_ms: clamp_frame_delay_ms(0),
            }],
        });
    }

    let capped_frames = header.frame_count.min(max_animation_frames.max(1));
    let (target_w, target_h) = compute_animation_dimensions(
        display_w,
        display_h,
        request,
        capped_frames,
        max_animation_total_rgba_bytes,
    )?;
    let (frames, mut truncated) = decode_webp_animation_frames(
        source,
        reported_path,
        header,
        (target_w, target_h),
        capped_frames,
        max_decode_bytes,
        max_animation_total_rgba_bytes,
    )?;
    if frames.is_empty() {
        return Err(webp_error(
            reported_path,
            "animated WebP contains no decodable frames",
        ));
    }

    let decoded_count = u32::try_from(frames.len()).unwrap_or(u32::MAX);
    if decoded_count < header.frame_count {
        truncated = true;
    }
    let static_fallback = header.is_animated && frames.len() <= 1;

    Ok(DecodedWebpAnimation {
        width: target_w,
        height: target_h,
        source_width: display_w,
        source_height: display_h,
        total_frame_count: header.frame_count,
        loop_count: header.loop_count,
        truncated,
        static_fallback,
        frames,
    })
}

fn decode_webp_animation_frames<R: Read + Seek>(
    source: R,
    reported_path: &str,
    header: &WebpHeaderInfo,
    target_dims: (u32, u32),
    capped_frames: u32,
    max_decode_bytes: usize,
    max_animation_total_rgba_bytes: usize,
) -> Result<(Vec<ImageAnimationFrame>, bool), ZeexError> {
    let (target_w, target_h) = target_dims;
    let (pre_w, pre_h) = if header.orientation.swaps_dimensions() {
        (target_h, target_w)
    } else {
        (target_w, target_h)
    };
    let frame_rgba_len = usize::try_from(target_w)
        .ok()
        .and_then(|w| {
            usize::try_from(target_h)
                .ok()
                .and_then(|h| w.checked_mul(h))
        })
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("WebP animation frame buffer overflow"),
        })?;

    let mut decoder = WebPDecoder::new(BufReader::new(source))
        .map_err(|error| map_webp_decoding_error(reported_path, &error, max_decode_bytes))?;
    decoder.set_memory_limit(max_decode_bytes);
    let buf_size = check_webp_decode_buffer_size(&decoder, reported_path, max_decode_bytes)?;
    let mut raw = vec![0_u8; buf_size];

    let mut frames = Vec::new();
    let mut used_bytes = 0_usize;
    let mut truncated = false;

    for _ in 0..capped_frames {
        if !frames.is_empty()
            && used_bytes.saturating_add(frame_rgba_len) > max_animation_total_rgba_bytes
        {
            truncated = true;
            break;
        }
        let delay_ms = match decoder.read_frame(&mut raw) {
            Ok(delay) => clamp_frame_delay_ms(delay),
            Err(DecodingError::NoMoreFrames) => break,
            Err(error) => {
                return Err(map_webp_decoding_error(
                    reported_path,
                    &error,
                    max_decode_bytes,
                ));
            }
        };
        let full_rgba =
            convert_webp_buffer_to_rgba(&raw, header.width, header.height, header.has_alpha)?;
        let pre_rgba = downsample_rgba_box(&full_rgba, header.width, header.height, pre_w, pre_h)?;
        let (_, _, oriented) =
            apply_orientation_to_pixels(&pre_rgba, pre_w, pre_h, 4, header.orientation)?;
        used_bytes = used_bytes.saturating_add(oriented.len());
        frames.push(ImageAnimationFrame {
            rgba_bytes: oriented,
            delay_ms,
        });
    }

    Ok((frames, truncated))
}
