use std::io::Cursor;

use crate::image::avi_demux::DemuxedAviVideo;
use crate::image::jpeg_codec::{decode_jpeg_preview, inspect_jpeg_header};
use crate::image::jpeg_dct::{
    MARKER_EOI, MARKER_PREFIX, MARKER_SOI, MARKER_SOS, is_standalone_marker,
};
use crate::image::thumbnail::{DecodedVideoThumbnail, MAX_THUMBNAIL_RGBA_BYTES};
use crate::image::transform::compute_preview_dimensions;
use crate::image::types::PreviewRequest;

const MARKER_DHT: u8 = 0xC4;
const MAX_MJPEG_MARKERS: usize = 256;

const STANDARD_MJPEG_DHT_SEGMENT: [u8; 420] = [
    0xFF, 0xC4, 0x01, 0xA2, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A,
    0x0B, 0x01, 0x00, 0x03, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x10, 0x00,
    0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05, 0x05, 0x04, 0x04, 0x00, 0x00, 0x01, 0x7D, 0x01,
    0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22,
    0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24,
    0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28, 0x29,
    0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A,
    0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A,
    0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A,
    0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8,
    0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6,
    0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2, 0xE3,
    0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9,
    0xFA, 0x11, 0x00, 0x02, 0x01, 0x02, 0x04, 0x04, 0x03, 0x04, 0x07, 0x05, 0x04, 0x04, 0x00, 0x01,
    0x02, 0x77, 0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07,
    0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33,
    0x52, 0xF0, 0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19,
    0x1A, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46,
    0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66,
    0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85,
    0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3,
    0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA,
    0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8,
    0xD9, 0xDA, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6,
    0xF7, 0xF8, 0xF9, 0xFA,
];

pub(crate) fn decode_self_contained_avi(
    demuxed: &DemuxedAviVideo,
    canonical_relative: &str,
    clamped_size: u32,
    max_jpeg_decode_bytes: usize,
) -> Option<DecodedVideoThumbnail> {
    match demuxed {
        DemuxedAviVideo::Mjpeg { frame_bytes } => decode_mjpeg_thumbnail(
            frame_bytes,
            canonical_relative,
            clamped_size,
            max_jpeg_decode_bytes,
        ),
        DemuxedAviVideo::RawRgb {
            width,
            height,
            bit_count,
            top_down,
            frame_bytes,
        } => decode_raw_rgb_thumbnail(
            *width,
            *height,
            *bit_count,
            *top_down,
            frame_bytes,
            clamped_size,
        ),
    }
}

pub(crate) fn ensure_mjpeg_dht(frame_bytes: &[u8]) -> Option<Vec<u8>> {
    if frame_bytes.len() < 4 || frame_bytes.get(0..2) != Some(&[MARKER_PREFIX, MARKER_SOI]) {
        return None;
    }
    let mut pos = 2_usize;
    let mut has_dht = false;
    let mut sos_pos: Option<usize> = None;

    for _ in 0..MAX_MJPEG_MARKERS {
        if pos + 2 > frame_bytes.len() {
            break;
        }
        if *frame_bytes.get(pos)? != MARKER_PREFIX {
            return None;
        }
        let marker_start = pos;
        while pos < frame_bytes.len() && *frame_bytes.get(pos)? == MARKER_PREFIX {
            pos += 1;
        }
        let marker = *frame_bytes.get(pos)?;
        pos += 1;

        if marker == MARKER_SOS {
            sos_pos = Some(marker_start);
            break;
        }
        if marker == MARKER_EOI {
            return None;
        }
        if is_standalone_marker(marker) {
            continue;
        }
        let seg_len = usize::from(u16::from_be_bytes(
            frame_bytes.get(pos..pos + 2)?.try_into().ok()?,
        ));
        if seg_len < 2 || pos.checked_add(seg_len)? > frame_bytes.len() {
            return None;
        }
        if marker == MARKER_DHT {
            has_dht = true;
        }
        pos += seg_len;
    }

    if has_dht {
        return Some(frame_bytes.to_vec());
    }
    let insert_at = sos_pos?;
    let mut patched = Vec::with_capacity(frame_bytes.len() + STANDARD_MJPEG_DHT_SEGMENT.len());
    patched.extend_from_slice(frame_bytes.get(..insert_at)?);
    patched.extend_from_slice(&STANDARD_MJPEG_DHT_SEGMENT);
    patched.extend_from_slice(frame_bytes.get(insert_at..)?);
    Some(patched)
}

pub(crate) fn decode_mjpeg_thumbnail(
    frame_bytes: &[u8],
    canonical_relative: &str,
    clamped_size: u32,
    max_jpeg_decode_bytes: usize,
) -> Option<DecodedVideoThumbnail> {
    let jpeg_bytes = ensure_mjpeg_dht(frame_bytes)?;
    let header = inspect_jpeg_header(Cursor::new(&jpeg_bytes), canonical_relative).ok()?;
    let request = PreviewRequest {
        max_width: clamped_size,
        max_height: clamped_size,
    };
    let (width, height, rgba_bytes) = decode_jpeg_preview(
        Cursor::new(&jpeg_bytes),
        canonical_relative,
        &header,
        request,
        MAX_THUMBNAIL_RGBA_BYTES,
        max_jpeg_decode_bytes,
    )
    .ok()?;
    Some(DecodedVideoThumbnail {
        width,
        height,
        rgba_bytes,
    })
}

