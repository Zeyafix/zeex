use crate::contracts::ZeexError;
use crate::image::{ExifOrientation, MAX_ANIMATION_PREVIEW_DIMENSION, PreviewRequest};

pub(crate) fn compute_preview_dimensions(
    display_width: u32,
    display_height: u32,
    request: PreviewRequest,
    max_rgba_bytes: usize,
) -> Result<(u32, u32), ZeexError> {
    if display_width == 0 || display_height == 0 {
        return Err(ZeexError::Internal {
            detail: String::from("image dimensions must be greater than zero"),
        });
    }

    let clamped = request.clamped();
    let src_w = u64::from(display_width);
    let src_h = u64::from(display_height);
    let req_w = u64::from(clamped.max_width);
    let req_h = u64::from(clamped.max_height);

    let (dst_w, dst_h) = if src_w <= req_w && src_h <= req_h {
        (src_w, src_h)
    } else if src_w.saturating_mul(req_h) >= req_w.saturating_mul(src_h) {
        let scaled_h = src_h.saturating_mul(req_w).saturating_add(src_w / 2) / src_w;
        (req_w, scaled_h.clamp(1, req_h))
    } else {
        let scaled_w = src_w.saturating_mul(req_h).saturating_add(src_h / 2) / src_h;
        (scaled_w.clamp(1, req_w), req_h)
    };

    shrink_dimensions_to_rgba_budget(dst_w, dst_h, max_rgba_bytes)
}

pub(crate) fn compute_vector_preview_dimensions(
    intrinsic_width: u32,
    intrinsic_height: u32,
    request: PreviewRequest,
    max_rgba_bytes: usize,
) -> Result<(u32, u32), ZeexError> {
    if intrinsic_width == 0 || intrinsic_height == 0 {
        return Err(ZeexError::Internal {
            detail: String::from("SVG dimensions must be greater than zero"),
        });
    }

    let clamped = request.clamped();
    let src_w = u64::from(intrinsic_width);
    let src_h = u64::from(intrinsic_height);
    let req_w = u64::from(clamped.max_width);
    let req_h = u64::from(clamped.max_height);

    let (dst_w, dst_h) = if src_w.saturating_mul(req_h) >= req_w.saturating_mul(src_h) {
        let scaled_h = src_h.saturating_mul(req_w).saturating_add(src_w / 2) / src_w;
        (req_w, scaled_h.clamp(1, req_h))
    } else {
        let scaled_w = src_w.saturating_mul(req_h).saturating_add(src_h / 2) / src_h;
        (scaled_w.clamp(1, req_w), req_h)
    };

    shrink_dimensions_to_rgba_budget(dst_w, dst_h, max_rgba_bytes)
}

pub(crate) fn compute_animation_dimensions(
    display_width: u32,
    display_height: u32,
    request: PreviewRequest,
    target_frame_count: u32,
    max_total_rgba_bytes: usize,
) -> Result<(u32, u32), ZeexError> {
    let clamped = request.clamped();
    let bounded_request = PreviewRequest::new(
        clamped.max_width.min(MAX_ANIMATION_PREVIEW_DIMENSION),
        clamped.max_height.min(MAX_ANIMATION_PREVIEW_DIMENSION),
    );
    let frame_count = usize::try_from(target_frame_count.max(1)).unwrap_or(1);
    let per_frame_budget = (max_total_rgba_bytes / frame_count).max(4);
    compute_preview_dimensions(
        display_width,
        display_height,
        bounded_request,
        per_frame_budget,
    )
}

fn shrink_dimensions_to_rgba_budget(
    mut dst_w: u64,
    mut dst_h: u64,
    max_rgba_bytes: usize,
) -> Result<(u32, u32), ZeexError> {
    let max_pixels = u64::try_from(max_rgba_bytes / 4).unwrap_or(u64::MAX).max(1);
    while dst_w.saturating_mul(dst_h) > max_pixels && (dst_w > 1 || dst_h > 1) {
        let current_pixels = dst_w.saturating_mul(dst_h);
        let scale_num = integer_sqrt_u64(max_pixels.saturating_mul(65_536) / current_pixels);
        let next_w = dst_w.saturating_mul(scale_num) / 256;
        let next_h = dst_h.saturating_mul(scale_num) / 256;
        let reduced_w = next_w.max(1);
        let reduced_h = next_h.max(1);
        if reduced_w == dst_w && reduced_h == dst_h {
            if dst_w >= dst_h && dst_w > 1 {
                dst_w -= 1;
            } else if dst_h > 1 {
                dst_h -= 1;
            }
        } else {
            dst_w = reduced_w;
            dst_h = reduced_h;
        }
    }

    let final_w = u32::try_from(dst_w).map_err(|_| ZeexError::Internal {
        detail: String::from("preview width exceeds u32 range"),
    })?;
    let final_h = u32::try_from(dst_h).map_err(|_| ZeexError::Internal {
        detail: String::from("preview height exceeds u32 range"),
    })?;

    Ok((final_w, final_h))
}

