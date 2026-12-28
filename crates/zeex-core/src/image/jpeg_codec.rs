use std::io::{BufReader, Read, Seek, SeekFrom};

use jpeg_decoder::{Decoder as JpegDecoder, PixelFormat};

use crate::contracts::ZeexError;
use crate::image::exif::{is_exif_app1_payload, parse_exif_orientation_from_app1};
use crate::image::jpeg_dct::{
    DctTransformOutcome, MARKER_APP1, MARKER_DAC, MARKER_EOI, MARKER_PREFIX, MARKER_SOF0,
    MARKER_SOF2, MARKER_SOI, MARKER_SOS, is_standalone_marker, is_unsupported_sof_coding_marker,
    rewrite_jpeg_exif_orientation, try_lossless_dct_transform,
};
use crate::image::jpeg_progressive::decode_progressive_jpeg_preview;
use crate::image::transform::{compute_preview_dimensions, map_oriented_to_source};
use crate::image::{
    ExifOrientation, JpegRotationMode, PreviewRequest, RotationDirection, map_fs_error,
};

pub(crate) use crate::image::jpeg_dct::JPEG_SOI_SIGNATURE;
const MAX_JPEG_HEADER_SEGMENTS: usize = 4_096;
const MAX_JPEG_ROTATION_FILE_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct JpegHeaderInfo {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) orientation: ExifOrientation,
    pub(crate) is_progressive: bool,
    pub(crate) component_count: u8,
    pub(crate) total_blocks: u64,
    pub(crate) max_component_blocks: u64,
}

#[derive(Debug)]
pub(crate) struct JpegRotationBytes {
    pub(crate) mode: JpegRotationMode,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) orientation: ExifOrientation,
    pub(crate) bytes: Vec<u8>,
}

fn jpeg_error(reported_path: &str, detail: impl Into<String>) -> ZeexError {
    ZeexError::InvalidImageData {
        path: reported_path.to_owned(),
        reason: detail.into(),
    }
}

fn jpeg_memory_limit_error(
    reported_path: &str,
    required_bytes: u64,
    limit_bytes: u64,
) -> ZeexError {
    ZeexError::ImageMemoryLimitExceeded {
        path: reported_path.to_owned(),
        required_bytes,
        limit_bytes,
    }
}

pub(crate) fn inspect_jpeg_header<R: Read + Seek>(
    source: R,
    reported_path: &str,
) -> Result<JpegHeaderInfo, ZeexError> {
    let mut reader = BufReader::new(source);

    let mut soi = [0_u8; 2];
    reader
        .read_exact(&mut soi)
        .map_err(|_| jpeg_error(reported_path, "truncated JPEG SOI header"))?;
    if soi != JPEG_SOI_SIGNATURE {
        return Err(jpeg_error(reported_path, "invalid JPEG signature"));
    }

    let mut orientation = ExifOrientation::Normal;
    let mut parsed_frame: Option<(u32, u32, bool, u8, u64, u64)> = None;

    for _ in 0..MAX_JPEG_HEADER_SEGMENTS {
        let Some(marker) = read_next_stream_marker(&mut reader, reported_path)? else {
            break;
        };

        if marker == MARKER_EOI || marker == MARKER_SOS {
            break;
        }
        if is_standalone_marker(marker) {
            continue;
        }
        if marker == MARKER_SOI {
            return Err(jpeg_error(
                reported_path,
                "unexpected nested JPEG SOI marker",
            ));
        }

        let mut len_bytes = [0_u8; 2];
        reader
            .read_exact(&mut len_bytes)
            .map_err(|_| jpeg_error(reported_path, "truncated JPEG segment length"))?;
        let seg_len = u16::from_be_bytes(len_bytes);
        if seg_len < 2 {
            return Err(jpeg_error(
                reported_path,
                "invalid JPEG segment length smaller than 2",
            ));
        }
        let payload_len = usize::from(seg_len - 2);

        match marker {
            MARKER_APP1 => {
                let mut payload = vec![0_u8; payload_len];
                reader
                    .read_exact(&mut payload)
                    .map_err(|_| jpeg_error(reported_path, "truncated JPEG APP1 segment"))?;
                if is_exif_app1_payload(&payload)
                    && let Some(parsed) = parse_exif_orientation_from_app1(&payload)
                {
                    orientation = parsed;
                }
            }
            MARKER_SOF0..=MARKER_SOF2 => {
                let mut payload = vec![0_u8; payload_len];
                reader
                    .read_exact(&mut payload)
                    .map_err(|_| jpeg_error(reported_path, "truncated JPEG SOF segment"))?;
                parsed_frame = Some(parse_sof_header_info(
                    marker == MARKER_SOF2,
                    &payload,
                    reported_path,
                )?);
            }
            m if m == MARKER_DAC || is_unsupported_sof_coding_marker(m) => {
                return Err(jpeg_error(reported_path, "unsupported JPEG coding process"));
            }
            _ => {
                let skip = i64::try_from(payload_len).unwrap_or(0);
                reader
                    .seek(SeekFrom::Current(skip))
                    .map_err(|_| jpeg_error(reported_path, "truncated JPEG metadata segment"))?;
            }
        }
    }

    let (width, height, is_progressive, component_count, total_blocks, max_component_blocks) =
        parsed_frame.ok_or_else(|| jpeg_error(reported_path, "missing JPEG SOF header"))?;

    Ok(JpegHeaderInfo {
        width,
        height,
        orientation,
        is_progressive,
        component_count,
        total_blocks,
        max_component_blocks,
    })
}