pub(crate) fn decode_raw_rgb_thumbnail(
    src_width: u32,
    src_height: u32,
    bit_count: u16,
    top_down: bool,
    frame_bytes: &[u8],
    clamped_size: u32,
) -> Option<DecodedVideoThumbnail> {
    let bytes_per_pixel: usize = match bit_count {
        16 => 2,
        24 => 3,
        32 => 4,
        _ => return None,
    };
    let sw = usize::try_from(src_width).ok()?;
    let sh = usize::try_from(src_height).ok()?;
    if sw == 0 || sh == 0 {
        return None;
    }
    let row_bytes = sw.checked_mul(bytes_per_pixel)?;
    let stride = row_bytes.checked_add(3)? & !3;
    let needed = stride.checked_mul(sh)?;
    if frame_bytes.len() < needed {
        return None;
    }

    let request = PreviewRequest {
        max_width: clamped_size,
        max_height: clamped_size,
    };
    let (target_w, target_h) =
        compute_preview_dimensions(src_width, src_height, request, MAX_THUMBNAIL_RGBA_BYTES)
            .ok()?;
    let tw = usize::try_from(target_w).ok()?;
    let th = usize::try_from(target_h).ok()?;
    let out_len = tw.checked_mul(th)?.checked_mul(4)?;
    if out_len == 0 || out_len > MAX_THUMBNAIL_RGBA_BYTES {
        return None;
    }

    let mut rgba_bytes = vec![0_u8; out_len];
    let source_cols = u64::from(src_width);
    let source_rows = u64::from(src_height);
    let target_cols = u64::from(target_w);
    let target_rows = u64::from(target_h);

    for dst_row in 0..th {
        let row_u64 = u64::try_from(dst_row).ok()?;
        let y0 = usize::try_from((row_u64 * source_rows) / target_rows)
            .unwrap_or(0)
            .min(sh - 1);
        let y1 = usize::try_from(((row_u64 + 1) * source_rows) / target_rows)
            .unwrap_or(sh)
            .max(y0 + 1)
            .min(sh);
        let dst_row_off = dst_row * tw * 4;
        for dst_col in 0..tw {
            let col_u64 = u64::try_from(dst_col).ok()?;
            let x0 = usize::try_from((col_u64 * source_cols) / target_cols)
                .unwrap_or(0)
                .min(sw - 1);
            let x1 = usize::try_from(((col_u64 + 1) * source_cols) / target_cols)
                .unwrap_or(sw)
                .max(x0 + 1)
                .min(sw);
            let rgb = average_raw_box(
                frame_bytes,
                sh,
                stride,
                bytes_per_pixel,
                top_down,
                y0,
                y1,
                x0,
                x1,
            );
            let dst_off = dst_row_off + dst_col * 4;
            if let Some(slot) = rgba_bytes.get_mut(dst_off..dst_off + 4) {
                slot.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
    }

    Some(DecodedVideoThumbnail {
        width: target_w,
        height: target_h,
        rgba_bytes,
    })
}

#[allow(clippy::too_many_arguments)]
fn average_raw_box(
    frame_bytes: &[u8],
    sh: usize,
    stride: usize,
    bytes_per_pixel: usize,
    top_down: bool,
    y0: usize,
    y1: usize,
    x0: usize,
    x1: usize,
) -> [u8; 3] {
    let mut sum_r = 0_u32;
    let mut sum_g = 0_u32;
    let mut sum_b = 0_u32;
    let mut count = 0_u32;

    for sy in y0..y1 {
        let phys_y = if top_down { sy } else { sh - 1 - sy };
        let row_base = phys_y * stride;
        for sx in x0..x1 {
            let off = row_base + sx * bytes_per_pixel;
            let [r, g, b] = read_raw_rgb_pixel(frame_bytes, off, bytes_per_pixel);
            sum_r += u32::from(r);
            sum_g += u32::from(g);
            sum_b += u32::from(b);
            count += 1;
        }
    }
    let denom = count.max(1);
    let half = denom / 2;
    [
        u8::try_from((sum_r + half) / denom).unwrap_or(0),
        u8::try_from((sum_g + half) / denom).unwrap_or(0),
        u8::try_from((sum_b + half) / denom).unwrap_or(0),
    ]
}

fn read_raw_rgb_pixel(frame_bytes: &[u8], offset: usize, bytes_per_pixel: usize) -> [u8; 3] {
    match bytes_per_pixel {
        2 => {
            let lo = frame_bytes.get(offset).copied().unwrap_or(0);
            let hi = frame_bytes.get(offset + 1).copied().unwrap_or(0);
            let v = u16::from_le_bytes([lo, hi]);
            let r5 = u8::try_from((v >> 10) & 0x1F).unwrap_or(0);
            let g5 = u8::try_from((v >> 5) & 0x1F).unwrap_or(0);
            let b5 = u8::try_from(v & 0x1F).unwrap_or(0);
            [
                (r5 << 3) | (r5 >> 2),
                (g5 << 3) | (g5 >> 2),
                (b5 << 3) | (b5 >> 2),
            ]
        }
        3 | 4 => {
            let b = frame_bytes.get(offset).copied().unwrap_or(0);
            let g = frame_bytes.get(offset + 1).copied().unwrap_or(0);
            let r = frame_bytes.get(offset + 2).copied().unwrap_or(0);
            [r, g, b]
        }
        _ => [0, 0, 0],
    }
}
