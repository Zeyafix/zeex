use crate::contracts::ZeexError;
use crate::image::ExifOrientation;
use crate::image::jpeg_dct::{FrameHeader, QuantTable, ZIGZAG_TO_NATURAL};
use crate::image::transform::map_oriented_to_source;

const BASIS_K2: [[i64; 2]; 2] = [[5793, 5793], [5793, -5793]];

const BASIS_K4: [[i64; 4]; 4] = [
    [5793, 7568, 5793, 3135],
    [5793, 3135, -5793, -7568],
    [5793, -3135, -5793, 7568],
    [5793, -7568, 5793, -3135],
];

const BASIS_K8: [[i64; 8]; 8] = [
    [5793, 8035, 7568, 6811, 5793, 4551, 3135, 1598],
    [5793, 6811, 3135, -1598, -5793, -8035, -7568, -4551],
    [5793, 4551, -3135, -8035, -5793, 1598, 7568, 6811],
    [5793, 1598, -7568, -4551, 5793, 6811, -3135, -8035],
    [5793, -1598, -7568, 4551, 5793, -6811, -3135, 8035],
    [5793, -4551, -3135, 8035, -5793, -1598, 7568, -6811],
    [5793, -6811, 3135, 1598, -5793, 8035, -7568, 4551],
    [5793, -8035, 7568, -6811, 5793, -4551, 3135, -1598],
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProgressiveColorSpace {
    Grayscale,
    YCbCr,
    Rgb,
    Cmyk,
    Ycck,
}

pub(super) fn compact_quant_table(qt: &QuantTable, k: usize) -> Vec<i32> {
    let mut out = vec![1_i32; k * k];
    for (zz, &nat) in ZIGZAG_TO_NATURAL.iter().enumerate() {
        let row = nat / 8;
        let col = nat % 8;
        if row < k
            && col < k
            && let Some(&qval) = qt.values_zigzag.get(zz)
            && let Some(slot) = out.get_mut(row * k + col)
        {
            *slot = i32::from(qval);
        }
    }
    out
}

pub(super) fn idct_block_to_strip(
    block: &[i16],
    qt_compact: &[i32],
    k: usize,
    bx: usize,
    scaled_w: usize,
    strip: &mut [u8],
) {
    match k {
        1 => {
            let dc = i32::from(block.first().copied().unwrap_or(0));
            let q0 = qt_compact.first().copied().unwrap_or(1);
            let sample = (((dc.saturating_mul(q0) + 4) >> 3) + 128).clamp(0, 255);
            if bx < scaled_w
                && let Some(dst) = strip.get_mut(bx)
            {
                *dst = u8::try_from(sample).unwrap_or(0);
            }
        }
        2 => idct_block_generic::<2>(block, qt_compact, &BASIS_K2, bx, scaled_w, strip),
        4 => idct_block_generic::<4>(block, qt_compact, &BASIS_K4, bx, scaled_w, strip),
        _ => idct_block_generic::<8>(block, qt_compact, &BASIS_K8, bx, scaled_w, strip),
    }
}

fn idct_block_generic<const K: usize>(
    block: &[i16],
    qt_compact: &[i32],
    basis: &[[i64; K]; K],
    bx: usize,
    scaled_w: usize,
    strip: &mut [u8],
) {
    let mut tmp = [[0_i64; K]; K];
    for (v, tmp_row) in tmp.iter_mut().enumerate() {
        let row_off = v * K;
        let mut dq = [0_i64; K];
        for (u, dq_slot) in dq.iter_mut().enumerate() {
            let c = i64::from(block.get(row_off + u).copied().unwrap_or(0));
            let q = i64::from(qt_compact.get(row_off + u).copied().unwrap_or(1));
            *dq_slot = c.saturating_mul(q);
        }
        for (x, tmp_slot) in tmp_row.iter_mut().enumerate() {
            let mut sum = 0_i64;
            if let Some(b_row) = basis.get(x) {
                for (u, &coeff) in dq.iter().enumerate() {
                    if let Some(&b) = b_row.get(u) {
                        sum += coeff * b;
                    }
                }
            }
            *tmp_slot = (sum + 1024) >> 11;
        }
    }

    let base_x = bx * K;
    for y in 0..K {
        let strip_row_off = y * scaled_w;
        let Some(b_col) = basis.get(y) else {
            continue;
        };
        for x in 0..K {
            let px_x = base_x + x;
            if px_x >= scaled_w {
                break;
            }
            let mut sum = 0_i64;
            for (v, tmp_row) in tmp.iter().enumerate() {
                if let (Some(&tval), Some(&b)) = (tmp_row.get(x), b_col.get(v)) {
                    sum += tval * b;
                }
            }
            let sample = (((sum + 65_536) >> 17) + 128).clamp(0, 255);
            if let Some(dst) = strip.get_mut(strip_row_off + px_x) {
                *dst = u8::try_from(sample).unwrap_or(0);
            }
        }
    }
}

pub(super) fn resample_row_horizontal(src: &[u8], dst: &mut [u8]) {
    let sw = src.len();
    let dw = dst.len();
    if sw == 0 || dw == 0 {
        return;
    }
    if sw == dw {
        dst.copy_from_slice(src);
        return;
    }
    let src_width_u64 = u64::try_from(sw).unwrap_or(1);
    let dst_width_u64 = u64::try_from(dw).unwrap_or(1);
    if sw > dw {
        for (col, out_slot) in dst.iter_mut().enumerate() {
            let col_u64 = u64::try_from(col).unwrap_or(0);
            let start = usize::try_from((col_u64 * src_width_u64) / dst_width_u64)
                .unwrap_or(0)
                .min(sw - 1);
            let end = usize::try_from(((col_u64 + 1) * src_width_u64) / dst_width_u64)
                .unwrap_or(sw)
                .max(start + 1)
                .min(sw);
            let mut sum = 0_u64;
            let count = u64::try_from(end - start).unwrap_or(1);
            if let Some(slice) = src.get(start..end) {
                for &v in slice {
                    sum += u64::from(v);
                }
            }
            *out_slot = u8::try_from((sum + count / 2) / count).unwrap_or(0);
        }
    } else {
        for (col, out_slot) in dst.iter_mut().enumerate() {
            let col_u64 = u64::try_from(col).unwrap_or(0);
            let num = (2 * col_u64 + 1).saturating_mul(src_width_u64);
            let denom = 2 * dst_width_u64;
            if num <= dst_width_u64 {
                *out_slot = src.first().copied().unwrap_or(0);
            } else {
                let shifted = num - dst_width_u64;
                let idx0 = usize::try_from(shifted / denom).unwrap_or(0).min(sw - 1);
                let idx1 = (idx0 + 1).min(sw - 1);
                let rem = shifted % denom;
                let v0 = u64::from(src.get(idx0).copied().unwrap_or(0));
                let v1 = u64::from(src.get(idx1).copied().unwrap_or(0));
                let blended = (v0 * (denom - rem) + v1 * rem + denom / 2) / denom;
                *out_slot = u8::try_from(blended.min(255)).unwrap_or(0);
            }
        }
    }
}

pub(super) struct VerticalResampler {
    scaled_h: usize,
    dst_w: usize,
    dst_h: usize,
    plane: Vec<u8>,
    row_accum: Vec<u32>,
    accum_count: u32,
    next_dst_row: usize,
    prev_hrow: Vec<u8>,
    have_prev: bool,
}

impl VerticalResampler {
    pub(super) fn new(scaled_h: usize, dst_w: usize, dst_h: usize) -> Self {
        let accum_len = if scaled_h >= dst_h { dst_w } else { 0 };
        let prev_len = if scaled_h < dst_h { dst_w } else { 0 };
        Self {
            scaled_h,
            dst_w,
            dst_h,
            plane: vec![0_u8; dst_w.saturating_mul(dst_h)],
            row_accum: vec![0_u32; accum_len],
            accum_count: 0,
            next_dst_row: 0,
            prev_hrow: vec![0_u8; prev_len],
            have_prev: false,
        }
    }

    pub(super) fn push_row(&mut self, sy: usize, hrow: &[u8]) {
        if self.scaled_h == self.dst_h {
            let off = sy * self.dst_w;
            if let Some(dst_slice) = self.plane.get_mut(off..off + self.dst_w) {
                dst_slice.copy_from_slice(hrow);
            }
            return;
        }
        let src_height_u64 = u64::try_from(self.scaled_h).unwrap_or(1);
        let dst_height_u64 = u64::try_from(self.dst_h).unwrap_or(1);
        if self.scaled_h > self.dst_h {
            for (acc, &val) in self.row_accum.iter_mut().zip(hrow) {
                *acc += u32::from(val);
            }
            self.accum_count += 1;
            let dst_idx = u64::try_from(self.next_dst_row).unwrap_or(0);
            let row_end = usize::try_from(((dst_idx + 1) * src_height_u64) / dst_height_u64)
                .unwrap_or(self.scaled_h)
                .max(sy + 1)
                .min(self.scaled_h);
            if sy + 1 >= row_end && self.next_dst_row < self.dst_h {
                let count = self.accum_count.max(1);
                let half = count / 2;
                let off = self.next_dst_row * self.dst_w;
                if let Some(dst_slice) = self.plane.get_mut(off..off + self.dst_w) {
                    for (dst_slot, acc) in dst_slice.iter_mut().zip(self.row_accum.iter_mut()) {
                        *dst_slot = u8::try_from((*acc + half) / count).unwrap_or(0);
                        *acc = 0;
                    }
                }
                self.accum_count = 0;
                self.next_dst_row += 1;
            }
        } else {
            let denom = 2 * dst_height_u64;
            while self.next_dst_row < self.dst_h {
                let row_u64 = u64::try_from(self.next_dst_row).unwrap_or(0);
                let num = (2 * row_u64 + 1).saturating_mul(src_height_u64);
                let off = self.next_dst_row * self.dst_w;
                if num <= dst_height_u64 {
                    if sy == 0 {
                        if let Some(dst_slice) = self.plane.get_mut(off..off + self.dst_w) {
                            dst_slice.copy_from_slice(hrow);
                        }
                        self.next_dst_row += 1;
                        continue;
                    }
                    break;
                }
                let shifted = num - dst_height_u64;
                let idx0 = usize::try_from(shifted / denom)
                    .unwrap_or(0)
                    .min(self.scaled_h - 1);
                let idx1 = (idx0 + 1).min(self.scaled_h - 1);
                if idx1 > sy {
                    break;
                }
                let rem = shifted % denom;
                if let Some(dst_slice) = self.plane.get_mut(off..off + self.dst_w) {
                    if idx0 == idx1 || !self.have_prev {
                        dst_slice.copy_from_slice(hrow);
                    } else {
                        for ((dst_slot, &v0), &v1) in dst_slice
                            .iter_mut()
                            .zip(self.prev_hrow.iter())
                            .zip(hrow.iter())
                        {
                            let blended =
                                (u64::from(v0) * (denom - rem) + u64::from(v1) * rem + denom / 2)
                                    / denom;
                            *dst_slot = u8::try_from(blended.min(255)).unwrap_or(0);
                        }
                    }
                }
                self.next_dst_row += 1;
            }
            self.prev_hrow.copy_from_slice(hrow);
            self.have_prev = true;
        }
    }

    pub(super) fn finish(self) -> Vec<u8> {
        self.plane
    }
}

pub(super) fn determine_color_space(
    frame: &FrameHeader,
    adobe_transform: Option<u8>,
) -> ProgressiveColorSpace {
    match frame.components.len() {
        3 => {
            if adobe_transform == Some(0) {
                return ProgressiveColorSpace::Rgb;
            }
            if adobe_transform == Some(1) {
                return ProgressiveColorSpace::YCbCr;
            }
            let is_rgb_ids = frame.components.first().is_some_and(|c| c.id == b'R')
                && frame.components.get(1).is_some_and(|c| c.id == b'G')
                && frame.components.get(2).is_some_and(|c| c.id == b'B');
            if is_rgb_ids {
                ProgressiveColorSpace::Rgb
            } else {
                ProgressiveColorSpace::YCbCr
            }
        }
        4 => {
            if adobe_transform == Some(2) {
                ProgressiveColorSpace::Ycck
            } else {
                ProgressiveColorSpace::Cmyk
            }
        }
        _ => ProgressiveColorSpace::Grayscale,
    }
}

#[inline]
fn ycbcr_to_rgb(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let luma = i32::from(y);
    let blue_chroma = i32::from(cb) - 128;
    let red_chroma = i32::from(cr) - 128;
    let r = (luma + ((91_881 * red_chroma + 32_768) >> 16)).clamp(0, 255);
    let g = (luma - ((22_554 * blue_chroma + 46_802 * red_chroma + 32_768) >> 16)).clamp(0, 255);
    let b = (luma + ((116_130 * blue_chroma + 32_768) >> 16)).clamp(0, 255);
    [
        u8::try_from(r).unwrap_or(0),
        u8::try_from(g).unwrap_or(0),
        u8::try_from(b).unwrap_or(0),
    ]
}

pub(super) fn combine_planes_and_orient_rgba(
    planes: &[Vec<u8>],
    color_space: ProgressiveColorSpace,
    pre_w: usize,
    pre_h: usize,
    target_w: usize,
    target_h: usize,
    orientation: ExifOrientation,
) -> Result<Vec<u8>, ZeexError> {
    let out_len = target_w
        .checked_mul(target_h)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("progressive JPEG RGBA output overflow"),
        })?;
    let mut output = vec![0_u8; out_len];

    let p0 = planes.first().map_or(&[][..], Vec::as_slice);
    let p1 = planes.get(1).map_or(&[][..], Vec::as_slice);
    let p2 = planes.get(2).map_or(&[][..], Vec::as_slice);
    let p3 = planes.get(3).map_or(&[][..], Vec::as_slice);

    for dst_row in 0..target_h {
        for dst_col in 0..target_w {
            let (src_col, src_row) =
                map_oriented_to_source(dst_col, dst_row, pre_w, pre_h, orientation);
            let idx = src_row * pre_w + src_col;
            let rgba = match color_space {
                ProgressiveColorSpace::Grayscale => {
                    let gray = p0.get(idx).copied().unwrap_or(0);
                    [gray, gray, gray, 255]
                }
                ProgressiveColorSpace::YCbCr => {
                    let luma = p0.get(idx).copied().unwrap_or(0);
                    let cb = p1.get(idx).copied().unwrap_or(128);
                    let cr = p2.get(idx).copied().unwrap_or(128);
                    let [red, green, blue] = ycbcr_to_rgb(luma, cb, cr);
                    [red, green, blue, 255]
                }
                ProgressiveColorSpace::Rgb => [
                    p0.get(idx).copied().unwrap_or(0),
                    p1.get(idx).copied().unwrap_or(0),
                    p2.get(idx).copied().unwrap_or(0),
                    255,
                ],
                ProgressiveColorSpace::Cmyk => {
                    let cyan = u16::from(p0.get(idx).copied().unwrap_or(0));
                    let magenta = u16::from(p1.get(idx).copied().unwrap_or(0));
                    let yellow = u16::from(p2.get(idx).copied().unwrap_or(0));
                    let key = u16::from(p3.get(idx).copied().unwrap_or(0));
                    [
                        u8::try_from((cyan * key + 127) / 255).unwrap_or(0),
                        u8::try_from((magenta * key + 127) / 255).unwrap_or(0),
                        u8::try_from((yellow * key + 127) / 255).unwrap_or(0),
                        255,
                    ]
                }
                ProgressiveColorSpace::Ycck => {
                    let luma = p0.get(idx).copied().unwrap_or(0);
                    let cb = p1.get(idx).copied().unwrap_or(128);
                    let cr = p2.get(idx).copied().unwrap_or(128);
                    let key = u16::from(p3.get(idx).copied().unwrap_or(0));
                    let [red, green, blue] = ycbcr_to_rgb(luma, cb, cr);
                    let cyan = u16::from(255 - red);
                    let magenta = u16::from(255 - green);
                    let yellow = u16::from(255 - blue);
                    [
                        u8::try_from((cyan * key + 127) / 255).unwrap_or(0),
                        u8::try_from((magenta * key + 127) / 255).unwrap_or(0),
                        u8::try_from((yellow * key + 127) / 255).unwrap_or(0),
                        255,
                    ]
                }
            };
            let dst_off = (dst_row * target_w + dst_col) * 4;
            if let Some(dst_slot) = output.get_mut(dst_off..dst_off + 4) {
                dst_slot.copy_from_slice(&rgba);
            }
        }
    }

    Ok(output)
}
