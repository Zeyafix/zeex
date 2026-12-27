use std::mem::ManuallyDrop;

use windows::Win32::Graphics::{
    Direct2D::{
        Common::{
            D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
        },
        D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
        D2D1_BITMAP_PROPERTIES, D2D1_ELLIPSE, D2D1_LAYER_OPTIONS_NONE, D2D1_LAYER_PARAMETERS,
        D2D1_ROUNDED_RECT, ID2D1Geometry,
    },
    Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows_numerics::{Matrix3x2, Vector2};
use zeex_ui::{
    Palette, Rect, THUMBNAIL_CORNER_RADIUS_DP, ThumbnailFitRect, aspect_fit_rect,
    thumbnail_badge_rect, thumbnail_slot_rect,
};

use super::app_icons::AppIconBitmap;
use super::drawing::{Drawing, color};

const CUT_OPACITY: f32 = 0.52;
const BACKDROP_BLEND_DIVIDER: f32 = 0.45;
const PLAY_BADGE_DIAMETER_RATIO: f32 = 0.36;
const CORNER_BADGE_RADIUS_DP: f32 = 5.0;
const CORNER_BADGE_INNER_PAD_DP: f32 = 2.5;

pub(super) struct RowThumbnailDraw<'a> {
    pub(super) rect: Rect,
    pub(super) thumbnail_size: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) bgra_bytes: &'a [u8],
    pub(super) is_video: bool,
    pub(super) dimmed: bool,
    pub(super) badge_icon: Option<&'a AppIconBitmap>,
}

pub(super) struct RowAppIconDraw<'a> {
    pub(super) rect: Rect,
    pub(super) thumbnail_size: u32,
    pub(super) icon: &'a AppIconBitmap,
    pub(super) dimmed: bool,
}

pub(super) struct RowOverlayDraws<'a> {
    pub(super) thumbnails: &'a [RowThumbnailDraw<'a>],
    pub(super) app_icons: &'a [RowAppIconDraw<'a>],
}

pub(super) fn thumbnail_backdrop_color(palette: Palette, dimmed: bool) -> D2D1_COLOR_F {
    let surface = color(palette.surface);
    let divider = color(palette.divider);
    let keep = 1.0 - BACKDROP_BLEND_DIVIDER;
    D2D1_COLOR_F {
        r: surface.r * keep + divider.r * BACKDROP_BLEND_DIVIDER,
        g: surface.g * keep + divider.g * BACKDROP_BLEND_DIVIDER,
        b: surface.b * keep + divider.b * BACKDROP_BLEND_DIVIDER,
        a: if dimmed { CUT_OPACITY } else { 1.0 },
    }
}

