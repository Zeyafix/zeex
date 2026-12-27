use std::collections::BTreeMap;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::{
    Direct2D::{
        Common::{
            D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED,
            D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
        },
        D2D1_BITMAP_BRUSH_PROPERTIES, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
        D2D1_BITMAP_PROPERTIES, D2D1_BRUSH_PROPERTIES, D2D1_CAP_STYLE_ROUND,
        D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
        D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_LINE_JOIN_ROUND, D2D1_RENDER_TARGET_PROPERTIES,
        D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, D2D1CreateFactory, ID2D1DCRenderTarget,
        ID2D1Factory, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    },
    DirectWrite::{
        DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_MEASURING_MODE_NATURAL,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
        DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
        DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TRIMMING,
        DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_EMERGENCY_BREAK,
        DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory,
        IDWriteFactory, IDWriteTextFormat,
    },
    Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
    Gdi::HDC,
};
use windows::core::{Result, w};
use windows_numerics::{Matrix3x2, Vector2};
use zeex_ui::{
    ActionIcon, DrawCommand, IconKind, Palette, Point, ROW_STYLE, Rect, Stroke, format_tab_badge,
};

pub(super) struct RowThumbnailDraw<'a> {
    pub(super) rect: Rect,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) bgra_bytes: &'a [u8],
    pub(super) is_video: bool,
    pub(super) dimmed: bool,
}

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
    pub(super) dc: ID2D1DCRenderTarget,
    pub(super) write: IDWriteFactory,
    fonts: BTreeMap<u16, IDWriteTextFormat>,
    right_fonts: BTreeMap<u16, IDWriteTextFormat>,
    wrap_fonts: BTreeMap<u16, IDWriteTextFormat>,
    pub(super) brush: ID2D1SolidColorBrush,
    pub(super) round_stroke: ID2D1StrokeStyle,
}

pub(super) fn color(rgb: u32) -> D2D1_COLOR_F {
    let [_, r, g, b] = rgb.to_be_bytes();
    D2D1_COLOR_F {
        r: f32::from(r) / 255.,
        g: f32::from(g) / 255.,
        b: f32::from(b) / 255.,
        a: 1.,
    }
}

