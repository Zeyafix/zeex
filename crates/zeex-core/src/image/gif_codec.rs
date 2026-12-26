use std::io::{BufReader, Read, Seek};
use std::num::NonZeroU64;

use gif::{ColorOutput, DecodeOptions, DecodingError, DisposalMethod, MemoryLimit, Repeat};

use crate::contracts::ZeexError;
use crate::image::transform::{
    compute_animation_dimensions, compute_preview_dimensions, downsample_rgba_box,
};
use crate::image::{ImageAnimationFrame, PreviewRequest, clamp_frame_delay_ms};

const MAX_GIF_INSPECT_FRAMES: u32 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GifHeaderInfo {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) is_animated: bool,
    pub(crate) frame_count: u32,
    pub(crate) loop_count: Option<u32>,
}

#[derive(Debug)]
pub(crate) struct DecodedGifAnimation {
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

fn gif_error(reported_path: &str, detail: impl Into<String>) -> ZeexError {
    ZeexError::InvalidImageData {
        path: reported_path.to_owned(),
        reason: detail.into(),
    }
}

fn gif_memory_error(reported_path: &str, required_bytes: u64, limit_bytes: u64) -> ZeexError {
    ZeexError::ImageMemoryLimitExceeded {
        path: reported_path.to_owned(),
        required_bytes,
        limit_bytes,
    }
}

fn map_gif_error(reported_path: &str, error: &DecodingError, limit_bytes: usize) -> ZeexError {
    let text = error.to_string();
    if text.contains("memory limit") || text.contains("Out of memory") {
        let limit_u64 = u64::try_from(limit_bytes).unwrap_or(u64::MAX);
        return gif_memory_error(reported_path, limit_u64.saturating_add(1), limit_u64);
    }
    gif_error(reported_path, format!("corrupt GIF image: {error}"))
}

pub(crate) fn is_gif_signature(magic: &[u8]) -> bool {
    matches!(magic.get(0..6), Some(b"GIF87a" | b"GIF89a"))
}

fn build_decode_options(max_decode_bytes: usize, skip_frames: bool) -> DecodeOptions {
    let mut options = DecodeOptions::new();
    options.set_color_output(ColorOutput::RGBA);
    options.check_frame_consistency(true);
    options.skip_frame_decoding(skip_frames);
    let limit = u64::try_from(max_decode_bytes)
        .ok()
        .and_then(NonZeroU64::new)
        .unwrap_or(NonZeroU64::MIN);
    options.set_memory_limit(MemoryLimit::Bytes(limit));
    options
}

pub(crate) fn inspect_gif_header<R: Read + Seek>(
    source: R,
    reported_path: &str,
    max_decode_bytes: usize,
) -> Result<GifHeaderInfo, ZeexError> {
    let options = build_decode_options(max_decode_bytes, true);
    let mut decoder = options
        .read_info(BufReader::new(source))
        .map_err(|error| map_gif_error(reported_path, &error, max_decode_bytes))?;
    let width = u32::from(decoder.width());
    let height = u32::from(decoder.height());
    if width == 0 || height == 0 {
        return Err(gif_error(reported_path, "GIF dimensions must be non-zero"));
    }

    let mut frame_count = 0_u32;
    while frame_count < MAX_GIF_INSPECT_FRAMES {
        match decoder.read_next_frame() {
            Ok(Some(_)) => frame_count = frame_count.saturating_add(1),
            Ok(None) => break,
            Err(error) => return Err(map_gif_error(reported_path, &error, max_decode_bytes)),
        }
    }
    if frame_count == 0 {
        return Err(gif_error(reported_path, "GIF contains no image frames"));
    }

    let loop_count = match decoder.repeat() {
        Repeat::Infinite => None,
        Repeat::Finite(count) => Some(u32::from(count)),
    };

    Ok(GifHeaderInfo {
        width,
        height,
        is_animated: frame_count > 1,
        frame_count,
        loop_count,
    })
}

fn check_gif_canvas_bytes(
    width: u32,
    height: u32,
    reported_path: &str,
    max_decode_bytes: usize,
) -> Result<usize, ZeexError> {
    let limit_u64 = u64::try_from(max_decode_bytes).unwrap_or(u64::MAX);
    let required_u64 = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| gif_memory_error(reported_path, u64::MAX, limit_u64))?;
    if required_u64 > limit_u64 {
        return Err(gif_memory_error(reported_path, required_u64, limit_u64));
    }
    usize::try_from(required_u64)
        .map_err(|_| gif_memory_error(reported_path, required_u64, limit_u64))
}