impl Drawing {
    pub(super) fn draw_bgra_icon(&self, icon: &AppIconBitmap, dest: D2D_RECT_F, opacity: f32) {
        if icon.width == 0 || icon.height == 0 || icon.bgra_bytes.is_empty() {
            return;
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        unsafe {
            let Ok(bitmap) = self.dc.CreateBitmap(
                D2D_SIZE_U {
                    width: icon.width,
                    height: icon.height,
                },
                Some(icon.bgra_bytes.as_ptr().cast()),
                icon.width.saturating_mul(4),
                &raw const props,
            ) else {
                return;
            };
            self.dc.DrawBitmap(
                &bitmap,
                Some(&raw const dest),
                opacity,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
    }

    pub(super) fn draw_row_app_icon(&self, item: &RowAppIconDraw<'_>) {
        let icon_side_u32 = item
            .thumbnail_size
            .saturating_mul(4)
            .saturating_div(7)
            .clamp(24, 44);
        let max_side = item.rect.width.min(item.rect.height).saturating_sub(12);
        let side_u32 = icon_side_u32.min(max_side);
        if side_u32 <= 4 {
            return;
        }
        let side = f32::from(u16::try_from(side_u32).unwrap_or(32));
        let cx = f32::from(i16::try_from(item.rect.x).unwrap_or(0))
            + f32::from(u16::try_from(item.rect.width).unwrap_or(0)) * 0.5;
        let cy = f32::from(i16::try_from(item.rect.y).unwrap_or(0))
            + f32::from(u16::try_from(item.rect.height).unwrap_or(0)) * 0.5;
        let half = side * 0.5;
        let dest = D2D_RECT_F {
            left: cx - half,
            top: cy - half,
            right: cx + half,
            bottom: cy + half,
        };
        let opacity = if item.dimmed { CUT_OPACITY } else { 1.0 };
        self.draw_bgra_icon(item.icon, dest, opacity);
    }

    pub(super) fn draw_row_thumbnail(&self, palette: Palette, thumb: &RowThumbnailDraw<'_>) {
        let Some(slot) = thumbnail_slot_rect(thumb.rect, thumb.thumbnail_size) else {
            return;
        };
        let Some(fit) = aspect_fit_rect(slot, thumb.width, thumb.height) else {
            return;
        };
        let dst = D2D_RECT_F {
            left: slot.x,
            top: slot.y,
            right: slot.x + slot.width,
            bottom: slot.y + slot.height,
        };
        let fit_rect = D2D_RECT_F {
            left: fit.x,
            top: fit.y,
            right: fit.x + fit.width,
            bottom: fit.y + fit.height,
        };
        let radius = f32::from(u16::try_from(THUMBNAIL_CORNER_RADIUS_DP).unwrap_or(8));
        let rounded = D2D1_ROUNDED_RECT {
            rect: dst,
            radiusX: radius,
            radiusY: radius,
        };
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let opacity = if thumb.dimmed { CUT_OPACITY } else { 1.0 };
        let cx = slot.x + slot.width * 0.5;
        let cy = slot.y + slot.height * 0.5;

        unsafe {
            let Ok(bitmap) = self.dc.CreateBitmap(
                D2D_SIZE_U {
                    width: thumb.width,
                    height: thumb.height,
                },
                Some(thumb.bgra_bytes.as_ptr().cast()),
                thumb.width.saturating_mul(4),
                &raw const props,
            ) else {
                return;
            };
            let Ok(rounded_geom) = self
                .factory
                .CreateRoundedRectangleGeometry(&raw const rounded)
            else {
                return;
            };
            let mask: ID2D1Geometry = rounded_geom.into();
            let mut layer_params = D2D1_LAYER_PARAMETERS {
                contentBounds: dst,
                geometricMask: ManuallyDrop::new(Some(mask)),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS_NONE,
            };
            self.dc.PushLayer(&raw const layer_params, None);
            ManuallyDrop::drop(&mut layer_params.geometricMask);
            ManuallyDrop::drop(&mut layer_params.opacityBrush);

            self.brush
                .SetColor(&thumbnail_backdrop_color(palette, thumb.dimmed));
            self.dc.FillRectangle(&raw const dst, &self.brush);
            self.dc.DrawBitmap(
                &bitmap,
                Some(&raw const fit_rect),
                opacity,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
            if thumb.is_video {
                self.draw_video_play_badge(cx, cy, slot.width, opacity);
            }
            self.dc.PopLayer();

            let mut border = color(palette.divider);
            border.a = opacity;
            self.brush.SetColor(&raw const border);
            self.dc
                .DrawRoundedRectangle(&raw const rounded, &self.brush, 1.0, None);
        }
        self.draw_thumbnail_corner_badge(palette, slot, thumb.badge_icon, opacity);
    }

    fn draw_thumbnail_corner_badge(
        &self,
        palette: Palette,
        slot: ThumbnailFitRect,
        badge_icon: Option<&AppIconBitmap>,
        opacity: f32,
    ) {
        let Some(badge) = thumbnail_badge_rect(slot) else {
            return;
        };
        let plate_rect = D2D_RECT_F {
            left: badge.x,
            top: badge.y,
            right: badge.x + badge.width,
            bottom: badge.y + badge.height,
        };
        let plate = D2D1_ROUNDED_RECT {
            rect: plate_rect,
            radiusX: CORNER_BADGE_RADIUS_DP,
            radiusY: CORNER_BADGE_RADIUS_DP,
        };
        let mut plate_bg = color(palette.surface);
        plate_bg.a = opacity;
        let mut plate_border = color(palette.divider);
        plate_border.a = opacity;
        unsafe {
            self.brush.SetColor(&raw const plate_bg);
            self.dc.FillRoundedRectangle(&raw const plate, &self.brush);
        }
        let inner = D2D_RECT_F {
            left: badge.x + CORNER_BADGE_INNER_PAD_DP,
            top: badge.y + CORNER_BADGE_INNER_PAD_DP,
            right: badge.x + badge.width - CORNER_BADGE_INNER_PAD_DP,
            bottom: badge.y + badge.height - CORNER_BADGE_INNER_PAD_DP,
        };
        if let Some(icon) = badge_icon {
            self.draw_bgra_icon(icon, inner, opacity);
        } else {
            self.draw_corner_fallback_glyph(palette, inner, opacity);
        }
        unsafe {
            self.brush.SetColor(&raw const plate_border);
            self.dc
                .DrawRoundedRectangle(&raw const plate, &self.brush, 1.0, None);
        }
    }

    fn draw_corner_fallback_glyph(&self, palette: Palette, rect: D2D_RECT_F, opacity: f32) {
        let mut glyph = color(palette.muted);
        glyph.a = opacity;
        let w = (rect.right - rect.left).max(4.0);
        let h = (rect.bottom - rect.top).max(4.0);
        let box_rect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: rect.left + w * 0.12,
                top: rect.top + h * 0.24,
                right: rect.right - w * 0.24,
                bottom: rect.bottom - h * 0.12,
            },
            radiusX: 1.5,
            radiusY: 1.5,
        };
        let p_from = Vector2 {
            X: rect.left + w * 0.44,
            Y: rect.top + h * 0.56,
        };
        let p_tip = Vector2 {
            X: rect.right - w * 0.12,
            Y: rect.top + h * 0.12,
        };
        let p_h = Vector2 {
            X: rect.right - w * 0.42,
            Y: rect.top + h * 0.12,
        };
        let p_v = Vector2 {
            X: rect.right - w * 0.12,
            Y: rect.top + h * 0.42,
        };
        unsafe {
            self.brush.SetColor(&raw const glyph);
            self.dc
                .DrawRoundedRectangle(&raw const box_rect, &self.brush, 1.3, None);
            self.dc
                .DrawLine(p_from, p_tip, &self.brush, 1.4, &self.round_stroke);
            self.dc
                .DrawLine(p_h, p_tip, &self.brush, 1.4, &self.round_stroke);
            self.dc
                .DrawLine(p_v, p_tip, &self.brush, 1.4, &self.round_stroke);
        }
    }

    fn draw_video_play_badge(&self, cx: f32, cy: f32, side: f32, opacity: f32) {
        let badge_r = side * PLAY_BADGE_DIAMETER_RATIO * 0.5;
        unsafe {
            self.brush.SetColor(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.67 * opacity,
            });
            self.dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { X: cx, Y: cy },
                    radiusX: badge_r,
                    radiusY: badge_r,
                },
                &self.brush,
            );
            self.brush.SetColor(&D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: opacity,
            });
            let p0 = Vector2 {
                X: cx - badge_r * 0.28,
                Y: cy - badge_r * 0.34,
            };
            let p1 = Vector2 {
                X: cx + badge_r * 0.36,
                Y: cy,
            };
            let p2 = Vector2 {
                X: cx - badge_r * 0.28,
                Y: cy + badge_r * 0.34,
            };
            self.dc
                .DrawLine(p0, p1, &self.brush, 1.8, &self.round_stroke);
            self.dc
                .DrawLine(p1, p2, &self.brush, 1.8, &self.round_stroke);
            self.dc
                .DrawLine(p2, p0, &self.brush, 1.8, &self.round_stroke);
        }
    }
}

#[cfg(test)]
mod tests {
    use zeex_ui::Palette;

    use super::{CUT_OPACITY, thumbnail_backdrop_color};

    #[test]
    fn backdrop_blends_surface_and_divider_and_dims_for_cut_rows() {
        let light = thumbnail_backdrop_color(Palette::LIGHT, false);
        let dark = thumbnail_backdrop_color(Palette::DARK, false);
        let dark_cut = thumbnail_backdrop_color(Palette::DARK, true);
        assert!((light.a - 1.0).abs() < f32::EPSILON);
        assert!(light.r > 0.9 && light.r < 1.0);
        assert!(dark.r > 0.12 && dark.r < 0.22);
        assert!((dark_cut.a - CUT_OPACITY).abs() < f32::EPSILON);
    }
}
