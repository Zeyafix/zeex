use std::mem::ManuallyDrop;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::{
    Direct2D::{
        Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT},
        D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
        D2D1_BITMAP_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_LAYER_OPTIONS_NONE,
        D2D1_LAYER_PARAMETERS, D2D1_ROUNDED_RECT,
    },
    DirectWrite::{
        DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
        DWRITE_FONT_WEIGHT_NORMAL, DWRITE_MEASURING_MODE_NATURAL,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
        DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TRIMMING,
        DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
        DWRITE_WORD_WRAPPING_WRAP, IDWriteTextFormat,
    },
    Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
    Gdi::HDC,
};
use windows::core::{Interface, Result, w};
use windows_numerics::{Matrix3x2, Vector2};
use zeex_ui::{
    ActionIcon, DEFAULT_FONT_SCALE_PCT, Palette, ROW_STYLE, TAB_PREVIEW_ASPECT_DEN,
    TAB_PREVIEW_ASPECT_NUM, TabTile, TabViewKind,
};

use super::drawing::{Drawing, color};
use super::tab_previews::{
    TAB_TRANSITION_CORNER_RADIUS_DIP, TabPreviewImage, TabTransitionPreviewState,
};

pub(super) struct TabTileVisualState {
    pub(super) dpi: u16,
    pub(super) font_scale_pct: u16,
    pub(super) palette: Palette,
    pub(super) pressed: bool,
    pub(super) focused: bool,
}