fn read_next_stream_marker<R: Read>(
    reader: &mut R,
    reported_path: &str,
) -> Result<Option<u8>, ZeexError> {
    let mut byte = [0_u8; 1];
    match reader.read(&mut byte) {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(error) => return Err(map_fs_error(reported_path, &error)),
    }
    let [first] = byte;
    if first != MARKER_PREFIX {
        return Err(jpeg_error(reported_path, "invalid JPEG marker alignment"));
    }

    loop {
        let mut next = [0_u8; 1];
        reader
            .read_exact(&mut next)
            .map_err(|_| jpeg_error(reported_path, "truncated JPEG marker"))?;
        let [candidate] = next;
        if candidate != MARKER_PREFIX {
            return Ok(Some(candidate));
        }
    }
}

fn parse_sof_header_info(
    is_progressive: bool,
    payload: &[u8],
    reported_path: &str,
) -> Result<(u32, u32, bool, u8, u64, u64), ZeexError> {
    let header_slice = payload
        .get(0..6)
        .ok_or_else(|| jpeg_error(reported_path, "truncated JPEG SOF payload"))?;
    let [precision, h_hi, h_lo, w_hi, w_lo, comp_count]: [u8; 6] = header_slice
        .try_into()
        .map_err(|_| jpeg_error(reported_path, "invalid JPEG SOF payload"))?;
    if precision != 8 {
        return Err(jpeg_error(
            reported_path,
            "only 8-bit JPEG precision is supported",
        ));
    }
    let height = u32::from(u16::from_be_bytes([h_hi, h_lo]));
    let width = u32::from(u16::from_be_bytes([w_hi, w_lo]));
    if width == 0 || height == 0 {
        return Err(jpeg_error(
            reported_path,
            "JPEG dimensions must be non-zero",
        ));
    }
    if !matches!(comp_count, 1 | 3 | 4) {
        return Err(jpeg_error(
            reported_path,
            "unsupported JPEG component count",
        ));
    }
    let expected_len = 6 + usize::from(comp_count) * 3;
    if payload.len() != expected_len {
        return Err(jpeg_error(
            reported_path,
            "JPEG SOF length mismatch with component count",
        ));
    }

    let mut sampling = Vec::with_capacity(usize::from(comp_count));
    let mut max_h = 1_u32;
    let mut max_v = 1_u32;
    for idx in 0..usize::from(comp_count) {
        let base = 6 + idx * 3;
        let entry = payload
            .get(base..base + 3)
            .ok_or_else(|| jpeg_error(reported_path, "truncated JPEG SOF component"))?;
        let [_, hv, _]: [u8; 3] = entry
            .try_into()
            .map_err(|_| jpeg_error(reported_path, "invalid JPEG SOF component"))?;
        let h_samp = u32::from(hv >> 4);
        let v_samp = u32::from(hv & 0x0F);
        if !(1..=4).contains(&h_samp) || !(1..=4).contains(&v_samp) {
            return Err(jpeg_error(
                reported_path,
                "invalid JPEG component sampling factors",
            ));
        }
        max_h = max_h.max(h_samp);
        max_v = max_v.max(v_samp);
        sampling.push((h_samp, v_samp));
    }

    let mut total_blocks = 0_u64;
    let mut max_component_blocks = 0_u64;
    for (h_samp, v_samp) in sampling {
        let comp_w = u64::from(width)
            .saturating_mul(u64::from(h_samp))
            .div_ceil(u64::from(max_h));
        let comp_h = u64::from(height)
            .saturating_mul(u64::from(v_samp))
            .div_ceil(u64::from(max_v));
        let comp_blocks = comp_w.div_ceil(8).saturating_mul(comp_h.div_ceil(8));
        total_blocks = total_blocks.saturating_add(comp_blocks);
        max_component_blocks = max_component_blocks.max(comp_blocks);
    }

    Ok((
        width,
        height,
        is_progressive,
        comp_count,
        total_blocks,
        max_component_blocks,
    ))
}

