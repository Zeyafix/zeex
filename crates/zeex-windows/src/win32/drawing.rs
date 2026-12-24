use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::{
    Direct2D::{
        Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT},
        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_CLIP,
        D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES,
        D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
    },
    DirectWrite::{
        DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_WEIGHT_NORMAL, DWRITE_MEASURING_MODE_NATURAL,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
        DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
    },
    Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
    Gdi::HDC,
};
use windows::core::{Result, w};
use windows_numerics::Vector2;
use zeex_ui::{DrawCommand, IconKind, Palette, Point, ROW_STYLE, Rect, Stroke};

use crate::qr::QrCode;

pub(super) struct Drawing {
    dc: ID2D1DCRenderTarget,
    write: IDWriteFactory,
    font: IDWriteTextFormat,
    font_size: u16,
    brush: ID2D1SolidColorBrush,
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
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let font_size = u16::from(ROW_STYLE.text);
            let font = create_font(&write, font_size)?;
            Ok(Self {
                dc,
                write,
                font,
                font_size,
                brush,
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
                self.dc
                    .DrawLine(point(a), point(b), &self.brush, 2.0 * scale.max(0.25), None);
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
