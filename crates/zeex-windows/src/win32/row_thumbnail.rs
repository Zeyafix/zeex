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
use zeex_ui::{Palette, Rect, THUMBNAIL_CORNER_RADIUS_DP, aspect_fit_rect, thumbnail_slot_rect};

use super::drawing::{Drawing, color};

const CUT_OPACITY: f32 = 0.52;
const BACKDROP_BLEND_DIVIDER: f32 = 0.45;
const PLAY_BADGE_DIAMETER_RATIO: f32 = 0.36;

pub(super) struct RowThumbnailDraw<'a> {
    pub(super) rect: Rect,
    pub(super) thumbnail_size: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) bgra_bytes: &'a [u8],
    pub(super) is_video: bool,
    pub(super) dimmed: bool,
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
