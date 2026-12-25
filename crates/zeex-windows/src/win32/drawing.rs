use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::{
    Direct2D::{
        Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT},
        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND,
        D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
        D2D1_LINE_JOIN_ROUND, D2D1_RENDER_TARGET_PROPERTIES, D2D1_ROUNDED_RECT,
        D2D1_STROKE_STYLE_PROPERTIES, D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory,
        ID2D1SolidColorBrush, ID2D1StrokeStyle,
    },
    DirectWrite::{
        DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_MEASURING_MODE_NATURAL,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
        DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_METRICS, DWRITE_TRIMMING,
        DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
        DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
    },
    Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
    Gdi::HDC,
};
use windows::core::{Result, w};
use windows_numerics::Vector2;
use zeex_ui::{
    ActionIcon, DrawCommand, IconKind, Palette, Point, ROW_STYLE, Rect, StorageVolumeView, Stroke,
};

use crate::qr::QrCode;

#[derive(Clone, Copy)]
pub(super) struct VolumeVisualState {
    pub(super) dpi: u16,
    pub(super) font_scale_pct: u16,
    pub(super) palette: Palette,
    pub(super) highlighted: bool,
    pub(super) focused: bool,
}

pub(super) struct ButtonVisual<'a> {
    pub(super) background: u32,
    pub(super) foreground: u32,
    pub(super) border: Option<u32>,
    pub(super) focus_color: Option<u32>,
    pub(super) icon: Option<ActionIcon>,
    pub(super) label: Option<&'a str>,
    pub(super) align_left: bool,
    pub(super) font_size: u16,
}

pub(super) struct Drawing {
    dc: ID2D1DCRenderTarget,
    write: IDWriteFactory,
    font: IDWriteTextFormat,
    font_size: u16,
    brush: ID2D1SolidColorBrush,
    round_stroke: ID2D1StrokeStyle,
}

fn color(rgb: u32) -> D2D1_COLOR_F {
    let [_, r, g, b] = rgb.to_be_bytes();
    D2D1_COLOR_F {
        r: f32::from(r) / 255.,
        g: f32::from(g) / 255.,
        b: f32::from(b) / 255.,
        a: 1.,
    }
}

fn create_font(write: &IDWriteFactory, size: u16) -> Result<IDWriteTextFormat> {
    unsafe {
        let font = write.CreateTextFormat(
            w!("Segoe UI"),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            f32::from(size.max(8)),
            w!("en-US"),
        )?;
        font.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        font.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let ellipsis = write.CreateEllipsisTrimmingSign(&font)?;
        font.SetTrimming(
            &DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                ..Default::default()
            },
            &ellipsis,
        )?;
        Ok(font)
    }
}

fn dip(value: i32) -> f32 {
    f32::from(i16::try_from(value).unwrap_or(i16::MAX))
}

fn to_d2d_rect(rect: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: dip(rect.x),
        top: dip(rect.y),
        right: dip(rect.right()),
        bottom: dip(rect.bottom()),
    }
}

