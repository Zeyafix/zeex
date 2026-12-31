use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::{
    Direct2D::{
        Common::{
            D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_GRADIENT_STOP,
            D2D1_PIXEL_FORMAT,
        },
        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_CLIP,
        D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
        D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_ROUNDED_RECT,
    },
    DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
    Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
    Gdi::HDC,
};
use windows::core::{Result, w};
use windows_numerics::Vector2;
use zeex_core::ImageNavigationDirection;
use zeex_ui::{
    ActionIcon, IMAGE_EDGE_FEEDBACK_STYLE, ImageEdgeFeedbackFrame, ImageEdgeFeedbackKind, Palette,
    ROW_STYLE, StorageVolumeView, compute_image_edge_feedback_geometry,
};

use crate::qr::QrCode;

use super::drawing::{Drawing, VolumeVisualState, color};

#[derive(Clone, Copy)]
pub(super) struct ImageEdgeFeedbackDraw {
    pub(super) frame: ImageEdgeFeedbackFrame,
    pub(super) tap_y_dip: Option<f32>,
}

#[derive(Clone, Copy)]
pub(super) struct SettingsCategoryVisual {
    pub(super) dpi: u16,
    pub(super) font_scale_pct: u16,
    pub(super) palette: Palette,
    pub(super) icon: ActionIcon,
    pub(super) pressed: bool,
    pub(super) focused: bool,
}

fn color_with_alpha(rgb: u32, alpha_permille: u16) -> D2D1_COLOR_F {
    let mut c = color(rgb);
    c.a = f32::from(alpha_permille.min(1000)) / 1000.0;
    c
}

impl Drawing {
    pub(super) fn render_qr(
        &self,
        hdc: HDC,
        bounds: &RECT,
        dpi: u16,
        palette: Palette,
        qr: &QrCode,
    ) -> Result<()> {
        let dpi_f = f32::from(dpi.max(1));
        let width_px = (bounds.right - bounds.left).max(1);
        let height_px = (bounds.bottom - bounds.top).max(1);
        let width_dip = f32::from(u16::try_from(width_px).unwrap_or(u16::MAX)) * 96.0 / dpi_f;
        let height_dip = f32::from(u16::try_from(height_px).unwrap_or(u16::MAX)) * 96.0 / dpi_f;
        let side_dip = width_dip.min(height_dip);
        let total_modules = u16::try_from(qr.size().saturating_add(8)).unwrap_or(u16::MAX);
        let cell = (side_dip / f32::from(total_modules)).max(1.0);
        let card = cell * f32::from(total_modules);
        let origin_x = (width_dip - card) / 2.0;
        let origin_y = (height_dip - card) / 2.0;
        let quiet = cell * 4.0;
        unsafe {
            self.dc.BindDC(hdc, bounds)?;
            self.dc.SetDpi(dpi_f, dpi_f);
            self.dc.BeginDraw();
            self.dc.Clear(Some(&color(palette.surface)));
            let card_rect = D2D_RECT_F {
                left: origin_x,
                top: origin_y,
                right: origin_x + card,
                bottom: origin_y + card,
            };
            self.brush.SetColor(&color(0xff_ff_ff));
            self.dc.FillRectangle(&raw const card_rect, &self.brush);
            self.brush.SetColor(&color(palette.muted));
            self.dc
                .DrawRectangle(&raw const card_rect, &self.brush, 1.0, None);
            self.brush.SetColor(&color(0x0011_1116));
            for row in 0..qr.size() {
                let y = origin_y + quiet + f32::from(u16::try_from(row).unwrap_or(0)) * cell;
                for col in 0..qr.size() {
                    if qr.is_dark(row, col) {
                        let x =
                            origin_x + quiet + f32::from(u16::try_from(col).unwrap_or(0)) * cell;
                        self.dc.FillRectangle(
                            &D2D_RECT_F {
                                left: x,
                                top: y,
                                right: x + cell,
                                bottom: y + cell,
                            },
                            &self.brush,
                        );
                    }
                }
            }
            self.dc.EndDraw(None, None)
        }
    }