pub(crate) fn decode_jpeg_preview<R: Read>(
    source: R,
    reported_path: &str,
    header: &JpegHeaderInfo,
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

    if header.is_progressive {
        return decode_progressive_jpeg_preview(
            source,
            reported_path,
            header,
            pre_w,
            pre_h,
            target_w,
            target_h,
            max_decode_bytes,
        );
    }

    let max_decode_u64 = u64::try_from(max_decode_bytes).unwrap_or(u64::MAX);
    let mut decoder = JpegDecoder::new(BufReader::new(source));
    decoder.set_max_decoding_buffer_size(max_decode_bytes);

    let comp_bytes = u64::from(header.component_count);
    let (scaled_w, scaled_h) = select_baseline_decode_scale(
        &mut decoder,
        pre_w,
        pre_h,
        comp_bytes,
        max_decode_u64,
        reported_path,
    )?;

    let raw_pixels = decoder.decode().map_err(|error| {
        let message = error.to_string();
        if message.contains("decoding buffer size") || message.contains("memory") {
            jpeg_memory_limit_error(
                reported_path,
                max_decode_u64.saturating_add(1),
                max_decode_u64,
            )
        } else {
            jpeg_error(reported_path, format!("corrupt JPEG image data: {error}"))
        }
    })?;
    let info = decoder
        .info()
        .ok_or_else(|| jpeg_error(reported_path, "missing JPEG metadata after decode"))?;

    let decoded_w = u32::from(info.width);
    let decoded_h = u32::from(info.height);
    if decoded_w == 0
        || decoded_h == 0
        || decoded_w != u32::from(scaled_w)
        || decoded_h != u32::from(scaled_h)
    {
        return Err(jpeg_error(
            reported_path,
            "decoded JPEG dimensions did not match scaled output",
        ));
    }

    let rgba = downsample_and_orient_jpeg_pixels_to_rgba(
        &raw_pixels,
        info.pixel_format,
        decoded_w,
        decoded_h,
        pre_w,
        pre_h,
        target_w,
        target_h,
        header.orientation,
    )?;
    Ok((target_w, target_h, rgba))
}