#[must_use]
fn integer_sqrt_u64(value: u64) -> u64 {
    if value <= 1 {
        return value;
    }
    let mut low = 1_u64;
    let mut high = value.min(u64::from(u32::MAX));
    let mut best = 1_u64;
    while low <= high {
        let mid = low + (high - low) / 2;
        if let Some(sq) = mid.checked_mul(mid) {
            if sq <= value {
                best = mid;
                low = mid.saturating_add(1);
            } else {
                high = mid.saturating_sub(1);
            }
        } else {
            high = mid.saturating_sub(1);
        }
    }
    best
}

pub(crate) fn apply_orientation_to_pixels(
    pixels: &[u8],
    width: u32,
    height: u32,
    bytes_per_pixel: usize,
    orientation: ExifOrientation,
) -> Result<(u32, u32, Vec<u8>), ZeexError> {
    let src_w = usize::try_from(width).map_err(|_| ZeexError::Internal {
        detail: String::from("image width exceeds addressable memory"),
    })?;
    let src_h = usize::try_from(height).map_err(|_| ZeexError::Internal {
        detail: String::from("image height exceeds addressable memory"),
    })?;
    let expected_len = src_w
        .checked_mul(src_h)
        .and_then(|count| count.checked_mul(bytes_per_pixel))
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("pixel buffer size overflow"),
        })?;
    if pixels.len() != expected_len {
        return Err(ZeexError::Internal {
            detail: String::from("pixel buffer length does not match dimensions"),
        });
    }

    if orientation == ExifOrientation::Normal {
        return Ok((width, height, pixels.to_vec()));
    }

    let (out_width, out_height) = orientation.oriented_dimensions(width, height);
    let dst_w = usize::try_from(out_width).map_err(|_| ZeexError::Internal {
        detail: String::from("output image width exceeds addressable memory"),
    })?;
    let dst_h = usize::try_from(out_height).map_err(|_| ZeexError::Internal {
        detail: String::from("output image height exceeds addressable memory"),
    })?;

    let mut output = vec![0_u8; expected_len];
    for dst_row in 0..dst_h {
        for dst_col in 0..dst_w {
            let (src_col, src_row) =
                map_oriented_to_source(dst_col, dst_row, src_w, src_h, orientation);
            let src_offset = (src_row * src_w + src_col) * bytes_per_pixel;
            let dst_offset = (dst_row * dst_w + dst_col) * bytes_per_pixel;
            let src_slice = pixels
                .get(src_offset..src_offset + bytes_per_pixel)
                .ok_or_else(|| ZeexError::Internal {
                    detail: String::from("source pixel offset out of bounds"),
                })?;
            let dst_slice = output
                .get_mut(dst_offset..dst_offset + bytes_per_pixel)
                .ok_or_else(|| ZeexError::Internal {
                    detail: String::from("destination pixel offset out of bounds"),
                })?;
            dst_slice.copy_from_slice(src_slice);
        }
    }

    Ok((out_width, out_height, output))
}

#[must_use]
pub(crate) const fn map_oriented_to_source(
    dst_col: usize,
    dst_row: usize,
    src_width: usize,
    src_height: usize,
    orientation: ExifOrientation,
) -> (usize, usize) {
    match orientation {
        ExifOrientation::Normal => (dst_col, dst_row),
        ExifOrientation::FlipHorizontal => (src_width - 1 - dst_col, dst_row),
        ExifOrientation::Rotate180 => (src_width - 1 - dst_col, src_height - 1 - dst_row),
        ExifOrientation::FlipVertical => (dst_col, src_height - 1 - dst_row),
        ExifOrientation::Transpose => (dst_row, dst_col),
        ExifOrientation::Rotate90Cw => (dst_row, src_height - 1 - dst_col),
        ExifOrientation::Transverse => (src_width - 1 - dst_row, src_height - 1 - dst_col),
        ExifOrientation::Rotate270Cw => (src_width - 1 - dst_row, dst_col),
    }
}