    pub(super) fn render_sas_card(
        &mut self,
        hdc: HDC,
        bounds: &RECT,
        dpi: u16,
        font_scale_pct: u16,
        palette: Palette,
        verification_code: Option<&str>,
    ) -> Result<()> {
        let dpi_f = f32::from(dpi.max(1));
        let view_w =
            f32::from(u16::try_from((bounds.right - bounds.left).max(1)).unwrap_or(u16::MAX))
                * 96.0
                / dpi_f;
        let view_h =
            f32::from(u16::try_from((bounds.bottom - bounds.top).max(1)).unwrap_or(u16::MAX))
                * 96.0
                / dpi_f;
        let scale = f32::from(font_scale_pct.max(100)) / 100.0;
        let (family, title_size, border_color, headline, caption, headline_color) =
            if let Some(code) = verification_code {
                (
                    w!("Consolas"),
                    (32.0 * scale).clamp(22.0, 48.0),
                    palette.divider,
                    code,
                    "Match this 6-digit code on your phone",
                    palette.ink,
                )
            } else {
                (
                    w!("Segoe UI"),
                    (17.0 * scale).clamp(14.0, 26.0),
                    palette.danger,
                    "Trusted HTTP — unencrypted local network",
                    "Approve on your phone only if you started this request",
                    palette.danger,
                )
            };
        let title_format = self.create_centered_format(family, true, title_size)?;
        let caption_format =
            self.create_centered_format(w!("Segoe UI"), false, (14.0 * scale).clamp(12.0, 22.0))?;
        let card = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 1.0,
                top: 1.0,
                right: (view_w - 1.0).max(2.0),
                bottom: (view_h - 1.0).max(2.0),
            },
            radiusX: 8.0,
            radiusY: 8.0,
        };
        let pad_x = 16.0_f32;
        let split_y = view_h * 0.58;
        let top_rect = D2D_RECT_F {
            left: pad_x,
            top: 8.0,
            right: (view_w - pad_x).max(pad_x + 1.0),
            bottom: split_y.max(12.0),
        };
        let bottom_rect = D2D_RECT_F {
            left: pad_x,
            top: split_y,
            right: (view_w - pad_x).max(pad_x + 1.0),
            bottom: (view_h - 8.0).max(split_y + 1.0),
        };
        let headline_wide: Vec<u16> = headline.encode_utf16().collect();
        let caption_wide: Vec<u16> = caption.encode_utf16().collect();
        unsafe {
            self.dc.BindDC(hdc, bounds)?;
            self.dc.SetDpi(dpi_f, dpi_f);
            self.dc.BeginDraw();
            self.dc.Clear(Some(&color(palette.surface)));
            self.brush.SetColor(&color(border_color));
            self.dc
                .DrawRoundedRectangle(&raw const card, &self.brush, 1.5, None);
            self.brush.SetColor(&color(headline_color));
            self.dc.DrawText(
                &headline_wide,
                &title_format,
                &raw const top_rect,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            self.brush.SetColor(&color(palette.muted));
            self.dc.DrawText(
                &caption_wide,
                &caption_format,
                &raw const bottom_rect,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            self.dc.EndDraw(None, None)
        }
    }

    fn draw_usage_bar_d2d(&self, rect: D2D_RECT_F, palette: Palette, volume: &StorageVolumeView) {
        let radius = ((rect.bottom - rect.top) * 0.5).max(1.0);
        let track = D2D1_ROUNDED_RECT {
            rect,
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.brush.SetColor(&color(palette.divider));
            self.dc.FillRoundedRectangle(&raw const track, &self.brush);
            if volume.usage_known && volume.usage_permille > 0 {
                let ratio = f32::from(volume.usage_permille.min(1000)) / 1000.0;
                let width = (rect.right - rect.left).max(0.0);
                let fill_w = (width * ratio).max(rect.bottom - rect.top).min(width);
                let fill = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: rect.left,
                        top: rect.top,
                        right: rect.left + fill_w,
                        bottom: rect.bottom,
                    },
                    radiusX: radius,
                    radiusY: radius,
                };
                let bar_color = if volume.high_usage {
                    palette.danger
                } else {
                    palette.folder
                };
                self.brush.SetColor(&color(bar_color));
                self.dc.FillRoundedRectangle(&raw const fill, &self.brush);
            }
        }
    }

    fn begin_volume_surface(
        &self,
        hdc: HDC,
        bounds: &RECT,
        visual: VolumeVisualState,
        filled: bool,
        radius_cap: f32,
    ) -> Result<(f32, f32, f32)> {
        let dpi_f = f32::from(visual.dpi.max(1));
        let view_w =
            f32::from(u16::try_from((bounds.right - bounds.left).max(1)).unwrap_or(u16::MAX))
                * 96.0
                / dpi_f;
        let view_h =
            f32::from(u16::try_from((bounds.bottom - bounds.top).max(1)).unwrap_or(u16::MAX))
                * 96.0
                / dpi_f;
        let radius = radius_cap.min(view_h * 0.25);
        unsafe {
            self.dc.BindDC(hdc, bounds)?;
            self.dc.SetDpi(dpi_f, dpi_f);
            self.dc.BeginDraw();
            self.dc.Clear(Some(&color(visual.palette.surface)));
            let frame = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: 0.75,
                    top: 0.75,
                    right: (view_w - 0.75).max(1.0),
                    bottom: (view_h - 0.75).max(1.0),
                },
                radiusX: radius,
                radiusY: radius,
            };
            if filled {
                self.brush.SetColor(&color(visual.palette.selected));
                self.dc.FillRoundedRectangle(&raw const frame, &self.brush);
            }
            self.brush.SetColor(&color(visual.palette.divider));
            self.dc
                .DrawRoundedRectangle(&raw const frame, &self.brush, 1.0, None);
        }
        Ok((view_w, view_h, radius))
    }

    fn finish_volume_surface(
        &self,
        visual: VolumeVisualState,
        view_w: f32,
        view_h: f32,
        radius: f32,
    ) -> Result<()> {
        unsafe {
            if visual.focused {
                let focus_rect = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: 1.5,
                        top: 1.5,
                        right: (view_w - 1.5).max(1.5),
                        bottom: (view_h - 1.5).max(1.5),
                    },
                    radiusX: radius,
                    radiusY: radius,
                };
                self.brush.SetColor(&color(visual.palette.folder));
                self.dc
                    .DrawRoundedRectangle(&raw const focus_rect, &self.brush, 2.0, None);
            }
            self.dc.EndDraw(None, None)
        }
    }

    pub(super) fn render_volume_trigger(
        &self,
        hdc: HDC,
        bounds: &RECT,
        visual: VolumeVisualState,
        volume: &StorageVolumeView,
    ) -> Result<()> {
        let (view_w, view_h, radius) =
            self.begin_volume_surface(hdc, bounds, visual, visual.highlighted, 6.0)?;
        let accent = if volume.high_usage {
            visual.palette.danger
        } else {
            visual.palette.folder
        };
        if view_w < 84.0 {
            let icon_size = 16.0_f32;
            let bar_w = (view_w - 14.0).clamp(16.0, 26.0);
            let bar_left = (view_w - bar_w) * 0.5;
            let bar_top = (view_h - 7.0).max(view_h * 0.72);
            self.stroke_action_icon(
                volume.icon,
                Vector2 {
                    x: view_w * 0.5,
                    y: view_h * 0.42,
                },
                icon_size,
                accent,
            );
            self.draw_usage_bar_d2d(
                D2D_RECT_F {
                    left: bar_left,
                    top: bar_top,
                    right: bar_left + bar_w,
                    bottom: (bar_top + 3.0).min(view_h - 2.0),
                },
                visual.palette,
                volume,
            );
            return self.finish_volume_surface(visual, view_w, view_h, radius);
        }

        let scale = f32::from(visual.font_scale_pct.max(100)) / 100.0;
        let label_fmt =
            self.create_left_format(w!("Segoe UI"), false, (12.5 * scale).clamp(11.0, 20.0))?;
        let caption = if volume.compact_summary.is_empty() {
            volume.label.clone()
        } else {
            format!("{} · {}", volume.label, volume.compact_summary)
        };
        let caption_wide: Vec<u16> = caption.encode_utf16().collect();
        let pad_x = 8.0_f32;
        let icon_size = 16.0_f32;
        let text_left = pad_x + icon_size + 6.0;
        let text_right = (view_w - pad_x).max(text_left + 1.0);
        let bar_h = 3.0_f32;
        let bar_top = (view_h - 7.0).max(view_h * 0.65);
        unsafe {
            self.stroke_action_icon(
                volume.icon,
                Vector2 {
                    x: pad_x + icon_size * 0.5,
                    y: view_h * 0.5,
                },
                icon_size,
                accent,
            );
            let text_rect = D2D_RECT_F {
                left: text_left,
                top: 2.0,
                right: text_right,
                bottom: (bar_top - 2.0).max(4.0),
            };
            self.brush.SetColor(&color(visual.palette.ink));
            self.dc.DrawText(
                &caption_wide,
                &label_fmt,
                &raw const text_rect,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            self.draw_usage_bar_d2d(
                D2D_RECT_F {
                    left: text_left,
                    top: bar_top,
                    right: text_right,
                    bottom: (bar_top + bar_h).min(view_h - 2.0),
                },
                visual.palette,
                volume,
            );
        }
        self.finish_volume_surface(visual, view_w, view_h, radius)
    }

    pub(super) fn render_volume_card(
        &self,
        hdc: HDC,
        bounds: &RECT,
        visual: VolumeVisualState,
        volume: &StorageVolumeView,
    ) -> Result<()> {
        let scale = f32::from(visual.font_scale_pct.max(100)) / 100.0;
        let title_fmt = self.create_left_format(
            w!("Segoe UI"),
            volume.active,
            (15.0 * scale).clamp(13.0, 24.0),
        )?;
        let meta_fmt =
            self.create_left_format(w!("Consolas"), false, (12.0 * scale).clamp(11.0, 20.0))?;
        let title_wide: Vec<u16> = volume_card_title(volume).encode_utf16().collect();
        let meta_wide: Vec<u16> = volume.usage_summary.encode_utf16().collect();
        let (view_w, view_h, radius) = self.begin_volume_surface(
            hdc,
            bounds,
            visual,
            volume.active || visual.highlighted,
            8.0,
        )?;
        let pad_x = 14.0_f32;
        let icon_size = 20.0_f32;
        let content_left = pad_x + icon_size + 12.0;
        let content_right = (view_w - pad_x).max(content_left + 1.0);
        let bar_h = 6.0_f32;
        let bar_top = (view_h * 0.50).max(26.0);
        let icon_color = if volume.high_usage {
            visual.palette.danger
        } else if volume.active {
            visual.palette.folder
        } else {
            visual.palette.muted
        };
        unsafe {
            self.stroke_action_icon(
                volume.icon,
                Vector2 {
                    x: pad_x + icon_size * 0.5,
                    y: view_h * 0.5,
                },
                icon_size,
                icon_color,
            );
            let title_rect = D2D_RECT_F {
                left: content_left,
                top: 6.0,
                right: content_right,
                bottom: (bar_top - 4.0).max(10.0),
            };
            self.brush.SetColor(&color(visual.palette.ink));
            self.dc.DrawText(
                &title_wide,
                &title_fmt,
                &raw const title_rect,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            self.draw_usage_bar_d2d(
                D2D_RECT_F {
                    left: content_left,
                    top: bar_top,
                    right: content_right,
                    bottom: bar_top + bar_h,
                },
                visual.palette,
                volume,
            );
            let meta_rect = D2D_RECT_F {
                left: content_left,
                top: bar_top + bar_h + 4.0,
                right: content_right,
                bottom: (view_h - 6.0).max(bar_top + bar_h + 6.0),
            };
            let meta_color = if volume.high_usage {
                visual.palette.danger
            } else {
                visual.palette.muted
            };
            self.brush.SetColor(&color(meta_color));
            self.dc.DrawText(
                &meta_wide,
                &meta_fmt,
                &raw const meta_rect,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        self.finish_volume_surface(visual, view_w, view_h, radius)
    }

    pub(super) fn render_settings_category_button(
        &self,
        hdc: HDC,
        bounds: &RECT,
        visual: SettingsCategoryVisual,
        raw_text: &str,
    ) -> Result<()> {
        let surface = VolumeVisualState {
            dpi: visual.dpi,
            font_scale_pct: visual.font_scale_pct,
            palette: visual.palette,
            highlighted: visual.pressed,
            focused: visual.focused,
        };
        let (view_w, view_h, radius) =
            self.begin_volume_surface(hdc, bounds, surface, visual.pressed, 8.0)?;
        let (title, subtitle) = raw_text
            .split_once('\n')
            .map_or((raw_text, ""), |(head, tail)| (head.trim(), tail.trim()));
        let scale = f32::from(visual.font_scale_pct.max(100)) / 100.0;
        let title_size = (15.5 * scale).clamp(13.0, 24.0);
        let subtitle_size = (12.5 * scale).clamp(11.0, 20.0);
        let title_fmt = self.create_left_format(w!("Segoe UI"), true, title_size)?;
        let pad_x = 16.0_f32;
        let icon_size = 20.0_f32.min((view_h - 10.0).max(14.0));
        let chevron_size = 16.0_f32.min((view_h - 12.0).max(12.0));
        let text_left = pad_x + icon_size + 14.0;
        let text_right = (view_w - pad_x - chevron_size - 10.0).max(text_left + 1.0);
        let title_wide: Vec<u16> = title.encode_utf16().collect();
        let show_subtitle = !subtitle.is_empty() && view_h >= title_size + subtitle_size + 18.0;
        unsafe {
            self.stroke_action_icon(
                visual.icon,
                Vector2 {
                    x: pad_x + icon_size * 0.5,
                    y: view_h * 0.5,
                },
                icon_size,
                visual.palette.folder,
            );
            self.stroke_action_icon(
                ActionIcon::ChevronRight,
                Vector2 {
                    x: view_w - pad_x - chevron_size * 0.5,
                    y: view_h * 0.5,
                },
                chevron_size,
                visual.palette.muted,
            );
            if show_subtitle {
                let subtitle_fmt = self.create_left_format(w!("Segoe UI"), false, subtitle_size)?;
                let subtitle_wide: Vec<u16> = subtitle.encode_utf16().collect();
                let split_y = view_h * 0.52;
                let title_rect = D2D_RECT_F {
                    left: text_left,
                    top: 6.0,
                    right: text_right,
                    bottom: split_y.max(10.0),
                };
                let subtitle_rect = D2D_RECT_F {
                    left: text_left,
                    top: (split_y - 2.0).max(8.0),
                    right: text_right,
                    bottom: (view_h - 6.0).max(split_y + 2.0),
                };
                self.brush.SetColor(&color(visual.palette.ink));
                self.dc.DrawText(
                    &title_wide,
                    &title_fmt,
                    &raw const title_rect,
                    &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
                self.brush.SetColor(&color(visual.palette.muted));
                self.dc.DrawText(
                    &subtitle_wide,
                    &subtitle_fmt,
                    &raw const subtitle_rect,
                    &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            } else {
                let title_rect = D2D_RECT_F {
                    left: text_left,
                    top: 2.0,
                    right: text_right,
                    bottom: (view_h - 2.0).max(4.0),
                };
                self.brush.SetColor(&color(visual.palette.ink));
                self.dc.DrawText(
                    &title_wide,
                    &title_fmt,
                    &raw const title_rect,
                    &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        }
        self.finish_volume_surface(surface, view_w, view_h, radius)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_image_bgra(
        &self,
        hdc: HDC,
        bounds: &RECT,
        dpi: u16,
        palette: Palette,
        width: u32,
        height: u32,
        bgra_bytes: Option<&[u8]>,
        zoom_pct: u32,
        pan_dip: (f32, f32),
        focused: bool,
        edge_feedback: Option<ImageEdgeFeedbackDraw>,
    ) -> Result<()> {
        let dpi_f = f32::from(dpi.max(1));
        let view_w =
            f32::from(u16::try_from((bounds.right - bounds.left).max(1)).unwrap_or(u16::MAX))
                * 96.0
                / dpi_f;
        let view_h =
            f32::from(u16::try_from((bounds.bottom - bounds.top).max(1)).unwrap_or(u16::MAX))
                * 96.0
                / dpi_f;
        let expected_len = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .and_then(|px| px.checked_mul(4));
        let valid_bgra = bgra_bytes
            .filter(|bytes| expected_len.is_some_and(|len| len > 0 && bytes.len() == len));

        unsafe {
            self.dc.BindDC(hdc, bounds)?;
            self.dc.SetDpi(dpi_f, dpi_f);
            self.dc.BeginDraw();
            self.dc.Clear(Some(&color(palette.surface)));
            if let Some(bgra_bytes) = valid_bgra {
                let props = D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_IGNORE,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                };
                let pitch = width.saturating_mul(4);
                let size = D2D_SIZE_U { width, height };
                if let Ok(bitmap) = self.dc.CreateBitmap(
                    size,
                    Some(bgra_bytes.as_ptr().cast()),
                    pitch,
                    &raw const props,
                ) {
                    let img_w = f32::from(u16::try_from(width).unwrap_or(u16::MAX)).max(1.0);
                    let img_h = f32::from(u16::try_from(height).unwrap_or(u16::MAX)).max(1.0);
                    let margin = 16.0_f32;
                    let avail_w = (view_w - margin * 2.0).max(1.0);
                    let avail_h = (view_h - margin * 2.0).max(1.0);
                    let base_scale = (avail_w / img_w).min(avail_h / img_h);
                    let zoom =
                        f32::from(u16::try_from(zoom_pct.clamp(100, 400)).unwrap_or(100)) / 100.0;
                    let draw_w = img_w * base_scale * zoom;
                    let draw_h = img_h * base_scale * zoom;
                    let max_pan_x = ((draw_w - view_w) / 2.0).max(0.0);
                    let max_pan_y = ((draw_h - view_h) / 2.0).max(0.0);
                    let pan_x = pan_dip.0.clamp(-max_pan_x, max_pan_x);
                    let pan_y = pan_dip.1.clamp(-max_pan_y, max_pan_y);
                    let left = (view_w - draw_w) / 2.0 + pan_x;
                    let top = (view_h - draw_h) / 2.0 + pan_y;
                    let dest = D2D_RECT_F {
                        left,
                        top,
                        right: left + draw_w,
                        bottom: top + draw_h,
                    };
                    self.dc.DrawBitmap(
                        &bitmap,
                        Some(&raw const dest),
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                }
            }
            if let Some(feedback) = edge_feedback {
                self.draw_image_edge_feedback(view_w, view_h, palette, feedback);
            }
            if focused {
                self.brush.SetColor(&color(palette.folder));
                let focus_rect = D2D_RECT_F {
                    left: 2.0,
                    top: 2.0,
                    right: (view_w - 2.0).max(2.0),
                    bottom: (view_h - 2.0).max(2.0),
                };
                self.dc
                    .DrawRectangle(&raw const focus_rect, &self.brush, 2.0, None);
            }
            self.dc.EndDraw(None, None)
        }
    }

    fn draw_image_edge_feedback(
        &self,
        view_w: f32,
        view_h: f32,
        palette: Palette,
        draw: ImageEdgeFeedbackDraw,
    ) {
        let style = IMAGE_EDGE_FEEDBACK_STYLE;
        let Some(geometry) = compute_image_edge_feedback_geometry(
            view_w,
            view_h,
            0.0,
            0.0,
            f32::from(ROW_STYLE.target),
            draw.tap_y_dip,
            f32::from(style.badge_size_dp),
            draw.frame.direction,
        ) else {
            return;
        };
        let edge_rgb = palette.resolve(draw.frame.edge_role);
        let backing_rgb = palette.resolve(draw.frame.backing_role);
        self.draw_edge_feedback_wash(view_h, &geometry, draw.frame, edge_rgb);
        self.draw_edge_feedback_badge(&geometry, draw.frame, edge_rgb, backing_rgb);
    }

    fn draw_edge_feedback_wash(
        &self,
        view_h: f32,
        geometry: &zeex_ui::ImageEdgeFeedbackGeometry,
        frame: ImageEdgeFeedbackFrame,
        edge_rgb: u32,
    ) {
        let (start_x, end_x) = match frame.direction {
            ImageNavigationDirection::Previous => (geometry.band_left, geometry.band_right),
            ImageNavigationDirection::Next => (geometry.band_right, geometry.band_left),
        };
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: color_with_alpha(edge_rgb, frame.wash_alpha_permille),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: color_with_alpha(edge_rgb, 0),
            },
        ];
        unsafe {
            if let Ok(collection) =
                self.dc
                    .CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            {
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 { x: start_x, y: 0.0 },
                    endPoint: Vector2 { x: end_x, y: 0.0 },
                };
                if let Ok(grad_brush) =
                    self.dc
                        .CreateLinearGradientBrush(&raw const props, None, &collection)
                {
                    let band = D2D_RECT_F {
                        left: geometry.band_left,
                        top: 0.0,
                        right: geometry.band_right,
                        bottom: view_h,
                    };
                    self.dc.FillRectangle(&raw const band, &grad_brush);
                }
            }
        }
    }

    fn draw_edge_feedback_badge(
        &self,
        geometry: &zeex_ui::ImageEdgeFeedbackGeometry,
        frame: ImageEdgeFeedbackFrame,
        edge_rgb: u32,
        backing_rgb: u32,
    ) {
        let style = IMAGE_EDGE_FEEDBACK_STYLE;
        let surface_alpha = u16::try_from(
            u32::from(style.badge_surface_alpha_permille)
                .saturating_mul(u32::from(frame.badge_alpha_permille))
                / 1000,
        )
        .unwrap_or(0);
        let border_alpha = u16::try_from(
            u32::from(style.badge_border_alpha_permille)
                .saturating_mul(u32::from(frame.badge_alpha_permille))
                / 1000,
        )
        .unwrap_or(0);
        let ellipse = D2D1_ELLIPSE {
            point: Vector2 {
                x: geometry.badge_center_x,
                y: geometry.badge_center_y,
            },
            radiusX: geometry.badge_radius,
            radiusY: geometry.badge_radius,
        };
        let icon = match frame.direction {
            ImageNavigationDirection::Previous => ActionIcon::ChevronLeft,
            ImageNavigationDirection::Next => ActionIcon::ChevronRight,
        };
        let scale = f32::from(style.icon_size_dp) / f32::from(ROW_STYLE.icon);
        let half = f32::from(ROW_STYLE.icon) / 2.0;
        let cx = geometry.badge_center_x + f32::from(frame.icon_offset_dp_tenths) / 10.0;
        let cy = geometry.badge_center_y;
        let map_point = |x: f32, y: f32| Vector2 {
            x: cx + (x - half) * scale,
            y: cy + (y - half) * scale,
        };
        let stroke_w = 2.2 * scale.max(0.5);
        unsafe {
            self.brush
                .SetColor(&color_with_alpha(backing_rgb, surface_alpha));
            self.dc.FillEllipse(&raw const ellipse, &self.brush);
            self.brush
                .SetColor(&color_with_alpha(edge_rgb, border_alpha));
            self.dc
                .DrawEllipse(&raw const ellipse, &self.brush, 1.5, None);
            self.brush
                .SetColor(&color_with_alpha(edge_rgb, frame.badge_alpha_permille));
            for stroke in icon.strokes() {
                for (&a, &b) in stroke.iter().zip(stroke.iter().skip(1)) {
                    self.dc.DrawLine(
                        map_point(f32::from(a.0), f32::from(a.1)),
                        map_point(f32::from(b.0), f32::from(b.1)),
                        &self.brush,
                        stroke_w,
                        &self.round_stroke,
                    );
                }
            }
            if frame.kind == ImageEdgeFeedbackKind::Boundary {
                let bar_x = match frame.direction {
                    ImageNavigationDirection::Previous => 6.0,
                    ImageNavigationDirection::Next => 18.0,
                };
                self.dc.DrawLine(
                    map_point(bar_x, 6.0),
                    map_point(bar_x, 18.0),
                    &self.brush,
                    stroke_w,
                    &self.round_stroke,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_transfer_progress_bar(
        &self,
        hdc: HDC,
        bounds: &RECT,
        dpi: u16,
        palette: Palette,
        percent: Option<u8>,
        indeterminate: bool,
        pulse_phase_permille: u16,
    ) -> Result<()> {
        let dpi_f = f32::from(dpi.max(1));
        let view_w =
            f32::from(u16::try_from((bounds.right - bounds.left).max(1)).unwrap_or(u16::MAX))
                * 96.0
                / dpi_f;
        let view_h =
            f32::from(u16::try_from((bounds.bottom - bounds.top).max(1)).unwrap_or(u16::MAX))
                * 96.0
                / dpi_f;
        let track_h = 6.0_f32.min(view_h);
        let top = ((view_h - track_h) / 2.0).max(0.0);
        let bottom = top + track_h;
        let radius = track_h / 2.0;
        let track = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 0.0,
                top,
                right: view_w,
                bottom,
            },
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.dc.BindDC(hdc, bounds)?;
            self.dc.SetDpi(dpi_f, dpi_f);
            self.dc.BeginDraw();
            self.dc.Clear(Some(&color(palette.surface)));
            self.brush.SetColor(&color(palette.divider));
            self.dc.FillRoundedRectangle(&raw const track, &self.brush);
            self.brush.SetColor(&color(palette.folder));
            if indeterminate {
                let seg_w = view_w * 0.34;
                let frac = f32::from(pulse_phase_permille.min(1000)) / 1000.0;
                let start = -seg_w + (view_w + seg_w) * frac;
                let left = start.clamp(0.0, view_w);
                let right = (start + seg_w).clamp(0.0, view_w);
                if right > left {
                    let fill = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left,
                            top,
                            right,
                            bottom,
                        },
                        radiusX: radius,
                        radiusY: radius,
                    };
                    self.dc.FillRoundedRectangle(&raw const fill, &self.brush);
                }
            } else if let Some(pct) = percent
                && pct > 0
            {
                let fill_w = (view_w * f32::from(pct.min(100)) / 100.0)
                    .max(track_h)
                    .min(view_w);
                let fill = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: 0.0,
                        top,
                        right: fill_w,
                        bottom,
                    },
                    radiusX: radius,
                    radiusY: radius,
                };
                self.dc.FillRoundedRectangle(&raw const fill, &self.brush);
            }
            self.dc.EndDraw(None, None)
        }
    }
}

fn volume_card_title(volume: &StorageVolumeView) -> String {
    let tag = if volume.active {
        "Active"
    } else if volume.readonly {
        "Read-only"
    } else if volume.removable {
        "Removable"
    } else {
        ""
    };
    if tag.is_empty() {
        volume.label.clone()
    } else {
        format!("{}  ·  {tag}", volume.label)
    }
}

pub(super) fn composite_rgba_to_bgra(rgba: &[u8], surface_rgb: u32, len: usize) -> Vec<u8> {
    let [_, sr, sg, sb] = surface_rgb.to_be_bytes();
    let mut out = vec![0_u8; len];
    let (dst_pixels, _) = out.as_chunks_mut::<4>();
    let (src_pixels, _) = rgba.as_chunks::<4>();
    for (dst, &[r, g, b, a]) in dst_pixels.iter_mut().zip(src_pixels.iter()) {
        if a == 255 {
            *dst = [b, g, r, 255];
        } else {
            let r = u16::from(r);
            let g = u16::from(g);
            let b = u16::from(b);
            let a = u16::from(a);
            let inv = 255_u16.saturating_sub(a);
            let out_b = u8::try_from((b * a + u16::from(sb) * inv) / 255).unwrap_or(0);
            let out_g = u8::try_from((g * a + u16::from(sg) * inv) / 255).unwrap_or(0);
            let out_r = u8::try_from((r * a + u16::from(sr) * inv) / 255).unwrap_or(0);
            *dst = [out_b, out_g, out_r, 255];
        }
    }
    out
}
