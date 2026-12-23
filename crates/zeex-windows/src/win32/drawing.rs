use windows::Win32::Graphics::{
    Direct2D::{
        Common::{D2D_RECT_F, D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT},
        D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
        D2D1_RENDER_TARGET_PROPERTIES, D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory,
        ID2D1SolidColorBrush,
    },
    DirectWrite::{
        DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_WEIGHT_NORMAL, DWRITE_MEASURING_MODE_NATURAL,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
        DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
    },
    Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::UI::Controls::{CDIS_FOCUS, NMCUSTOMDRAW};
use windows::core::{Result, w};
use windows_numerics::Vector2;
use zeex_ui::{Palette, ROW_STYLE, Row, Stroke};

pub(super) struct Drawing {
    dc: ID2D1DCRenderTarget,
    font: IDWriteTextFormat,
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
            let font = write.CreateTextFormat(
                w!("Segoe UI"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                f32::from(ROW_STYLE.text),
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
            Ok(Self { dc, font, brush })
        }
    }

    fn icon(&self, path: Stroke, x: f32, y: f32, ink: u32, scale: f32) {
        let half = f32::from(ROW_STYLE.icon) / 2.;
        let point = |(a, b): (u8, u8)| Vector2 {
            X: x + (f32::from(a) - half) * scale,
            Y: y + (f32::from(b) - half) * scale,
        };
        unsafe {
            self.brush.SetColor(&color(ink));
            for (&a, &b) in path.iter().zip(path.iter().skip(1)) {
                self.dc
                    .DrawLine(point(a), point(b), &self.brush, 2. * scale, None);
            }
        }
    }

    pub(super) fn row(
        &self,
        draw: &NMCUSTOMDRAW,
        row: &Row,
        palette: Palette,
        dpi: u16,
        progress: f32,
    ) -> Result<()> {
        let dc = &self.dc;
        let dpi = f32::from(dpi);
        let width =
            f32::from(i16::try_from(draw.rc.right - draw.rc.left).unwrap_or(i16::MAX)) * 96. / dpi;
        let height =
            f32::from(i16::try_from(draw.rc.bottom - draw.rc.top).unwrap_or(i16::MAX)) * 96. / dpi;
        let middle = height / 2.;
        let inset = f32::from(ROW_STYLE.target) / 2.;
        let end = width - inset;
        unsafe {
            dc.BindDC(draw.hdc, &raw const draw.rc)?;
            dc.SetDpi(dpi, dpi);
            dc.BeginDraw();
            dc.Clear(Some(&color(if row.selected {
                palette.selected
            } else {
                palette.surface
            })));
            if row.folder {
                self.icon(ROW_STYLE.folder, inset, middle, palette.folder, 1.);
            } else {
                self.icon(ROW_STYLE.file, inset, middle, palette.muted, 1.);
            }
            if progress > 0. {
                self.icon(ROW_STYLE.check, end, middle, palette.action, progress);
            }
            if progress < 1. {
                self.brush.SetColor(&color(palette.muted));
                let radius = f32::from(ROW_STYLE.dot) * (1. - progress);
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: end, Y: middle },
                        radiusX: radius,
                        radiusY: radius,
                    },
                    &self.brush,
                );
            }
            self.brush.SetColor(&color(palette.ink));
            dc.DrawText(
                &row.name.encode_utf16().collect::<Vec<_>>(),
                &self.font,
                &D2D_RECT_F {
                    left: inset * 2.,
                    top: 0.,
                    right: width - inset * 2.,
                    bottom: height,
                },
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            if draw.uItemState.contains(CDIS_FOCUS) {
                self.brush.SetColor(&color(palette.folder));
                dc.DrawRectangle(
                    &D2D_RECT_F {
                        left: 1.,
                        top: 1.,
                        right: width - 1.,
                        bottom: height - 1.,
                    },
                    &self.brush,
                    1.,
                    None,
                );
            }
            dc.EndDraw(None, None)
        }
    }
}