impl Drawing {
    pub(super) fn new() -> Result<Self> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dc = factory.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                ..Default::default()
            })?;
            let brush = dc.CreateSolidColorBrush(&color(0), None)?;
            let round_stroke = factory.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    ..Default::default()
                },
                None,
            )?;
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let font_size = u16::from(ROW_STYLE.text);
            let font = create_font(&write, font_size)?;
            Ok(Self {
                dc,
                write,
                font,
                font_size,
                brush,
                round_stroke,
            })
        }
    }

    fn ensure_font(&mut self, size: u16) -> Result<()> {
        let size = size.max(8);
        if self.font_size != size {
            self.font = create_font(&self.write, size)?;
            self.font_size = size;
        }
        Ok(())
    }

    fn stroke_icon(&self, icon: IconKind, center: Point, size: u16, scale_permille: u16, ink: u32) {
        let path: Stroke = ROW_STYLE.stroke(icon);
        let scale =
            f32::from(scale_permille) / 1000.0 * (f32::from(size) / f32::from(ROW_STYLE.icon));
        let half = f32::from(ROW_STYLE.icon) / 2.0;
        let cx = dip(center.x);
        let cy = dip(center.y);
        let point = |(a, b): (u8, u8)| Vector2 {
            X: cx + (f32::from(a) - half) * scale,
            Y: cy + (f32::from(b) - half) * scale,
        };
        unsafe {
            self.brush.SetColor(&color(ink));
            for (&a, &b) in path.iter().zip(path.iter().skip(1)) {
                self.dc.DrawLine(
                    point(a),
                    point(b),
                    &self.brush,
                    2.0 * scale.max(0.25),
                    &self.round_stroke,
                );
            }
        }
    }

    fn stroke_action_icon(&self, icon: ActionIcon, center: Vector2, size_dip: f32, ink: u32) {
        let scale = size_dip / f32::from(ROW_STYLE.icon);
        let half = f32::from(ROW_STYLE.icon) / 2.0;
        let width = (1.9 * scale).max(1.2);
        let point = |(a, b): (u8, u8)| Vector2 {
            X: center.X + (f32::from(a) - half) * scale,
            Y: center.Y + (f32::from(b) - half) * scale,
        };
        unsafe {
            self.brush.SetColor(&color(ink));
            for stroke in icon.strokes() {
                for (&a, &b) in stroke.iter().zip(stroke.iter().skip(1)) {
                    self.dc
                        .DrawLine(point(a), point(b), &self.brush, width, &self.round_stroke);
                }
            }
        }
    }

    pub(super) fn render_button(
        &mut self,
        hdc: HDC,
        bounds: &RECT,
        dpi: u16,
        palette: Palette,
        visual: &ButtonVisual<'_>,
    ) -> Result<()> {
        self.ensure_font(visual.font_size)?;
        let dpi_f = f32::from(dpi.max(1));
        let width_px = (bounds.right - bounds.left).max(1);
        let height_px = (bounds.bottom - bounds.top).max(1);
        let view_w = f32::from(u16::try_from(width_px).unwrap_or(u16::MAX)) * 96.0 / dpi_f;
        let view_h = f32::from(u16::try_from(height_px).unwrap_or(u16::MAX)) * 96.0 / dpi_f;
        let radius = 6.0_f32.min(view_h * 0.25);
        unsafe {
            self.dc.BindDC(hdc, bounds)?;
            self.dc.SetDpi(dpi_f, dpi_f);
            self.dc.BeginDraw();
            self.dc.Clear(Some(&color(palette.surface)));

            if visual.background != palette.surface {
                let bg_rect = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: 1.0,
                        top: 1.0,
                        right: (view_w - 1.0).max(1.0),
                        bottom: (view_h - 1.0).max(1.0),
                    },
                    radiusX: radius,
                    radiusY: radius,
                };
                self.brush.SetColor(&color(visual.background));
                self.dc
                    .FillRoundedRectangle(&raw const bg_rect, &self.brush);
            }

            if let Some(border_rgb) = visual.border {
                let border_rect = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: 0.75,
                        top: 0.75,
                        right: (view_w - 0.75).max(1.0),
                        bottom: (view_h - 0.75).max(1.0),
                    },
                    radiusX: radius,
                    radiusY: radius,
                };
                self.brush.SetColor(&color(border_rgb));
                self.dc
                    .DrawRoundedRectangle(&raw const border_rect, &self.brush, 1.0, None);
            }

            self.draw_button_content(view_w, view_h, visual)?;

            if let Some(focus_rgb) = visual.focus_color {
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
                self.brush.SetColor(&color(focus_rgb));
                self.dc
                    .DrawRoundedRectangle(&raw const focus_rect, &self.brush, 2.0, None);
            }

            self.dc.EndDraw(None, None)
        }
    }

    fn draw_button_content(
        &self,
        view_w: f32,
        view_h: f32,
        visual: &ButtonVisual<'_>,
    ) -> Result<()> {
        let pad_x = 8.0_f32;
        let gap = 6.0_f32;
        match (visual.icon, visual.label.filter(|text| !text.is_empty())) {
            (Some(icon), None) => {
                let icon_size = (view_h * 0.56)
                    .clamp(16.0, 20.0)
                    .min((view_w - 6.0).max(12.0));
                self.stroke_action_icon(
                    icon,
                    Vector2 {
                        X: view_w * 0.5,
                        Y: view_h * 0.5,
                    },
                    icon_size,
                    visual.foreground,
                );
            }
            (Some(icon), Some(caption)) => {
                let icon_size = (view_h * 0.48).clamp(14.0, 18.0);
                let avail_text = (view_w - pad_x * 2.0 - icon_size - gap).max(1.0);
                let wide: Vec<u16> = caption.encode_utf16().collect();
                unsafe {
                    let layout = self
                        .write
                        .CreateTextLayout(&wide, &self.font, avail_text, view_h)?;
                    let _ = layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
                    let mut metrics = DWRITE_TEXT_METRICS::default();
                    let text_w = if layout.GetMetrics(&raw mut metrics).is_ok() {
                        metrics.width.min(avail_text)
                    } else {
                        avail_text
                    };
                    let total_w = icon_size + gap + text_w;
                    let start_x = if visual.align_left {
                        pad_x
                    } else {
                        ((view_w - total_w) * 0.5).max(pad_x)
                    };
                    self.stroke_action_icon(
                        icon,
                        Vector2 {
                            X: start_x + icon_size * 0.5,
                            Y: view_h * 0.5,
                        },
                        icon_size,
                        visual.foreground,
                    );
                    self.brush.SetColor(&color(visual.foreground));
                    self.dc.DrawTextLayout(
                        Vector2 {
                            X: start_x + icon_size + gap,
                            Y: 0.0,
                        },
                        &layout,
                        &self.brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
            }
            (None, Some(caption)) => {
                let avail_w = (view_w - pad_x * 2.0).max(1.0);
                let wide: Vec<u16> = caption.encode_utf16().collect();
                unsafe {
                    let layout = self
                        .write
                        .CreateTextLayout(&wide, &self.font, avail_w, view_h)?;
                    let alignment = if visual.align_left {
                        DWRITE_TEXT_ALIGNMENT_LEADING
                    } else {
                        DWRITE_TEXT_ALIGNMENT_CENTER
                    };
                    let _ = layout.SetTextAlignment(alignment);
                    self.brush.SetColor(&color(visual.foreground));
                    self.dc.DrawTextLayout(
                        Vector2 { X: pad_x, Y: 0.0 },
                        &layout,
                        &self.brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
            }
            (None, None) => {}
        }
        Ok(())
    }

    fn draw_command(&self, palette: Palette, command: &DrawCommand) {
        unsafe {
            match command {
                DrawCommand::FillRect { rect, color: role } => {
                    self.brush.SetColor(&color(palette.resolve(*role)));
                    self.dc.FillRectangle(&to_d2d_rect(*rect), &self.brush);
                }
                DrawCommand::StrokeRect {
                    rect,
                    color: role,
                    stroke_width,
                } => {
                    self.brush.SetColor(&color(palette.resolve(*role)));
                    self.dc.DrawRectangle(
                        &to_d2d_rect(*rect),
                        &self.brush,
                        f32::from(*stroke_width),
                        None,
                    );
                }
                DrawCommand::StrokeIcon {
                    icon,
                    center,
                    size,
                    scale_permille,
                    color: role,
                } => {
                    self.stroke_icon(
                        *icon,
                        *center,
                        *size,
                        *scale_permille,
                        palette.resolve(*role),
                    );
                }
                DrawCommand::StrokeActionIcon {
                    icon,
                    center,
                    size,
                    color: role,
                } => {
                    self.stroke_action_icon(
                        *icon,
                        Vector2 {
                            X: dip(center.x),
                            Y: dip(center.y),
                        },
                        f32::from(*size),
                        palette.resolve(*role),
                    );
                }
                DrawCommand::FillCircle {
                    center,
                    radius_tenths,
                    color: role,
                } => {
                    self.brush.SetColor(&color(palette.resolve(*role)));
                    let radius = f32::from(*radius_tenths) / 10.0;
                    self.dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 {
                                X: dip(center.x),
                                Y: dip(center.y),
                            },
                            radiusX: radius,
                            radiusY: radius,
                        },
                        &self.brush,
                    );
                }
                DrawCommand::DrawText {
                    rect,
                    text,
                    color: role,
                    ..
                } => {
                    self.brush.SetColor(&color(palette.resolve(*role)));
                    let wide: Vec<u16> = text.encode_utf16().collect();
                    self.dc.DrawText(
                        &wide,
                        &self.font,
                        &to_d2d_rect(*rect),
                        &self.brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
            }
        }
    }

    pub(super) fn render_frame(
        &mut self,
        hdc: HDC,
        bounds: &RECT,
        dpi: u16,
        palette: Palette,
        commands: &[DrawCommand],
    ) -> Result<()> {
        for command in commands {
            if let DrawCommand::DrawText { size, .. } = command {
                self.ensure_font(*size)?;
            }
        }
        let dpi_f = f32::from(dpi.max(1));
        unsafe {
            self.dc.BindDC(hdc, bounds)?;
            self.dc.SetDpi(dpi_f, dpi_f);
            self.dc.BeginDraw();
            self.dc.Clear(Some(&color(palette.surface)));
            for command in commands {
                self.draw_command(palette, command);
            }
            self.dc.EndDraw(None, None)
        }
    }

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

    fn create_centered_format(
        &self,
        family: windows::core::PCWSTR,
        bold: bool,
        size: f32,
    ) -> Result<IDWriteTextFormat> {
        unsafe {
            let weight = if bold {
                DWRITE_FONT_WEIGHT_BOLD
            } else {
                DWRITE_FONT_WEIGHT_NORMAL
            };
            let format = self.write.CreateTextFormat(
                family,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("en-US"),
            )?;
            format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            Ok(format)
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

    fn create_left_format(
        &self,
        family: windows::core::PCWSTR,
        bold: bool,
        size: f32,
    ) -> Result<IDWriteTextFormat> {
        unsafe {
            let weight = if bold {
                DWRITE_FONT_WEIGHT_BOLD
            } else {
                DWRITE_FONT_WEIGHT_NORMAL
            };
            let format = self.write.CreateTextFormat(
                family,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size.max(8.0),
                w!("en-US"),
            )?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            let ellipsis = self.write.CreateEllipsisTrimmingSign(&format)?;
            format.SetTrimming(
                &DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                },
                &ellipsis,
            )?;
            Ok(format)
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
        let scale = f32::from(visual.font_scale_pct.max(100)) / 100.0;
        let label_fmt =
            self.create_left_format(w!("Segoe UI"), false, (12.5 * scale).clamp(11.0, 20.0))?;
        let caption = if volume.compact_summary.is_empty() {
            volume.label.clone()
        } else {
            format!("{} · {}", volume.label, volume.compact_summary)
        };
        let caption_wide: Vec<u16> = caption.encode_utf16().collect();
        let (view_w, view_h, radius) =
            self.begin_volume_surface(hdc, bounds, visual, visual.highlighted, 6.0)?;
        let pad_x = 8.0_f32;
        let icon_size = 16.0_f32;
        let text_left = pad_x + icon_size + 6.0;
        let text_right = (view_w - pad_x).max(text_left + 1.0);
        let bar_h = 3.0_f32;
        let bar_top = (view_h - 7.0).max(view_h * 0.65);
        let accent = if volume.high_usage {
            visual.palette.danger
        } else {
            visual.palette.folder
        };
        unsafe {
            self.stroke_action_icon(
                volume.icon,
                Vector2 {
                    X: pad_x + icon_size * 0.5,
                    Y: view_h * 0.5,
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
                    X: pad_x + icon_size * 0.5,
                    Y: view_h * 0.5,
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

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_image(
        &self,
        hdc: HDC,
        bounds: &RECT,
        dpi: u16,
        palette: Palette,
        width: u32,
        height: u32,
        rgba_bytes: &[u8],
        zoom_pct: u32,
        pan_dip: (f32, f32),
        focused: bool,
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

        let bgra = expected_len
            .filter(|&len| len > 0 && rgba_bytes.len() == len)
            .map(|len| composite_rgba_to_bgra(rgba_bytes, palette.surface, len));

        unsafe {
            self.dc.BindDC(hdc, bounds)?;
            self.dc.SetDpi(dpi_f, dpi_f);
            self.dc.BeginDraw();
            self.dc.Clear(Some(&color(palette.surface)));
            if let Some(bgra_bytes) = bgra {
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

fn composite_rgba_to_bgra(rgba: &[u8], surface_rgb: u32, len: usize) -> Vec<u8> {
    let [_, sr, sg, sb] = surface_rgb.to_be_bytes();
    let mut out = Vec::with_capacity(len);
    for &[r, g, b, a] in rgba.as_chunks::<4>().0 {
        let r = u16::from(r);
        let g = u16::from(g);
        let b = u16::from(b);
        let a = u16::from(a);
        let inv = 255_u16.saturating_sub(a);
        let out_b = u8::try_from((b * a + u16::from(sb) * inv) / 255).unwrap_or(0);
        let out_g = u8::try_from((g * a + u16::from(sg) * inv) / 255).unwrap_or(0);
        let out_r = u8::try_from((r * a + u16::from(sr) * inv) / 255).unwrap_or(0);
        out.push(out_b);
        out.push(out_g);
        out.push(out_r);
        out.push(255);
    }
    out
}