pub(crate) fn downsample_rgba_box(
    src: &[u8],
    src_width: u32,
    src_height: u32,
    dst_width: u32,
    dst_height: u32,
) -> Result<Vec<u8>, ZeexError> {
    if src_width == 0 || src_height == 0 || dst_width == 0 || dst_height == 0 {
        return Err(ZeexError::Internal {
            detail: String::from("downsample dimensions must be greater than zero"),
        });
    }

    let sw = usize::try_from(src_width).map_err(|_| ZeexError::Internal {
        detail: String::from("source width exceeds addressable memory"),
    })?;
    let sh = usize::try_from(src_height).map_err(|_| ZeexError::Internal {
        detail: String::from("source height exceeds addressable memory"),
    })?;
    let dw = usize::try_from(dst_width).map_err(|_| ZeexError::Internal {
        detail: String::from("destination width exceeds addressable memory"),
    })?;
    let dh = usize::try_from(dst_height).map_err(|_| ZeexError::Internal {
        detail: String::from("destination height exceeds addressable memory"),
    })?;

    let expected_src = sw
        .checked_mul(sh)
        .and_then(|count| count.checked_mul(4))
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("source RGBA buffer size overflow"),
        })?;
    if src.len() != expected_src {
        return Err(ZeexError::Internal {
            detail: String::from("source RGBA buffer length mismatch"),
        });
    }

    if sw == dw && sh == dh {
        return Ok(src.to_vec());
    }

    let out_len = dw
        .checked_mul(dh)
        .and_then(|count| count.checked_mul(4))
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("destination RGBA buffer size overflow"),
        })?;
    let mut output = vec![0_u8; out_len];

    let src_cols_u64 = u64::from(src_width);
    let src_rows_u64 = u64::from(src_height);
    let dst_cols_u64 = u64::from(dst_width);
    let dst_rows_u64 = u64::from(dst_height);

    for dst_row in 0..dh {
        let row_index = u64::try_from(dst_row).unwrap_or(0);
        let row_start = usize::try_from((row_index * src_rows_u64) / dst_rows_u64)
            .unwrap_or(0)
            .min(sh - 1);
        let row_end = usize::try_from(((row_index + 1) * src_rows_u64) / dst_rows_u64)
            .unwrap_or(sh)
            .max(row_start + 1)
            .min(sh);

        for dst_col in 0..dw {
            let col_index = u64::try_from(dst_col).unwrap_or(0);
            let col_start = usize::try_from((col_index * src_cols_u64) / dst_cols_u64)
                .unwrap_or(0)
                .min(sw - 1);
            let col_end = usize::try_from(((col_index + 1) * src_cols_u64) / dst_cols_u64)
                .unwrap_or(sw)
                .max(col_start + 1)
                .min(sw);

            let mut sum_r = 0_u64;
            let mut sum_g = 0_u64;
            let mut sum_b = 0_u64;
            let mut sum_a = 0_u64;
            let mut sample_count = 0_u64;

            for src_row in row_start..row_end {
                let row_base = src_row * sw * 4;
                for src_col in col_start..col_end {
                    let offset = row_base + src_col * 4;
                    if let Some(&[red, green, blue, alpha]) = src.get(offset..offset + 4) {
                        sum_r += u64::from(red);
                        sum_g += u64::from(green);
                        sum_b += u64::from(blue);
                        sum_a += u64::from(alpha);
                        sample_count += 1;
                    }
                }
            }

            let half = sample_count / 2;
            let avg_r = u8::try_from((sum_r + half) / sample_count).unwrap_or(0);
            let avg_g = u8::try_from((sum_g + half) / sample_count).unwrap_or(0);
            let avg_b = u8::try_from((sum_b + half) / sample_count).unwrap_or(0);
            let avg_a = u8::try_from((sum_a + half) / sample_count).unwrap_or(255);

            let dst_offset = (dst_row * dw + dst_col) * 4;
            if let Some(target) = output.get_mut(dst_offset..dst_offset + 4) {
                target.copy_from_slice(&[avg_r, avg_g, avg_b, avg_a]);
            }
        }
    }

    Ok(output)
}