fn composite_gif_frame(
    canvas: &mut [u8],
    canvas_w: usize,
    canvas_h: usize,
    frame: &gif::Frame<'_>,
) {
    let left = usize::from(frame.left);
    let top = usize::from(frame.top);
    let fw = usize::from(frame.width);
    let fh = usize::from(frame.height);
    let src = frame.buffer.as_ref();

    for row in 0..fh {
        let dst_y = top.saturating_add(row);
        if dst_y >= canvas_h {
            break;
        }
        for col in 0..fw {
            let dst_x = left.saturating_add(col);
            if dst_x >= canvas_w {
                break;
            }
            let src_idx = (row * fw + col) * 4;
            let dst_idx = (dst_y * canvas_w + dst_x) * 4;
            if let Some(&[r, g, b, a]) = src.get(src_idx..src_idx + 4)
                && a > 0
                && let Some(target) = canvas.get_mut(dst_idx..dst_idx + 4)
            {
                target.copy_from_slice(&[r, g, b, a]);
            }
        }
    }
}

fn clear_gif_frame_rect(
    canvas: &mut [u8],
    canvas_w: usize,
    canvas_h: usize,
    frame: &gif::Frame<'_>,
) {
    let left = usize::from(frame.left);
    let top = usize::from(frame.top);
    let fw = usize::from(frame.width);
    let fh = usize::from(frame.height);

    for row in 0..fh {
        let dst_y = top.saturating_add(row);
        if dst_y >= canvas_h {
            break;
        }
        for col in 0..fw {
            let dst_x = left.saturating_add(col);
            if dst_x >= canvas_w {
                break;
            }
            let dst_idx = (dst_y * canvas_w + dst_x) * 4;
            if let Some(target) = canvas.get_mut(dst_idx..dst_idx + 4) {
                target.copy_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
}

pub(crate) fn decode_gif_preview<R: Read + Seek>(
    source: R,
    reported_path: &str,
    header: &GifHeaderInfo,
    request: PreviewRequest,
    max_rgba_bytes: usize,
    max_decode_bytes: usize,
) -> Result<(u32, u32, Vec<u8>), ZeexError> {
    let (target_w, target_h) =
        compute_preview_dimensions(header.width, header.height, request, max_rgba_bytes)?;
    let canvas_len =
        check_gif_canvas_bytes(header.width, header.height, reported_path, max_decode_bytes)?;

    let options = build_decode_options(max_decode_bytes, false);
    let mut decoder = options
        .read_info(BufReader::new(source))
        .map_err(|error| map_gif_error(reported_path, &error, max_decode_bytes))?;
    let Some(frame) = decoder
        .read_next_frame()
        .map_err(|error| map_gif_error(reported_path, &error, max_decode_bytes))?
    else {
        return Err(gif_error(reported_path, "GIF contains no image frames"));
    };

    let canvas_w = usize::try_from(header.width).map_err(|_| ZeexError::Internal {
        detail: String::from("GIF width exceeds addressable memory"),
    })?;
    let canvas_h = usize::try_from(header.height).map_err(|_| ZeexError::Internal {
        detail: String::from("GIF height exceeds addressable memory"),
    })?;
    let mut canvas = vec![0_u8; canvas_len];
    composite_gif_frame(&mut canvas, canvas_w, canvas_h, frame);

    let rgba = downsample_rgba_box(&canvas, header.width, header.height, target_w, target_h)?;
    Ok((target_w, target_h, rgba))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_gif_animation<R: Read + Seek>(
    source: R,
    reported_path: &str,
    header: &GifHeaderInfo,
    request: PreviewRequest,
    reduced_motion: bool,
    max_preview_rgba_bytes: usize,
    max_decode_bytes: usize,
    max_animation_total_rgba_bytes: usize,
    max_animation_frames: u32,
) -> Result<DecodedGifAnimation, ZeexError> {
    if reduced_motion || !header.is_animated {
        let (width, height, rgba_bytes) = decode_gif_preview(
            source,
            reported_path,
            header,
            request,
            max_preview_rgba_bytes,
            max_decode_bytes,
        )?;
        return Ok(DecodedGifAnimation {
            width,
            height,
            source_width: header.width,
            source_height: header.height,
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
        header.width,
        header.height,
        request,
        capped_frames,
        max_animation_total_rgba_bytes,
    )?;
    let (frames, mut truncated) = decode_gif_animation_frames(
        source,
        reported_path,
        header,
        (target_w, target_h),
        capped_frames,
        max_decode_bytes,
        max_animation_total_rgba_bytes,
    )?;
    if frames.is_empty() {
        return Err(gif_error(reported_path, "GIF contains no image frames"));
    }

    let decoded_count = u32::try_from(frames.len()).unwrap_or(u32::MAX);
    if decoded_count < header.frame_count {
        truncated = true;
    }
    let static_fallback = header.is_animated && frames.len() <= 1;

    Ok(DecodedGifAnimation {
        width: target_w,
        height: target_h,
        source_width: header.width,
        source_height: header.height,
        total_frame_count: header.frame_count,
        loop_count: header.loop_count,
        truncated,
        static_fallback,
        frames,
    })
}

fn decode_gif_animation_frames<R: Read + Seek>(
    source: R,
    reported_path: &str,
    header: &GifHeaderInfo,
    target_dims: (u32, u32),
    capped_frames: u32,
    max_decode_bytes: usize,
    max_animation_total_rgba_bytes: usize,
) -> Result<(Vec<ImageAnimationFrame>, bool), ZeexError> {
    let (target_w, target_h) = target_dims;
    let frame_rgba_len = usize::try_from(target_w)
        .ok()
        .and_then(|w| {
            usize::try_from(target_h)
                .ok()
                .and_then(|h| w.checked_mul(h))
        })
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("GIF animation frame buffer overflow"),
        })?;
    let canvas_len =
        check_gif_canvas_bytes(header.width, header.height, reported_path, max_decode_bytes)?;
    let canvas_w = usize::try_from(header.width).map_err(|_| ZeexError::Internal {
        detail: String::from("GIF width exceeds addressable memory"),
    })?;
    let canvas_h = usize::try_from(header.height).map_err(|_| ZeexError::Internal {
        detail: String::from("GIF height exceeds addressable memory"),
    })?;

    let options = build_decode_options(max_decode_bytes, false);
    let mut decoder = options
        .read_info(BufReader::new(source))
        .map_err(|error| map_gif_error(reported_path, &error, max_decode_bytes))?;

    let mut canvas = vec![0_u8; canvas_len];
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
        let Some(frame) = decoder
            .read_next_frame()
            .map_err(|error| map_gif_error(reported_path, &error, max_decode_bytes))?
        else {
            break;
        };

        let previous_snapshot = if frame.dispose == DisposalMethod::Previous
            && canvas_len.saturating_mul(2) <= max_decode_bytes
        {
            Some(canvas.clone())
        } else {
            None
        };

        composite_gif_frame(&mut canvas, canvas_w, canvas_h, frame);
        let scaled = downsample_rgba_box(&canvas, header.width, header.height, target_w, target_h)?;
        let delay_ms = clamp_frame_delay_ms(u32::from(frame.delay).saturating_mul(10));
        used_bytes = used_bytes.saturating_add(scaled.len());
        frames.push(ImageAnimationFrame {
            rgba_bytes: scaled,
            delay_ms,
        });

        match frame.dispose {
            DisposalMethod::Background => {
                clear_gif_frame_rect(&mut canvas, canvas_w, canvas_h, frame);
            }
            DisposalMethod::Previous => {
                if let Some(prev) = previous_snapshot {
                    canvas = prev;
                }
            }
            DisposalMethod::Any | DisposalMethod::Keep => {}
        }
    }

    Ok((frames, truncated))
}