fn select_baseline_decode_scale<R: Read>(
    decoder: &mut JpegDecoder<R>,
    pre_w: u32,
    pre_h: u32,
    comp_bytes: u64,
    max_decode_u64: u64,
    reported_path: &str,
) -> Result<(u16, u16), ZeexError> {
    let candidates = [
        (pre_w, pre_h),
        ((pre_w / 2).max(1), (pre_h / 2).max(1)),
        ((pre_w / 4).max(1), (pre_h / 4).max(1)),
        (1, 1),
    ];
    let mut last_required = 0_u64;
    for (req_w, req_h) in candidates {
        let req_width = u16::try_from(req_w).unwrap_or(u16::MAX);
        let req_height = u16::try_from(req_h).unwrap_or(u16::MAX);
        let (scaled_w, scaled_h) = decoder
            .scale(req_width, req_height)
            .map_err(|error| jpeg_error(reported_path, format!("corrupt JPEG image: {error}")))?;
        let required = u64::from(scaled_w)
            .saturating_mul(u64::from(scaled_h))
            .saturating_mul(comp_bytes);
        last_required = required;
        if required <= max_decode_u64 {
            return Ok((scaled_w, scaled_h));
        }
    }
    Err(jpeg_memory_limit_error(
        reported_path,
        last_required,
        max_decode_u64,
    ))
}

#[inline]
fn decode_jpeg_pixel_rgb(pixels: &[u8], pixel_format: PixelFormat, pixel_index: usize) -> [u8; 3] {
    match pixel_format {
        PixelFormat::L8 => {
            let gray = pixels.get(pixel_index).copied().unwrap_or(0);
            [gray, gray, gray]
        }
        PixelFormat::L16 => {
            let hi = pixels.get(pixel_index * 2).copied().unwrap_or(0);
            [hi, hi, hi]
        }
        PixelFormat::RGB24 => {
            let off = pixel_index * 3;
            match pixels.get(off..off + 3) {
                Some(&[r, g, b]) => [r, g, b],
                _ => [0, 0, 0],
            }
        }
        PixelFormat::CMYK32 => {
            let off = pixel_index * 4;
            match pixels.get(off..off + 4) {
                Some(&[cyan, magenta, yellow, key]) => {
                    let key_u16 = u16::from(key);
                    let r = u8::try_from((u16::from(cyan) * key_u16 + 127) / 255).unwrap_or(0);
                    let g = u8::try_from((u16::from(magenta) * key_u16 + 127) / 255).unwrap_or(0);
                    let b = u8::try_from((u16::from(yellow) * key_u16 + 127) / 255).unwrap_or(0);
                    [r, g, b]
                }
                _ => [0, 0, 0],
            }
        }
    }
}

