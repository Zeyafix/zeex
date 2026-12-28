use crate::Rect;

pub const THUMBNAIL_SLOT_BASE_DP: u32 = 56;
pub const THUMBNAIL_SLOT_MIN_DP: u32 = 44;
pub const THUMBNAIL_SLOT_MAX_DP: u32 = 84;
pub const THUMBNAIL_SLOT_PAD_DP: u32 = 6;
pub const THUMBNAIL_CORNER_RADIUS_DP: u32 = 8;

#[derive(Debug, Copy, Clone, PartialEq)]
pub struct ThumbnailFitRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[must_use]
pub fn requested_thumbnail_pixels(slot_dp: u32, dpi_scale_hundredths: u32) -> u32 {
    let scaled = slot_dp
        .saturating_mul(dpi_scale_hundredths.max(50))
        .saturating_add(99)
        / 100;
    let floored = scaled.max(128);
    let bucketed = floored.div_ceil(32).saturating_mul(32);
    bucketed.clamp(128, 192)
}

#[must_use]
pub fn thumbnail_slot_rect(icon_rect: Rect, target_size_dp: u32) -> Option<ThumbnailFitRect> {
    let pad = THUMBNAIL_SLOT_PAD_DP.saturating_mul(2);
    let avail_w = icon_rect.width.saturating_sub(pad);
    let avail_h = icon_rect.height.saturating_sub(pad);
    let side = avail_w.min(avail_h).min(target_size_dp);
    if side <= 1 {
        return None;
    }
    let side_f = f32::from(u16::try_from(side).unwrap_or(u16::MAX));
    let x_f = f32::from(i16::try_from(icon_rect.x).unwrap_or(0));
    let y_f = f32::from(i16::try_from(icon_rect.y).unwrap_or(0));
    let w_f = f32::from(u16::try_from(icon_rect.width).unwrap_or(u16::MAX));
    let h_f = f32::from(u16::try_from(icon_rect.height).unwrap_or(u16::MAX));
    Some(ThumbnailFitRect {
        x: x_f + (w_f - side_f) * 0.5,
        y: y_f + (h_f - side_f) * 0.5,
        width: side_f,
        height: side_f,
    })
}

#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn aspect_fit_rect(
    slot: ThumbnailFitRect,
    image_width: u32,
    image_height: u32,
) -> Option<ThumbnailFitRect> {
    if image_width == 0 || image_height == 0 || slot.width <= 0.0 || slot.height <= 0.0 {
        return None;
    }
    let bw = f64::from(image_width);
    let bh = f64::from(image_height);
    let sw = f64::from(slot.width);
    let sh = f64::from(slot.height);
    let scale = (sw / bw).min(sh / bh);
    let draw_w = (bw * scale).clamp(1.0, sw);
    let draw_h = (bh * scale).clamp(1.0, sh);
    Some(ThumbnailFitRect {
        x: (f64::from(slot.x) + (sw - draw_w) * 0.5) as f32,
        y: (f64::from(slot.y) + (sh - draw_h) * 0.5) as f32,
        width: draw_w as f32,
        height: draw_h as f32,
    })
}

#[must_use]
pub fn thumbnail_badge_rect(slot: ThumbnailFitRect) -> Option<ThumbnailFitRect> {
    let min_side = slot.width.min(slot.height);
    if min_side < 24.0 {
        return None;
    }
    let size = (min_side * 0.36).clamp(18.0, 28.0).min(min_side * 0.48);
    let inset = 2.0_f32;
    Some(ThumbnailFitRect {
        x: slot.x + slot.width - size - inset,
        y: slot.y + slot.height - size - inset,
        width: size,
        height: size,
    })
}
