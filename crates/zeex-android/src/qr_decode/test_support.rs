use qrcodegen::{Mask, QrCode, QrCodeEcc, QrSegment, Version};

use super::detect::{Homography, Point};
use super::frame::{f64_to_isize, usize_to_f64};

pub(crate) fn encode_cli_qr(payload: &str) -> Option<QrCode> {
    QrCode::encode_text(payload, QrCodeEcc::Medium).ok()
}

pub(crate) fn encode_windows_style_qr(payload: &str) -> Option<QrCode> {
    let segs = [QrSegment::make_bytes(payload.as_bytes())];
    QrCode::encode_segments_advanced(
        &segs,
        QrCodeEcc::Medium,
        Version::MIN,
        Version::new(10),
        None,
        false,
    )
    .ok()
}

pub(crate) fn encode_with_mask(payload: &str, ecc: QrCodeEcc, mask: u8) -> Option<QrCode> {
    let segs = [QrSegment::make_bytes(payload.as_bytes())];
    QrCode::encode_segments_advanced(
        &segs,
        ecc,
        Version::MIN,
        Version::new(10),
        Some(Mask::new(mask)),
        false,
    )
    .ok()
}

pub(crate) fn render_qr_grayscale(
    qr: &QrCode,
    scale: usize,
    quiet: usize,
    stride_padding: usize,
) -> (usize, usize, usize, Vec<u8>) {
    let size = usize::try_from(qr.size()).unwrap_or(0);
    let width = (size + quiet * 2) * scale;
    let height = width;
    let row_stride = width + stride_padding;
    let mut pixels = vec![240_u8; height * row_stride];
    for r in 0..size {
        for c in 0..size {
            if qr.get_module(i32::try_from(c).unwrap_or(0), i32::try_from(r).unwrap_or(0)) {
                for dy in 0..scale {
                    let py = (r + quiet) * scale + dy;
                    for dx in 0..scale {
                        let px = (c + quiet) * scale + dx;
                        if let Some(slot) = pixels.get_mut(py * row_stride + px) {
                            *slot = 18;
                        }
                    }
                }
            }
        }
    }
    (width, height, row_stride, pixels)
}

pub(super) fn qr_to_module_grid(qr: &QrCode) -> (usize, Vec<bool>) {
    let size = usize::try_from(qr.size()).unwrap_or(0);
    let mut grid = vec![false; size * size];
    for r in 0..size {
        for c in 0..size {
            if let Some(slot) = grid.get_mut(r * size + c) {
                *slot = qr.get_module(i32::try_from(c).unwrap_or(0), i32::try_from(r).unwrap_or(0));
            }
        }
    }
    (size, grid)
}

fn sample_qr_module(qr: &QrCode, u: f64, v: f64) -> u8 {
    let size = usize::try_from(qr.size()).unwrap_or(0);
    let col = f64_to_isize(u.floor());
    let row = f64_to_isize(v.floor());
    if col < 0 || row < 0 {
        return 238;
    }
    let (Ok(uc), Ok(ur)) = (usize::try_from(col), usize::try_from(row)) else {
        return 238;
    };
    if uc >= size || ur >= size {
        return 238;
    }
    if qr.get_module(
        i32::try_from(uc).unwrap_or(0),
        i32::try_from(ur).unwrap_or(0),
    ) {
        24
    } else {
        238
    }
}

#[derive(Clone, Copy)]
pub(super) struct RenderSpec {
    pub(super) out_w: usize,
    pub(super) out_h: usize,
    pub(super) angle_deg: f64,
    pub(super) persp_x: f64,
    pub(super) persp_y: f64,
    pub(super) lighting_gradient: bool,
    pub(super) noise_seed: u32,
}

pub(super) fn render_transformed(qr: &QrCode, spec: RenderSpec) -> Vec<u8> {
    let out_w = spec.out_w;
    let out_h = spec.out_h;
    let size = usize_to_f64(usize::try_from(qr.size()).unwrap_or(21));
    let half = size * 0.5;
    let canvas_min = usize_to_f64(out_w.min(out_h));
    let mod_px = (canvas_min * 0.56) / size;
    let cx = usize_to_f64(out_w) * 0.5;
    let cy = usize_to_f64(out_h) * 0.5;
    let rad = spec.angle_deg.to_radians();
    let cos_a = rad.cos();
    let sin_a = rad.sin();

    let corners_mod = [
        Point::new(0.0, 0.0),
        Point::new(size, 0.0),
        Point::new(0.0, size),
        Point::new(size, size),
    ];
    let mut corners_img = [Point::new(0.0, 0.0); 4];
    for idx in 0..4 {
        let corner = corners_mod
            .get(idx)
            .copied()
            .unwrap_or(Point::new(0.0, 0.0));
        let lx = corner.x - half;
        let ly = corner.y - half;
        let rx = lx.mul_add(cos_a, -(ly * sin_a));
        let ry = lx.mul_add(sin_a, ly * cos_a);
        let denom = 1.0 + spec.persp_x * (rx / size) + spec.persp_y * (ry / size);
        let px = cx + (rx * mod_px) / denom;
        let py = cy + (ry * mod_px) / denom;
        if let Some(slot) = corners_img.get_mut(idx) {
            *slot = Point::new(px, py);
        }
    }
    let inv = Homography::from_quad(corners_img, corners_mod);
    let mut out = vec![235_u8; out_w * out_h];
    let mut rng = spec.noise_seed;
    for py in 0..out_h {
        for px in 0..out_w {
            let mut luma = inv
                .and_then(|hom| hom.map(usize_to_f64(px) + 0.5, usize_to_f64(py) + 0.5))
                .map_or(235_u8, |pt| sample_qr_module(qr, pt.x, pt.y));
            if spec.lighting_gradient {
                let gx = usize_to_f64(px) / usize_to_f64(out_w);
                let gy = usize_to_f64(py) / usize_to_f64(out_h);
                let factor = 0.45 + 0.55 * gx.mul_add(0.6, gy * 0.4);
                let scaled = (f64::from(luma) * factor).clamp(8.0, 250.0);
                luma = u8::try_from(f64_to_isize(scaled.round()).clamp(0, 255)).unwrap_or(luma);
            }
            if spec.noise_seed != 0 {
                rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let bucket = rng >> 24;
                if bucket < 7 {
                    luma = if (rng & 1) == 0 { 10 } else { 248 };
                } else {
                    let jitter = i16::try_from((rng >> 18) & 0x1f).unwrap_or(0) - 16;
                    let adjusted = (i16::from(luma) + jitter).clamp(0, 255);
                    luma = u8::try_from(adjusted).unwrap_or(luma);
                }
            }
            if let Some(slot) = out.get_mut(py * out_w + px) {
                *slot = luma;
            }
        }
    }
    out
}