fn compute_axis_ranges(
    src_len: u32,
    dst_len: u32,
    src_usize: usize,
    dst_usize: usize,
) -> Vec<(usize, usize)> {
    let src_u64 = u64::from(src_len);
    let dst_u64 = u64::from(dst_len);
    (0..dst_usize)
        .map(|dst_idx| {
            let idx = u64::try_from(dst_idx).unwrap_or(0);
            let start = usize::try_from((idx * src_u64) / dst_u64)
                .unwrap_or(0)
                .min(src_usize.saturating_sub(1));
            let end = usize::try_from(((idx + 1) * src_u64) / dst_u64)
                .unwrap_or(src_usize)
                .max(start + 1)
                .min(src_usize);
            (start, end)
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn downsample_and_orient_jpeg_pixels_to_rgba(
    pixels: &[u8],
    pixel_format: PixelFormat,
    src_width: u32,
    src_height: u32,
    pre_width: u32,
    pre_height: u32,
    target_width: u32,
    target_height: u32,
    orientation: ExifOrientation,
) -> Result<Vec<u8>, ZeexError> {
    let sw = usize::try_from(src_width).map_err(|_| ZeexError::Internal {
        detail: String::from("decoded JPEG width exceeds addressable memory"),
    })?;
    let sh = usize::try_from(src_height).map_err(|_| ZeexError::Internal {
        detail: String::from("decoded JPEG height exceeds addressable memory"),
    })?;
    let pw = usize::try_from(pre_width).map_err(|_| ZeexError::Internal {
        detail: String::from("preview width exceeds addressable memory"),
    })?;
    let ph = usize::try_from(pre_height).map_err(|_| ZeexError::Internal {
        detail: String::from("preview height exceeds addressable memory"),
    })?;
    let tw = usize::try_from(target_width).map_err(|_| ZeexError::Internal {
        detail: String::from("target preview width exceeds addressable memory"),
    })?;
    let th = usize::try_from(target_height).map_err(|_| ZeexError::Internal {
        detail: String::from("target preview height exceeds addressable memory"),
    })?;

    let bpp = match pixel_format {
        PixelFormat::L8 => 1_usize,
        PixelFormat::L16 => 2_usize,
        PixelFormat::RGB24 => 3_usize,
        PixelFormat::CMYK32 => 4_usize,
    };
    let expected_src = sw
        .checked_mul(sh)
        .and_then(|count| count.checked_mul(bpp))
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("decoded JPEG buffer size overflow"),
        })?;
    if pixels.len() != expected_src {
        return Err(ZeexError::Internal {
            detail: String::from("decoded JPEG pixel buffer length mismatch"),
        });
    }

    let out_len = tw
        .checked_mul(th)
        .and_then(|count| count.checked_mul(4))
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("RGBA preview buffer size overflow"),
        })?;
    let mut output = vec![0_u8; out_len];

    let col_ranges = compute_axis_ranges(src_width, pre_width, sw, pw);
    let row_ranges = compute_axis_ranges(src_height, pre_height, sh, ph);

    if orientation == ExifOrientation::Normal && pixel_format == PixelFormat::RGB24 {
        downsample_rgb24_normal(
            pixels,
            &mut output,
            sw,
            sh,
            tw,
            th,
            &col_ranges,
            &row_ranges,
        );
        return Ok(output);
    }

    let exact_scale = sw == pw && sh == ph;
    for dst_row in 0..th {
        let dst_row_base = dst_row * tw * 4;
        for dst_col in 0..tw {
            let (pre_col, pre_row) = map_oriented_to_source(dst_col, dst_row, pw, ph, orientation);
            let rgb = if exact_scale {
                decode_jpeg_pixel_rgb(pixels, pixel_format, pre_row * sw + pre_col)
            } else {
                let (row_start, row_end) = row_ranges.get(pre_row).copied().unwrap_or((0, 1));
                let (col_start, col_end) = col_ranges.get(pre_col).copied().unwrap_or((0, 1));
                average_box_pixel(
                    pixels,
                    pixel_format,
                    sw,
                    row_start,
                    row_end,
                    col_start,
                    col_end,
                )
            };

            let dst_off = dst_row_base + dst_col * 4;
            if let Some(target) = output.get_mut(dst_off..dst_off + 4) {
                target.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
    }

    Ok(output)
}

fn average_box_pixel(
    pixels: &[u8],
    pixel_format: PixelFormat,
    sw: usize,
    row_start: usize,
    row_end: usize,
    col_start: usize,
    col_end: usize,
) -> [u8; 3] {
    let mut sum_r = 0_u32;
    let mut sum_g = 0_u32;
    let mut sum_b = 0_u32;
    let mut sample_count = 0_u32;
    for sr in row_start..row_end {
        let row_base = sr * sw;
        for sc in col_start..col_end {
            let [r, g, b] = decode_jpeg_pixel_rgb(pixels, pixel_format, row_base + sc);
            sum_r += u32::from(r);
            sum_g += u32::from(g);
            sum_b += u32::from(b);
            sample_count += 1;
        }
    }
    let count = sample_count.max(1);
    let half = count / 2;
    [
        u8::try_from((sum_r + half) / count).unwrap_or(0),
        u8::try_from((sum_g + half) / count).unwrap_or(0),
        u8::try_from((sum_b + half) / count).unwrap_or(0),
    ]
}

#[allow(clippy::too_many_arguments)]
fn downsample_rgb24_normal(
    pixels: &[u8],
    output: &mut [u8],
    sw: usize,
    sh: usize,
    tw: usize,
    th: usize,
    col_ranges: &[(usize, usize)],
    row_ranges: &[(usize, usize)],
) {
    let row_stride = sw * 3;
    if sw == tw && sh == th {
        let (dst_pixels, _) = output.as_chunks_mut::<4>();
        let (src_pixels, _) = pixels.as_chunks::<3>();
        for (dst_px, &[sr, sg, sb]) in dst_pixels.iter_mut().zip(src_pixels.iter()) {
            *dst_px = [sr, sg, sb, 255];
        }
        return;
    }

    for (dst_row, dst_line) in output.chunks_exact_mut(tw * 4).enumerate().take(th) {
        let (row_start, row_end) = row_ranges.get(dst_row).copied().unwrap_or((0, 1));
        let (dst_pixels, _) = dst_line.as_chunks_mut::<4>();
        for (dst_px, &(col_start, col_end)) in dst_pixels.iter_mut().zip(col_ranges.iter()) {
            let mut sum_r = 0_u32;
            let mut sum_g = 0_u32;
            let mut sum_b = 0_u32;
            let mut sample_count = 0_u32;
            for sr in row_start..row_end {
                let row_off = sr * row_stride;
                if let Some(span) = pixels.get(row_off + col_start * 3..row_off + col_end * 3) {
                    let (src_pixels, _) = span.as_chunks::<3>();
                    for &[r, g, b] in src_pixels {
                        sum_r += u32::from(r);
                        sum_g += u32::from(g);
                        sum_b += u32::from(b);
                        sample_count += 1;
                    }
                }
            }
            let count = sample_count.max(1);
            let half = count / 2;
            *dst_px = [
                u8::try_from((sum_r + half) / count).unwrap_or(0),
                u8::try_from((sum_g + half) / count).unwrap_or(0),
                u8::try_from((sum_b + half) / count).unwrap_or(0),
                255,
            ];
        }
    }
}

pub(crate) fn rotate_jpeg_bytes<R: Read>(
    source: R,
    file_size_bytes: u64,
    reported_path: &str,
    header: &JpegHeaderInfo,
    direction: RotationDirection,
    max_dct_memory_bytes: usize,
) -> Result<JpegRotationBytes, ZeexError> {
    if file_size_bytes > MAX_JPEG_ROTATION_FILE_BYTES {
        return Err(jpeg_memory_limit_error(
            reported_path,
            file_size_bytes,
            MAX_JPEG_ROTATION_FILE_BYTES,
        ));
    }

    let mut raw_bytes = Vec::new();
    source
        .take(MAX_JPEG_ROTATION_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut raw_bytes)
        .map_err(|error| map_fs_error(reported_path, &error))?;
    if u64::try_from(raw_bytes.len()).is_ok_and(|len| len > MAX_JPEG_ROTATION_FILE_BYTES) {
        return Err(jpeg_memory_limit_error(
            reported_path,
            u64::try_from(raw_bytes.len()).unwrap_or(u64::MAX),
            MAX_JPEG_ROTATION_FILE_BYTES,
        ));
    }
    let total_transform = header.orientation.compose_rotation(direction);

    match try_lossless_dct_transform(
        &raw_bytes,
        total_transform,
        max_dct_memory_bytes,
        reported_path,
    )? {
        DctTransformOutcome::Transformed {
            width,
            height,
            bytes,
        } => Ok(JpegRotationBytes {
            mode: JpegRotationMode::LosslessDct,
            width,
            height,
            orientation: ExifOrientation::Normal,
            bytes,
        }),
        DctTransformOutcome::FallbackToExif => {
            let rewritten =
                rewrite_jpeg_exif_orientation(&raw_bytes, total_transform, reported_path)?;
            let (display_w, display_h) =
                total_transform.oriented_dimensions(header.width, header.height);
            Ok(JpegRotationBytes {
                mode: JpegRotationMode::LosslessExifOrientation,
                width: display_w,
                height: display_h,
                orientation: total_transform,
                bytes: rewritten,
            })
        }
    }
}