fn create_font(write: &IDWriteFactory, size: u16, align_right: bool) -> Result<IDWriteTextFormat> {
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
        if align_right {
            font.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?;
        }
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

fn create_wrap_font(write: &IDWriteFactory, size: u16) -> Result<IDWriteTextFormat> {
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
        font.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK)?;
        font.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
        font.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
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
            let mut fonts = BTreeMap::new();
            fonts.insert(font_size, create_font(&write, font_size, false)?);
            Ok(Self {
                dc,
                write,
                fonts,
                right_fonts: BTreeMap::new(),
                wrap_fonts: BTreeMap::new(),
                brush,
                round_stroke,
            })
        }
    }

    fn ensure_font(&mut self, size: u16) -> Result<IDWriteTextFormat> {
        self.ensure_aligned_font(size, false)
    }

    fn ensure_wrap_font(&mut self, size: u16) -> Result<IDWriteTextFormat> {
        let size = size.max(8);
        if let Some(existing) = self.wrap_fonts.get(&size) {
            return Ok(existing.clone());
        }
        let created = create_wrap_font(&self.write, size)?;
        self.wrap_fonts.insert(size, created.clone());
        Ok(created)
    }

    pub(super) fn measure_wrapped_title_height(
        &mut self,
        text: &str,
        size: u16,
        max_width_dip: u32,
    ) -> Result<u32> {
        let font = self.ensure_wrap_font(size)?;
        let width_f = f32::from(u16::try_from(max_width_dip.max(1)).unwrap_or(u16::MAX));
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = self.write.CreateTextLayout(&wide, &font, width_f, 4096.0)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&raw mut metrics)?;
            let height_f = metrics.height.ceil().clamp(1.0, 4096.0);
            let rounded = format!("{height_f:.0}").parse::<u32>().unwrap_or(1);
            Ok(rounded.max(1))
        }
    }

    fn ensure_aligned_font(&mut self, size: u16, align_right: bool) -> Result<IDWriteTextFormat> {
        let size = size.max(8);
        let cache = if align_right {
            &mut self.right_fonts
        } else {
            &mut self.fonts
        };
        if let Some(existing) = cache.get(&size) {
            return Ok(existing.clone());
        }
        let created = create_font(&self.write, size, align_right)?;
        cache.insert(size, created.clone());
        Ok(created)
    }

    pub(super) fn create_centered_format(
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
            format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            Ok(format)
        }
    }

    pub(super) fn create_left_format(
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

    pub(super) fn stroke_action_icon(
        &self,
        icon: ActionIcon,
        center: Vector2,
        size_dip: f32,
        ink: u32,
    ) {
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

    fn begin_icon_button(
        &self,
        hdc: HDC,
        bounds: &RECT,
        dpi: u16,
        surface: u32,
        background: u32,
    ) -> Result<(f32, f32, f32)> {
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
            self.dc.Clear(Some(&color(surface)));
            if background != surface {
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
                self.brush.SetColor(&color(background));
                self.dc
                    .FillRoundedRectangle(&raw const bg_rect, &self.brush);
            }
        }
        Ok((view_w, view_h, radius))
    }

    fn finish_icon_button(
        &self,
        view_w: f32,
        view_h: f32,
        radius: f32,
        focus_color: Option<u32>,
    ) -> Result<()> {
        unsafe {
            if let Some(focus_rgb) = focus_color {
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

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_tabs_button(
        &self,
        hdc: HDC,
        bounds: &RECT,
        dpi: u16,
        palette: Palette,
        count: usize,
        open: bool,
        pressed: bool,
        focused: bool,
    ) -> Result<()> {
        let (background, foreground) = if pressed {
            (palette.folder, palette.surface)
        } else if open {
            (palette.selected, palette.folder)
        } else {
            (palette.surface, palette.action)
        };
        let (view_w, view_h, radius) =
            self.begin_icon_button(hdc, bounds, dpi, palette.surface, background)?;
        let icon_size = (view_h * 0.64)
            .clamp(18.0, 24.0)
            .min((view_w - 6.0).max(14.0));
        self.stroke_action_icon(
            ActionIcon::Tabs,
            Vector2 {
                X: view_w * 0.5,
                Y: view_h * 0.5,
            },
            icon_size,
            foreground,
        );
        let badge = format_tab_badge(count);
        let font_size = if badge.len() > 2 {
            (icon_size * 0.34).clamp(7.5, 9.5)
        } else {
            (icon_size * 0.43).clamp(8.5, 11.5)
        };
        let format = self.create_centered_format(w!("Segoe UI"), true, font_size)?;
        let frame_center_y = view_h * 0.5 + icon_size * (2.0 / f32::from(ROW_STYLE.icon));
        let half_box_w = icon_size * (7.0 / f32::from(ROW_STYLE.icon));
        let half_box_h = icon_size * (6.0 / f32::from(ROW_STYLE.icon));
        let text_rect = D2D_RECT_F {
            left: view_w * 0.5 - half_box_w,
            top: frame_center_y - half_box_h,
            right: view_w * 0.5 + half_box_w,
            bottom: frame_center_y + half_box_h,
        };
        let wide: Vec<u16> = badge.encode_utf16().collect();
        unsafe {
            self.brush.SetColor(&color(foreground));
            self.dc.DrawText(
                &wide,
                &format,
                &raw const text_rect,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        self.finish_icon_button(view_w, view_h, radius, focused.then_some(palette.folder))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_pc_status_button(
        &self,
        hdc: HDC,
        bounds: &RECT,
        dpi: u16,
        palette: Palette,
        is_http: bool,
        pressed: bool,
        focused: bool,
    ) -> Result<()> {
        let (background, foreground, badge_color) = if pressed {
            (palette.folder, palette.surface, palette.surface)
        } else if is_http {
            (palette.selected, palette.danger, palette.danger)
        } else {
            (palette.selected, palette.action, palette.action)
        };
        let (view_w, view_h, radius) =
            self.begin_icon_button(hdc, bounds, dpi, palette.surface, background)?;
        let icon_size = (view_h * 0.56)
            .clamp(16.0, 20.0)
            .min((view_w - 6.0).max(12.0));
        self.stroke_action_icon(
            ActionIcon::PcAccess,
            Vector2 {
                X: view_w * 0.5,
                Y: view_h * 0.5,
            },
            icon_size,
            foreground,
        );
        let dot_x = (view_w - 8.5).max(view_w * 0.65);
        let dot_y = 8.5_f32.min(view_h * 0.35);
        unsafe {
            self.brush.SetColor(&color(background));
            self.dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { X: dot_x, Y: dot_y },
                    radiusX: 4.5,
                    radiusY: 4.5,
                },
                &self.brush,
            );
            self.brush.SetColor(&color(badge_color));
            self.dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { X: dot_x, Y: dot_y },
                    radiusX: 3.1,
                    radiusY: 3.1,
                },
                &self.brush,
            );
        }
        self.finish_icon_button(view_w, view_h, radius, focused.then_some(palette.folder))
    }

    pub(super) fn render_toolbar_divider(
        &self,
        hdc: HDC,
        bounds: &RECT,
        dpi: u16,
        palette: Palette,
    ) -> Result<()> {
        let dpi_f = f32::from(dpi.max(1));
        let width_px = (bounds.right - bounds.left).max(1);
        let height_px = (bounds.bottom - bounds.top).max(1);
        let view_w = f32::from(u16::try_from(width_px).unwrap_or(u16::MAX)) * 96.0 / dpi_f;
        let view_h = f32::from(u16::try_from(height_px).unwrap_or(u16::MAX)) * 96.0 / dpi_f;
        let inset_y = (view_h * 0.22).clamp(4.0, 10.0);
        let cx = view_w * 0.5;
        unsafe {
            self.dc.BindDC(hdc, bounds)?;
            self.dc.SetDpi(dpi_f, dpi_f);
            self.dc.BeginDraw();
            self.dc.Clear(Some(&color(palette.surface)));
            self.brush.SetColor(&color(palette.divider));
            self.dc.DrawLine(
                Vector2 { X: cx, Y: inset_y },
                Vector2 {
                    X: cx,
                    Y: (view_h - inset_y).max(inset_y + 2.0),
                },
                &self.brush,
                1.0,
                None,
            );
            self.dc.EndDraw(None, None)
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
        let font = self.ensure_font(visual.font_size)?;
        let (view_w, view_h, radius) =
            self.begin_icon_button(hdc, bounds, dpi, palette.surface, visual.background)?;
        unsafe {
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
        }
        self.draw_button_content(view_w, view_h, visual, &font)?;
        self.finish_icon_button(view_w, view_h, radius, visual.focus_color)
    }

    fn draw_button_content(
        &self,
        view_w: f32,
        view_h: f32,
        visual: &ButtonVisual<'_>,
        font: &IDWriteTextFormat,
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
                        .CreateTextLayout(&wide, font, avail_text, view_h)?;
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
                    let layout = self.write.CreateTextLayout(&wide, font, avail_w, view_h)?;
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

    fn draw_text_command(&self, palette: Palette, command: &DrawCommand) {
        let DrawCommand::DrawText {
            rect,
            text,
            size,
            color: role,
            align_right,
            wrap,
            ..
        } = command
        else {
            return;
        };
        let cache = if *wrap {
            &self.wrap_fonts
        } else if *align_right {
            &self.right_fonts
        } else {
            &self.fonts
        };
        let Some(font) = cache.get(&(*size).max(8)) else {
            return;
        };
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            self.brush.SetColor(&color(palette.resolve(*role)));
            self.dc.DrawText(
                &wide,
                font,
                &to_d2d_rect(*rect),
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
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
                DrawCommand::DrawText { .. } => {
                    self.draw_text_command(palette, command);
                }
            }
        }
    }

    fn draw_row_thumbnail(&self, palette: Palette, thumb: &RowThumbnailDraw<'_>) {
        if thumb.width == 0 || thumb.height == 0 {
            return;
        }
        let max_side =
            f32::from(u16::try_from(thumb.rect.width.min(thumb.rect.height)).unwrap_or(0)) - 12.0;
        let side = max_side.clamp(0.0, 36.0);
        if side <= 1.0 {
            return;
        }
        let cx = dip(thumb.rect.x) + f32::from(u16::try_from(thumb.rect.width).unwrap_or(0)) * 0.5;
        let cy = dip(thumb.rect.y) + f32::from(u16::try_from(thumb.rect.height).unwrap_or(0)) * 0.5;
        let half = side * 0.5;
        let dst = D2D_RECT_F {
            left: cx - half,
            top: cy - half,
            right: cx + half,
            bottom: cy + half,
        };
        let rounded = D2D1_ROUNDED_RECT {
            rect: dst,
            radiusX: 6.0,
            radiusY: 6.0,
        };
        let bw = f32::from(u16::try_from(thumb.width).unwrap_or(1)).max(1.0);
        let bh = f32::from(u16::try_from(thumb.height).unwrap_or(1)).max(1.0);
        let crop_side = bw.min(bh);
        let crop_x = (bw - crop_side) * 0.5;
        let crop_y = (bh - crop_side) * 0.5;
        let scale = side / crop_side;
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let brush_props = D2D1_BITMAP_BRUSH_PROPERTIES {
            extendModeX: D2D1_EXTEND_MODE_CLAMP,
            extendModeY: D2D1_EXTEND_MODE_CLAMP,
            interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
        };
        let xform = D2D1_BRUSH_PROPERTIES {
            opacity: if thumb.dimmed { 0.52 } else { 1.0 },
            transform: Matrix3x2 {
                M11: scale,
                M12: 0.0,
                M21: 0.0,
                M22: scale,
                M31: dst.left - scale * crop_x,
                M32: dst.top - scale * crop_y,
            },
        };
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
            let Ok(bitmap_brush) = self.dc.CreateBitmapBrush(
                &bitmap,
                Some(&raw const brush_props),
                Some(&raw const xform),
            ) else {
                return;
            };
            self.dc
                .FillRoundedRectangle(&raw const rounded, &bitmap_brush);
            if thumb.is_video {
                self.draw_video_play_badge(cx, cy, side);
            }
            self.brush.SetColor(&color(palette.divider));
            self.dc
                .DrawRoundedRectangle(&raw const rounded, &self.brush, 1.0, None);
        }
    }

    fn draw_video_play_badge(&self, cx: f32, cy: f32, side: f32) {
        let badge_r = side * 0.21;
        unsafe {
            self.brush.SetColor(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.67,
            });
            self.dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { X: cx, Y: cy },
                    radiusX: badge_r,
                    radiusY: badge_r,
                },
                &self.brush,
            );
            self.brush.SetColor(&color(0xff_ff_ff));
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

    pub(super) fn render_frame_with_thumbnails(
        &mut self,
        hdc: HDC,
        bounds: &RECT,
        dpi: u16,
        palette: Palette,
        commands: &[DrawCommand],
        thumbnails: &[RowThumbnailDraw<'_>],
    ) -> Result<()> {
        for command in commands {
            if let DrawCommand::DrawText {
                size,
                align_right,
                wrap,
                ..
            } = command
            {
                if *wrap {
                    self.ensure_wrap_font(*size)?;
                } else {
                    self.ensure_aligned_font(*size, *align_right)?;
                }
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
            for thumb in thumbnails {
                self.draw_row_thumbnail(palette, thumb);
            }
            self.dc.EndDraw(None, None)
        }
    }
}