fn create_tile_text_format(
    write: &windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    family: windows::core::PCWSTR,
    bold: bool,
    size_dip: f32,
    centered: bool,
) -> Result<IDWriteTextFormat> {
    unsafe {
        let format = write.CreateTextFormat(
            family,
            None,
            if bold {
                DWRITE_FONT_WEIGHT_BOLD
            } else {
                DWRITE_FONT_WEIGHT_NORMAL
            },
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size_dip.max(9.0),
            w!("en-US"),
        )?;
        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        format.SetParagraphAlignment(if centered {
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER
        } else {
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR
        })?;
        format.SetTextAlignment(if centered {
            DWRITE_TEXT_ALIGNMENT_CENTER
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        })?;
        let ellipsis = write.CreateEllipsisTrimmingSign(&format)?;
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

struct TileCaptionMetrics {
    folder_size: f32,
    sub_size: f32,
    folder_h: f32,
    sub_h: f32,
}

fn caption_metrics_dip(font_scale_pct: u16) -> TileCaptionMetrics {
    let scale = f32::from(font_scale_pct.max(DEFAULT_FONT_SCALE_PCT)) / 100.0;
    let folder_size = (f32::from(ROW_STYLE.text) * 0.94 * scale).clamp(13.0, 28.0);
    let sub_size = (f32::from(ROW_STYLE.text) * 0.78 * scale).clamp(11.0, 22.0);
    TileCaptionMetrics {
        folder_size,
        sub_size,
        folder_h: (folder_size * 1.35).ceil(),
        sub_h: (sub_size * 1.35).ceil(),
    }
}

pub(super) fn tile_caption_height_dip(font_scale_pct: u16) -> f32 {
    let m = caption_metrics_dip(font_scale_pct);
    6.0 + m.folder_h + 2.0 + m.sub_h + 2.0 + m.sub_h + 8.0
}

pub(super) fn tile_caption_height_px(dpi: u16, font_scale_pct: u16) -> i32 {
    let dip_h = tile_caption_height_dip(font_scale_pct);
    let px = (dip_h * f32::from(dpi.max(96)) / 96.0).ceil();
    format!("{px:.0}").parse::<i32>().unwrap_or(74).max(48)
}

pub(super) fn tile_preview_rect_px(
    tile_width_px: i32,
    tile_height_px: i32,
    dpi: u16,
    font_scale_pct: u16,
) -> RECT {
    let dpi_f = f32::from(dpi.max(96));
    let view_w = f32::from(u16::try_from(tile_width_px.max(1)).unwrap_or(u16::MAX)) * 96.0 / dpi_f;
    let view_h = f32::from(u16::try_from(tile_height_px.max(1)).unwrap_or(u16::MAX)) * 96.0 / dpi_f;
    let dip = tile_preview_rect_dip(view_w, view_h, font_scale_pct);
    let to_px = |v: f32| -> i32 {
        format!("{:.0}", (v * dpi_f / 96.0).round())
            .parse::<i32>()
            .unwrap_or(0)
    };
    RECT {
        left: to_px(dip.left),
        top: to_px(dip.top),
        right: to_px(dip.right),
        bottom: to_px(dip.bottom),
    }
}

pub(super) fn tile_preview_rect_dip(view_w: f32, view_h: f32, font_scale_pct: u16) -> D2D_RECT_F {
    let inset = 4.0_f32;
    let caption_h = tile_caption_height_dip(font_scale_pct).min((view_h - 48.0).max(40.0));
    let max_preview_h = (view_h - inset * 2.0 - caption_h).max(32.0);
    let inner_w = (view_w - inset * 2.0).max(24.0);
    let num = f32::from(u16::try_from(TAB_PREVIEW_ASPECT_NUM).unwrap_or(3));
    let den = f32::from(u16::try_from(TAB_PREVIEW_ASPECT_DEN).unwrap_or(4));
    let mut preview_w = inner_w;
    let mut preview_h = preview_w * den / num;
    if preview_h > max_preview_h {
        preview_h = max_preview_h;
        preview_w = (preview_h * num / den).min(inner_w).max(24.0);
    }
    let left = inset + (inner_w - preview_w) * 0.5;
    D2D_RECT_F {
        left,
        top: inset,
        right: left + preview_w,
        bottom: inset + preview_h,
    }
}

pub(super) fn fit_preview_bitmap_rect(
    container: D2D_RECT_F,
    bitmap_w: u32,
    bitmap_h: u32,
    center_aligned: bool,
) -> D2D_RECT_F {
    let container_w = (container.right - container.left).max(1.0);
    let container_h = (container.bottom - container.top).max(1.0);
    let bmp_w = f32::from(u16::try_from(bitmap_w.max(1)).unwrap_or(u16::MAX));
    let bmp_h = f32::from(u16::try_from(bitmap_h.max(1)).unwrap_or(u16::MAX));
    let scale = (container_w / bmp_w).min(container_h / bmp_h);
    let draw_w = (bmp_w * scale).min(container_w);
    let draw_h = (bmp_h * scale).min(container_h);
    let left = if center_aligned {
        container.left + (container_w - draw_w) * 0.5
    } else {
        container.left
    };
    let top = if center_aligned {
        container.top + (container_h - draw_h) * 0.5
    } else {
        container.top
    };
    D2D_RECT_F {
        left,
        top,
        right: left + draw_w,
        bottom: top + draw_h,
    }
}

fn format_tile_file_line(file_name: &str, kind_label: &str, dirty: bool) -> String {
    let chars: Vec<char> = file_name.chars().collect();
    let display_name = if chars.len() > 26 {
        let head: String = chars.iter().take(12).collect();
        let tail: String = chars.iter().skip(chars.len().saturating_sub(11)).collect();
        format!("{head}…{tail}")
    } else {
        file_name.to_owned()
    };
    if dirty {
        format!("Unsaved · {display_name} · {kind_label}")
    } else {
        format!("{display_name} · {kind_label}")
    }
}

impl Drawing {
    fn draw_placeholder_glyph(&self, rect: D2D_RECT_F, palette: Palette, view_kind: TabViewKind) {
        let cx = f32::midpoint(rect.left, rect.right);
        let cy = f32::midpoint(rect.top, rect.bottom) - 10.0;
        let glyph_size = ((rect.right - rect.left) * 0.24).clamp(24.0, 42.0);
        let scale = glyph_size / 24.0;
        let ox = cx - glyph_size * 0.5;
        let oy = cy - glyph_size * 0.5;
        let stroke_w = (1.8 * scale).clamp(1.5, 3.0);
        let glyph_color = match view_kind {
            TabViewKind::Folder => palette.folder,
            TabViewKind::Text | TabViewKind::Image => palette.muted,
        };
        unsafe {
            self.brush.SetColor(&color(glyph_color));
            let draw_poly = |pts: &[(f32, f32)]| {
                for pair in pts.windows(2) {
                    if let [a, b] = *pair {
                        self.dc.DrawLine(
                            Vector2 {
                                x: ox + a.0 * scale,
                                y: oy + a.1 * scale,
                            },
                            Vector2 {
                                x: ox + b.0 * scale,
                                y: oy + b.1 * scale,
                            },
                            &self.brush,
                            stroke_w,
                            Some(&self.round_stroke),
                        );
                    }
                }
            };
            match view_kind {
                TabViewKind::Folder => {
                    draw_poly(&[
                        (3.0, 6.0),
                        (5.0, 4.0),
                        (10.0, 4.0),
                        (12.0, 7.0),
                        (20.0, 7.0),
                        (21.0, 9.0),
                        (21.0, 18.0),
                        (19.0, 20.0),
                        (5.0, 20.0),
                        (3.0, 18.0),
                        (3.0, 6.0),
                    ]);
                }
                TabViewKind::Text => {
                    draw_poly(&[
                        (6.0, 3.0),
                        (14.0, 3.0),
                        (19.0, 8.0),
                        (19.0, 20.0),
                        (6.0, 20.0),
                        (6.0, 3.0),
                    ]);
                    draw_poly(&[(14.0, 3.0), (14.0, 8.0), (19.0, 8.0)]);
                    draw_poly(&[(9.0, 12.0), (16.0, 12.0)]);
                    draw_poly(&[(9.0, 16.0), (14.0, 16.0)]);
                }
                TabViewKind::Image => {
                    draw_poly(&[
                        (4.0, 5.0),
                        (20.0, 5.0),
                        (20.0, 19.0),
                        (4.0, 19.0),
                        (4.0, 5.0),
                    ]);
                    self.dc.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 {
                                x: ox + 9.0 * scale,
                                y: oy + 10.0 * scale,
                            },
                            radiusX: 1.5 * scale,
                            radiusY: 1.5 * scale,
                        },
                        &self.brush,
                        stroke_w,
                        Some(&self.round_stroke),
                    );
                    draw_poly(&[
                        (4.5, 17.0),
                        (10.0, 12.5),
                        (14.0, 16.0),
                        (17.0, 13.5),
                        (19.5, 17.0),
                    ]);
                }
            }
        }
    }

    fn draw_preview_bitmap(
        &self,
        rounded: D2D1_ROUNDED_RECT,
        preview: &TabPreviewImage,
        center_aligned: bool,
    ) {
        let Some(stride) = preview.width.checked_mul(4) else {
            return;
        };
        let dst =
            fit_preview_bitmap_rect(rounded.rect, preview.width, preview.height, center_aligned);
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let size = D2D_SIZE_U {
            width: preview.width,
            height: preview.height,
        };
        unsafe {
            let Ok(bitmap) = self.dc.CreateBitmap(
                size,
                Some(preview.bgra.as_ptr().cast()),
                stride,
                &raw const props,
            ) else {
                return;
            };
            if rounded.radiusX > 0.5
                && let Ok(geom) = self
                    .factory
                    .CreateRoundedRectangleGeometry(&raw const rounded)
                && let Ok(layer) = self.dc.CreateLayer(None)
            {
                let params = D2D1_LAYER_PARAMETERS {
                    contentBounds: rounded.rect,
                    geometricMask: ManuallyDrop::new(Some(
                        geom.cast().unwrap_or_else(|_| unreachable!()),
                    )),
                    maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    maskTransform: Matrix3x2::identity(),
                    opacity: 1.0,
                    opacityBrush: ManuallyDrop::new(None),
                    layerOptions: D2D1_LAYER_OPTIONS_NONE,
                };
                self.dc.PushLayer(&raw const params, &layer);
                self.dc.DrawBitmap(
                    &bitmap,
                    Some(&raw const dst),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
                self.dc.PopLayer();
                let mut mask = params.geometricMask;
                ManuallyDrop::drop(&mut mask);
                return;
            }
            self.dc
                .PushAxisAlignedClip(&raw const rounded.rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            self.dc.DrawBitmap(
                &bitmap,
                Some(&raw const dst),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
            self.dc.PopAxisAlignedClip();
        }
    }

    pub(super) fn render_text_preview(
        &self,
        hdc: HDC,
        bounds: &RECT,
        dpi: u16,
        font_scale_pct: u16,
        palette: Palette,
        content: &str,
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
        let scale = f32::from(font_scale_pct.max(DEFAULT_FONT_SCALE_PCT)) / 100.0;
        let font_size = (15.0 * scale).clamp(13.0, 26.0);
        let wide: Vec<u16> = content.encode_utf16().collect();
        let text_rect = D2D_RECT_F {
            left: 16.0,
            top: 14.0,
            right: (view_w - 16.0).max(24.0),
            bottom: (view_h - 14.0).max(24.0),
        };
        unsafe {
            let format = self.write.CreateTextFormat(
                w!("Consolas"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_size,
                w!("en-US"),
            )?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
            format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
            self.dc.BindDC(hdc, bounds)?;
            self.dc.SetDpi(dpi_f, dpi_f);
            self.dc.BeginDraw();
            self.dc.Clear(Some(&color(palette.surface)));
            self.brush.SetColor(&color(palette.ink));
            self.dc.DrawText(
                &wide,
                &format,
                &raw const text_rect,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            self.dc.EndDraw(None, None)
        }
    }

    pub(super) fn render_empty_folder_preview(
        &self,
        hdc: HDC,
        bounds: &RECT,
        dpi: u16,
        font_scale_pct: u16,
        palette: Palette,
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
        let crop_w = view_w.min(view_h * 0.75).max(80.0);
        let scale = f32::from(font_scale_pct.max(DEFAULT_FONT_SCALE_PCT)) / 100.0;
        let fmt = create_tile_text_format(
            &self.write,
            w!("Segoe UI"),
            false,
            (18.0 * scale).clamp(15.0, 28.0),
            true,
        )?;
        let wide: Vec<u16> = "Empty folder".encode_utf16().collect();
        let rect = D2D_RECT_F {
            left: 12.0,
            top: 0.0,
            right: (crop_w - 12.0).max(40.0),
            bottom: view_h,
        };
        unsafe {
            self.dc.BindDC(hdc, bounds)?;
            self.dc.SetDpi(dpi_f, dpi_f);
            self.dc.BeginDraw();
            self.dc.Clear(Some(&color(palette.surface)));
            self.brush.SetColor(&color(palette.muted));
            self.dc.DrawText(
                &wide,
                &fmt,
                &raw const rect,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            self.dc.EndDraw(None, None)
        }
    }

    fn draw_tile_captions(
        &self,
        caption_rect: D2D_RECT_F,
        visual: &TabTileVisualState,
        tile: &TabTile,
    ) -> Result<()> {
        let metrics = caption_metrics_dip(visual.font_scale_pct);
        let folder_fmt = create_tile_text_format(
            &self.write,
            w!("Segoe UI"),
            true,
            metrics.folder_size,
            false,
        )?;
        let parent_fmt =
            create_tile_text_format(&self.write, w!("Segoe UI"), false, metrics.sub_size, false)?;
        let file_fmt = create_tile_text_format(
            &self.write,
            w!("Consolas"),
            tile.dirty,
            metrics.sub_size,
            false,
        )?;

        let mut y = caption_rect.top + 6.0;
        let left = caption_rect.left + 6.0;
        let right = (caption_rect.right - 6.0).max(left + 8.0);
        let folder_h = metrics.folder_h;
        let sub_h = metrics.sub_h;

        let folder_wide: Vec<u16> = tile.folder_name.encode_utf16().collect();
        let folder_box = D2D_RECT_F {
            left,
            top: y,
            right,
            bottom: (y + folder_h).min(caption_rect.bottom),
        };
        unsafe {
            self.brush.SetColor(&color(visual.palette.ink));
            self.dc.DrawText(
                &folder_wide,
                &folder_fmt,
                &raw const folder_box,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        y += folder_h + 2.0;

        if !tile.parent_context.is_empty() && y < caption_rect.bottom {
            let parent_wide: Vec<u16> = tile.parent_context.encode_utf16().collect();
            let parent_box = D2D_RECT_F {
                left,
                top: y,
                right,
                bottom: (y + sub_h).min(caption_rect.bottom),
            };
            unsafe {
                self.brush.SetColor(&color(visual.palette.muted));
                self.dc.DrawText(
                    &parent_wide,
                    &parent_fmt,
                    &raw const parent_box,
                    &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            y += sub_h + 2.0;
        }

        if let Some(ref file_name) = tile.file_name
            && y < caption_rect.bottom
        {
            let kind_label = tile.file_type_label.as_deref().unwrap_or("File");
            let file_line = format_tile_file_line(file_name, kind_label, tile.dirty);
            let file_wide: Vec<u16> = file_line.encode_utf16().collect();
            let file_box = D2D_RECT_F {
                left,
                top: y,
                right,
                bottom: (y + sub_h).min(caption_rect.bottom),
            };
            let file_color = if tile.dirty {
                visual.palette.danger
            } else {
                visual.palette.muted
            };
            unsafe {
                self.brush.SetColor(&color(file_color));
                self.dc.DrawText(
                    &file_wide,
                    &file_fmt,
                    &raw const file_box,
                    &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        }
        Ok(())
    }

    pub(super) fn render_tab_tile(
        &mut self,
        hdc: HDC,
        bounds: &RECT,
        visual: &TabTileVisualState,
        tile: &TabTile,
        preview: Option<&TabPreviewImage>,
    ) -> Result<()> {
        let dpi_f = f32::from(visual.dpi.max(1));
        let view_w =
            f32::from(u16::try_from((bounds.right - bounds.left).max(1)).unwrap_or(u16::MAX))
                * 96.0
                / dpi_f;
        let view_h =
            f32::from(u16::try_from((bounds.bottom - bounds.top).max(1)).unwrap_or(u16::MAX))
                * 96.0
                / dpi_f;
        let inset = 4.0_f32;
        let preview_rect = tile_preview_rect_dip(view_w, view_h, visual.font_scale_pct);
        let caption_rect = D2D_RECT_F {
            left: inset,
            top: preview_rect.bottom + 2.0,
            right: view_w - inset,
            bottom: (view_h - inset).max(preview_rect.bottom + 4.0),
        };
        let preview_rounded = D2D1_ROUNDED_RECT {
            rect: preview_rect,
            radiusX: 10.0,
            radiusY: 10.0,
        };
        let placeholder_fmt = create_tile_text_format(
            &self.write,
            w!("Segoe UI"),
            false,
            12.0 * (f32::from(visual.font_scale_pct.max(100)) / 100.0).min(1.4),
            true,
        )?;
        let placeholder_label = match tile.view_kind {
            TabViewKind::Folder => "Folder",
            TabViewKind::Text => "Text document",
            TabViewKind::Image => "Image",
        };
        let placeholder_wide: Vec<u16> = placeholder_label.encode_utf16().collect();

        unsafe {
            self.dc.BindDC(hdc, bounds)?;
            self.dc.SetDpi(dpi_f, dpi_f);
            self.dc.BeginDraw();
            self.dc.Clear(Some(&color(visual.palette.surface)));

            let well_color = if visual.pressed {
                visual.palette.divider
            } else {
                visual.palette.selected
            };
            self.brush.SetColor(&color(well_color));
            self.dc
                .FillRoundedRectangle(&raw const preview_rounded, &self.brush);

            if let Some(img) = preview {
                self.draw_preview_bitmap(
                    preview_rounded,
                    img,
                    tile.view_kind == TabViewKind::Image,
                );
            } else {
                self.draw_placeholder_glyph(preview_rect, visual.palette, tile.view_kind);
                let label_rect = D2D_RECT_F {
                    left: preview_rect.left + 8.0,
                    top: f32::midpoint(preview_rect.top, preview_rect.bottom) + 16.0,
                    right: (preview_rect.right - 8.0).max(preview_rect.left + 10.0),
                    bottom: (preview_rect.bottom - 8.0).max(preview_rect.top + 24.0),
                };
                self.brush.SetColor(&color(visual.palette.muted));
                self.dc.DrawText(
                    &placeholder_wide,
                    &placeholder_fmt,
                    &raw const label_rect,
                    &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            let (outline_color, outline_w) = if tile.active {
                (visual.palette.action, 2.5_f32)
            } else {
                (visual.palette.divider, 1.0_f32)
            };
            self.brush.SetColor(&color(outline_color));
            self.dc
                .DrawRoundedRectangle(&raw const preview_rounded, &self.brush, outline_w, None);

            let _ = self.draw_tile_captions(caption_rect, visual, tile);

            if visual.focused {
                let focus_rect = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: 1.5,
                        top: 1.5,
                        right: (view_w - 1.5).max(3.0),
                        bottom: (view_h - 1.5).max(3.0),
                    },
                    radiusX: 12.0,
                    radiusY: 12.0,
                };
                self.brush.SetColor(&color(visual.palette.folder));
                self.dc
                    .DrawRoundedRectangle(&raw const focus_rect, &self.brush, 2.2, None);
            }

            self.dc.EndDraw(None, None)
        }
    }

    pub(super) fn render_tab_close_button(
        &self,
        hdc: HDC,
        bounds: &RECT,
        dpi: u16,
        palette: Palette,
        pressed: bool,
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
        let bg = if pressed {
            palette.danger
        } else {
            palette.surface
        };
        let fg = if pressed {
            palette.surface
        } else {
            palette.ink
        };
        let border = if focused {
            palette.folder
        } else {
            palette.divider
        };
        let stroke_w = if focused { 2.0_f32 } else { 1.0_f32 };
        let radius = (view_w.min(view_h) * 0.5 - 1.5).max(6.0);
        let pill = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 1.5,
                top: 1.5,
                right: (view_w - 1.5).max(3.0),
                bottom: (view_h - 1.5).max(3.0),
            },
            radiusX: radius,
            radiusY: radius,
        };
        let icon_size = (view_w.min(view_h) * 0.48).clamp(11.0, 18.0);
        unsafe {
            self.dc.BindDC(hdc, bounds)?;
            self.dc.SetDpi(dpi_f, dpi_f);
            self.dc.BeginDraw();
            self.dc.Clear(Some(&color(bg)));
            self.brush.SetColor(&color(bg));
            self.dc.FillRoundedRectangle(&raw const pill, &self.brush);
            self.brush.SetColor(&color(border));
            self.dc
                .DrawRoundedRectangle(&raw const pill, &self.brush, stroke_w, None);
            self.stroke_action_icon(
                ActionIcon::Clear,
                Vector2 {
                    x: view_w * 0.5,
                    y: view_h * 0.5,
                },
                icon_size,
                fg,
            );
            self.dc.EndDraw(None, None)
        }
    }

    pub(super) fn render_tab_transition(
        &self,
        hdc: HDC,
        bounds: &RECT,
        dpi: u16,
        palette: Palette,
        preview: Option<&TabTransitionPreviewState>,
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
        let radius = preview.map_or(TAB_TRANSITION_CORNER_RADIUS_DIP, |state| {
            state.corner_radius_dip.max(0.0)
        });
        let rect = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: view_w.max(1.0),
            bottom: view_h.max(1.0),
        };
        let rounded = D2D1_ROUNDED_RECT {
            rect,
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.dc.BindDC(hdc, bounds)?;
            self.dc.SetDpi(dpi_f, dpi_f);
            self.dc.BeginDraw();
            self.dc.Clear(Some(&color(palette.surface)));
            if let Some(state) = preview {
                self.draw_preview_bitmap(rounded, &state.image, state.center_aligned);
            }
            if radius > 0.5 {
                self.brush.SetColor(&color(palette.divider));
                self.dc
                    .DrawRoundedRectangle(&raw const rounded, &self.brush, 1.0, None);
            }
            self.dc.EndDraw(None, None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fit_preview_bitmap_rect;
    use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;

    #[test]
    fn fit_preview_bitmap_rect_preserves_aspect_ratio_and_anchoring_in_landscape_and_portrait() {
        let landscape = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: 1200.0,
            bottom: 700.0,
        };
        let folder_land = fit_preview_bitmap_rect(landscape, 288, 384, false);
        assert!((folder_land.left - 0.0).abs() < 0.01);
        assert!((folder_land.top - 0.0).abs() < 0.01);
        assert!(((folder_land.right - folder_land.left) - 525.0).abs() < 0.1);
        assert!(((folder_land.bottom - folder_land.top) - 700.0).abs() < 0.1);

        let image_land = fit_preview_bitmap_rect(landscape, 288, 384, true);
        assert!((image_land.left - 337.5).abs() < 0.1);
        assert!((image_land.top - 0.0).abs() < 0.01);
        assert!(((image_land.right - image_land.left) - 525.0).abs() < 0.1);
        assert!(((image_land.bottom - image_land.top) - 700.0).abs() < 0.1);

        let portrait = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: 360.0,
            bottom: 800.0,
        };
        let folder_port = fit_preview_bitmap_rect(portrait, 288, 384, false);
        assert!((folder_port.left - 0.0).abs() < 0.01);
        assert!((folder_port.top - 0.0).abs() < 0.01);
        assert!(((folder_port.right - folder_port.left) - 360.0).abs() < 0.1);
        assert!(((folder_port.bottom - folder_port.top) - 480.0).abs() < 0.1);

        let image_port = fit_preview_bitmap_rect(portrait, 288, 384, true);
        assert!((image_port.left - 0.0).abs() < 0.01);
        assert!((image_port.top - 160.0).abs() < 0.1);
        assert!(((image_port.right - image_port.left) - 360.0).abs() < 0.1);
        assert!(((image_port.bottom - image_port.top) - 480.0).abs() < 0.1);

        let tile = D2D_RECT_F {
            left: 4.0,
            top: 4.0,
            right: 244.0,
            bottom: 324.0,
        };
        let tile_fit = fit_preview_bitmap_rect(tile, 288, 384, false);
        assert!((tile_fit.left - 4.0).abs() < 0.01);
        assert!((tile_fit.top - 4.0).abs() < 0.01);
        assert!((tile_fit.right - 244.0).abs() < 0.01);
        assert!((tile_fit.bottom - 324.0).abs() < 0.01);
    }
}
