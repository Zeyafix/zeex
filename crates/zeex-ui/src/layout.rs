use serde::{Deserialize, Serialize};
use zeex_core::{ClipboardMode, MAX_DIRECTORY_ROWS};

use crate::{ActionIcon, ColorRole, IconKind, ROW_STYLE, Row, SelectionTransition};

pub const MIN_FONT_SCALE_PCT: u16 = 50;
pub const MAX_FONT_SCALE_PCT: u16 = 300;
pub const DEFAULT_FONT_SCALE_PCT: u16 = 100;
pub const ROW_VERTICAL_PADDING: u32 = 15;
pub const ROW_LINE_GAP: u32 = 2;
pub const ROW_LABEL_GAP: u32 = 8;
pub const FOCUS_STROKE_WIDTH: u16 = 2;

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    #[must_use]
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[must_use]
    pub const fn right(self) -> i32 {
        self.x.saturating_add_unsigned(self.width)
    }

    #[must_use]
    pub const fn bottom(self) -> i32 {
        self.y.saturating_add_unsigned(self.height)
    }

    #[must_use]
    pub const fn center(self) -> Point {
        Point {
            x: self.x.saturating_add_unsigned(self.width / 2),
            y: self.y.saturating_add_unsigned(self.height / 2),
        }
    }

    #[must_use]
    pub const fn contains(self, x: i32, y: i32) -> bool {
        self.width > 0
            && self.height > 0
            && x >= self.x
            && x < self.right()
            && y >= self.y
            && y < self.bottom()
    }

    #[must_use]
    pub const fn inset(self, amount: u32) -> Self {
        let double = amount.saturating_mul(2);
        Self {
            x: self.x.saturating_add_unsigned(amount),
            y: self.y.saturating_add_unsigned(amount),
            width: self.width.saturating_sub(double),
            height: self.height.saturating_sub(double),
        }
    }

    #[must_use]
    pub const fn translate_y(self, dy: i32) -> Self {
        Self {
            y: self.y.saturating_add(dy),
            ..self
        }
    }

    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.width > 0
            && self.height > 0
            && other.width > 0
            && other.height > 0
            && self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RowFocusPart {
    Row,
    Toggle,
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LayoutConfig {
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub font_scale_pct: u16,
    pub reduced_motion: bool,
}

impl LayoutConfig {
    #[must_use]
    pub fn new(
        viewport_width: u32,
        viewport_height: u32,
        font_scale_pct: u16,
        reduced_motion: bool,
    ) -> Self {
        Self {
            viewport_width: viewport_width.max(1),
            viewport_height: viewport_height.max(1),
            font_scale_pct: font_scale_pct.clamp(MIN_FONT_SCALE_PCT, MAX_FONT_SCALE_PCT),
            reduced_motion,
        }
    }

    #[must_use]
    pub fn metrics(self) -> RowMetrics {
        let scale = u32::from(
            self.font_scale_pct
                .clamp(MIN_FONT_SCALE_PCT, MAX_FONT_SCALE_PCT),
        );
        let text_size_u32 = u32::from(ROW_STYLE.text)
            .saturating_mul(scale)
            .saturating_add(50)
            / 100;
        let text_size = u16::try_from(text_size_u32.max(8)).unwrap_or(u16::MAX);
        let secondary_size_u32 = u32::from(ROW_STYLE.secondary_text)
            .saturating_mul(scale)
            .saturating_add(50)
            / 100;
        let secondary_text_size = u16::try_from(secondary_size_u32.max(8)).unwrap_or(u16::MAX);
        let line_height = u32::from(text_size).saturating_mul(135).div_ceil(100);
        let secondary_line_height = u32::from(secondary_text_size)
            .saturating_mul(135)
            .div_ceil(100);
        let two_line_height = line_height
            .saturating_add(ROW_LINE_GAP)
            .saturating_add(secondary_line_height)
            .saturating_add(ROW_VERTICAL_PADDING);
        let row_height = u32::from(ROW_STYLE.target).max(two_line_height);
        let visible_rows = self
            .viewport_height
            .max(1)
            .div_ceil(row_height)
            .clamp(1, MAX_DIRECTORY_ROWS);
        RowMetrics {
            text_size,
            secondary_text_size,
            line_height,
            secondary_line_height,
            row_height,
            visible_rows,
            transition_ms: SelectionTransition::duration_ms(self.reduced_motion),
        }
    }

    #[must_use]
    pub fn row_geometry(self, y: i32) -> RowGeometry {
        let metrics = self.metrics();
        let width = self.viewport_width.max(1);
        let height = metrics.row_height;
        let target = u32::from(ROW_STYLE.target);
        let gutter = u32::from(ROW_STYLE.gutter);
        let pad_start = gutter / 2;
        let pad_end = if width >= target.saturating_add(gutter) {
            gutter
        } else {
            width.saturating_sub(target)
        };
        let toggle_width = target.min(width);
        let toggle_x = width.saturating_sub(pad_end).saturating_sub(toggle_width);
        let icon_x = pad_start.min(toggle_x);
        let icon_width = target.min(toggle_x.saturating_sub(icon_x));
        let label_x = icon_x.saturating_add(icon_width);
        let label_end = toggle_x.saturating_sub(ROW_LABEL_GAP).max(label_x);
        let label_width = label_end.saturating_sub(label_x);
        let label_x_i32 = i32::try_from(label_x).unwrap_or(i32::MAX);
        let stack_height = metrics
            .line_height
            .saturating_add(ROW_LINE_GAP)
            .saturating_add(metrics.secondary_line_height);
        let top_offset = height.saturating_sub(stack_height) / 2;
        let primary_y = y.saturating_add_unsigned(top_offset);
        let secondary_y = primary_y
            .saturating_add_unsigned(metrics.line_height)
            .saturating_add_unsigned(ROW_LINE_GAP);

        RowGeometry {
            row_rect: Rect::new(0, y, width, height),
            activate_rect: Rect::new(0, y, toggle_x, height),
            icon_rect: Rect::new(
                i32::try_from(icon_x).unwrap_or(i32::MAX),
                y,
                icon_width,
                height,
            ),
            label_rect: Rect::new(label_x_i32, y, label_width, height),
            primary_label_rect: Rect::new(label_x_i32, primary_y, label_width, metrics.line_height),
            secondary_label_rect: Rect::new(
                label_x_i32,
                secondary_y,
                label_width,
                metrics.secondary_line_height,
            ),
            toggle_rect: Rect::new(
                i32::try_from(toggle_x).unwrap_or(i32::MAX),
                y,
                toggle_width,
                height,
            ),
            text_size: metrics.text_size,
            secondary_text_size: metrics.secondary_text_size,
            focus_stroke_width: FOCUS_STROKE_WIDTH,
        }
    }
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RowMetrics {
    pub text_size: u16,
    pub secondary_text_size: u16,
    pub line_height: u32,
    pub secondary_line_height: u32,
    pub row_height: u32,
    pub visible_rows: u32,
    pub transition_ms: u16,
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RowGeometry {
    pub row_rect: Rect,
    pub activate_rect: Rect,
    pub icon_rect: Rect,
    pub label_rect: Rect,
    pub primary_label_rect: Rect,
    pub secondary_label_rect: Rect,
    pub toggle_rect: Rect,
    pub text_size: u16,
    pub secondary_text_size: u16,
    pub focus_stroke_width: u16,
}

impl RowGeometry {
    #[must_use]
    pub const fn at_y(self, y: i32) -> Self {
        let dy = y.saturating_sub(self.row_rect.y);
        Self {
            row_rect: self.row_rect.translate_y(dy),
            activate_rect: self.activate_rect.translate_y(dy),
            icon_rect: self.icon_rect.translate_y(dy),
            label_rect: self.label_rect.translate_y(dy),
            primary_label_rect: self.primary_label_rect.translate_y(dy),
            secondary_label_rect: self.secondary_label_rect.translate_y(dy),
            toggle_rect: self.toggle_rect.translate_y(dy),
            text_size: self.text_size,
            secondary_text_size: self.secondary_text_size,
            focus_stroke_width: self.focus_stroke_width,
        }
    }

    #[must_use]
    pub const fn hit_test(self, x: i32, y: i32) -> Option<RowFocusPart> {
        if self.toggle_rect.contains(x, y) {
            Some(RowFocusPart::Toggle)
        } else if self.activate_rect.contains(x, y) {
            Some(RowFocusPart::Row)
        } else {
            None
        }
    }

    #[must_use]
    pub fn draw_commands(
        self,
        row: &Row,
        focused: Option<RowFocusPart>,
        progress_permille: u16,
    ) -> Vec<DrawCommand> {
        let mut commands = Vec::with_capacity(6);
        commands.push(DrawCommand::FillRect {
            rect: self.row_rect,
            color: if row.selected {
                ColorRole::SelectedSurface
            } else {
                ColorRole::Surface
            },
        });
        if self.icon_rect.width >= u32::from(ROW_STYLE.icon) {
            commands.push(DrawCommand::StrokeIcon {
                icon: if row.folder {
                    IconKind::Folder
                } else if crate::is_video_file_name(&row.name) {
                    IconKind::Video
                } else {
                    IconKind::File
                },
                center: self.icon_rect.center(),
                size: u16::from(ROW_STYLE.icon),
                scale_permille: SelectionTransition::MAX_PROGRESS_PERMILLE,
                color: if row.folder {
                    ColorRole::Folder
                } else {
                    ColorRole::Muted
                },
            });
        }
        if self.label_rect.width > 0 {
            self.push_label_commands(row, &mut commands);
        }
        let clamped = progress_permille.min(SelectionTransition::MAX_PROGRESS_PERMILLE);
        let toggle_center = self.toggle_rect.center();
        if clamped > 0 {
            commands.push(DrawCommand::StrokeIcon {
                icon: IconKind::Check,
                center: toggle_center,
                size: u16::from(ROW_STYLE.icon),
                scale_permille: clamped,
                color: ColorRole::Action,
            });
        }
        if clamped < SelectionTransition::MAX_PROGRESS_PERMILLE {
            let radius_tenths = SelectionTransition::dot_radius_tenths(clamped);
            if radius_tenths > 0 {
                commands.push(DrawCommand::FillCircle {
                    center: toggle_center,
                    radius_tenths,
                    color: ColorRole::Muted,
                });
            }
        }
        if let Some(part) = focused {
            let target = match part {
                RowFocusPart::Row => self.activate_rect,
                RowFocusPart::Toggle => self.toggle_rect,
            }
            .inset(1);
            if target.width > 0 && target.height > 0 {
                commands.push(DrawCommand::StrokeRect {
                    rect: target,
                    color: ColorRole::Focus,
                    stroke_width: self.focus_stroke_width,
                });
            }
        }
        commands
    }

    fn trailing_meta_width(self, top: Option<&str>, bottom: Option<&str>) -> u32 {
        if (top.is_none() && bottom.is_none()) || self.label_rect.width < 96 {
            return 0;
        }
        let max_chars = top
            .map_or(0, |text| text.chars().count())
            .max(bottom.map_or(0, |text| text.chars().count()));
        let chars_u32 = u32::try_from(max_chars).unwrap_or(12);
        let estimated = chars_u32
            .saturating_mul(u32::from(self.secondary_text_size))
            .saturating_mul(66)
            .div_ceil(100)
            .saturating_add(6);
        estimated.min(self.label_rect.width.saturating_mul(42) / 100)
    }

    fn push_trailing_meta_commands(
        self,
        top: Option<&str>,
        bottom: Option<&str>,
        trailing_width: u32,
        commands: &mut Vec<DrawCommand>,
    ) {
        if trailing_width == 0 {
            return;
        }
        let trailing_x = self
            .label_rect
            .right()
            .saturating_sub_unsigned(trailing_width);
        if let Some(top_text) = top {
            commands.push(DrawCommand::DrawText {
                rect: Rect::new(
                    trailing_x,
                    self.primary_label_rect.y,
                    trailing_width,
                    self.primary_label_rect.height,
                ),
                text: top_text.to_owned(),
                size: self.secondary_text_size,
                color: ColorRole::Muted,
                ellipsis_middle: false,
                align_right: true,
            });
        }
        if let Some(bottom_text) = bottom {
            commands.push(DrawCommand::DrawText {
                rect: Rect::new(
                    trailing_x,
                    self.secondary_label_rect.y,
                    trailing_width,
                    self.secondary_label_rect.height,
                ),
                text: bottom_text.to_owned(),
                size: self.secondary_text_size,
                color: ColorRole::Muted,
                ellipsis_middle: false,
                align_right: true,
            });
        }
    }

    fn push_row_badge_commands(row: &Row, primary_box: Rect, commands: &mut Vec<DrawCommand>) {
        let mut next_x = primary_box.right().saturating_sub(9);
        if row.readonly {
            commands.push(DrawCommand::StrokeActionIcon {
                icon: ActionIcon::Lock,
                center: Point {
                    x: next_x,
                    y: primary_box.center().y,
                },
                size: 14,
                color: ColorRole::Muted,
            });
            next_x = next_x.saturating_sub(20);
        }
        if let Some(mode) = row.clipboard_state {
            let (icon, color) = match mode {
                ClipboardMode::Cut => (ActionIcon::Scissors, ColorRole::Muted),
                ClipboardMode::Copy => (ActionIcon::Copy, ColorRole::Action),
            };
            commands.push(DrawCommand::StrokeActionIcon {
                icon,
                center: Point {
                    x: next_x,
                    y: primary_box.center().y,
                },
                size: 14,
                color,
            });
        }
    }

    fn push_label_commands(self, row: &Row, commands: &mut Vec<DrawCommand>) {
        let subtitle = row.subtitle.as_deref().filter(|text| !text.is_empty());
        let trailing_top = row
            .trailing_top_meta
            .as_deref()
            .filter(|text| !text.is_empty());
        let trailing_bottom = row
            .trailing_bottom_meta
            .as_deref()
            .filter(|text| !text.is_empty());
        let trailing_width = self.trailing_meta_width(trailing_top, trailing_bottom);
        let content_width = if trailing_width > 0 {
            self.label_rect
                .width
                .saturating_sub(trailing_width)
                .saturating_sub(ROW_LABEL_GAP)
        } else {
            self.label_rect.width
        };

        let primary_base = if subtitle.is_some() || trailing_width > 0 {
            self.primary_label_rect
        } else {
            self.label_rect
        };
        let primary_box = Rect::new(
            primary_base.x,
            primary_base.y,
            content_width,
            primary_base.height,
        );
        let badge_count = u32::from(row.readonly) + u32::from(row.clipboard_state.is_some());
        let badge_space = if badge_count > 0 && primary_box.width > badge_count * 22 + 4 {
            badge_count * 22
        } else {
            0
        };
        let text_rect = Rect::new(
            primary_box.x,
            primary_box.y,
            primary_box.width.saturating_sub(badge_space),
            primary_box.height,
        );
        let title_color = if row.clipboard_state == Some(ClipboardMode::Cut) {
            ColorRole::Muted
        } else {
            ColorRole::Ink
        };
        commands.push(DrawCommand::DrawText {
            rect: text_rect,
            text: row.name.clone(),
            size: self.text_size,
            color: title_color,
            ellipsis_middle: true,
            align_right: false,
        });
        if badge_space > 0 {
            Self::push_row_badge_commands(row, primary_box, commands);
        }
        if let Some(sub) = subtitle {
            commands.push(DrawCommand::DrawText {
                rect: Rect::new(
                    self.secondary_label_rect.x,
                    self.secondary_label_rect.y,
                    content_width,
                    self.secondary_label_rect.height,
                ),
                text: sub.to_owned(),
                size: self.secondary_text_size,
                color: ColorRole::Muted,
                ellipsis_middle: false,
                align_right: false,
            });
        }
        self.push_trailing_meta_commands(trailing_top, trailing_bottom, trailing_width, commands);
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DrawCommand {
    FillRect {
        rect: Rect,
        color: ColorRole,
    },
    StrokeRect {
        rect: Rect,
        color: ColorRole,
        stroke_width: u16,
    },
    StrokeIcon {
        icon: IconKind,
        center: Point,
        size: u16,
        scale_permille: u16,
        color: ColorRole,
    },
    StrokeActionIcon {
        icon: ActionIcon,
        center: Point,
        size: u16,
        color: ColorRole,
    },
    FillCircle {
        center: Point,
        radius_tenths: u16,
        color: ColorRole,
    },
    DrawText {
        rect: Rect,
        text: String,
        size: u16,
        color: ColorRole,
        ellipsis_middle: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        align_right: bool,
    },
}
