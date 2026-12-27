use serde::{Deserialize, Serialize};
use zeex_core::{ClipboardMode, MAX_DIRECTORY_ROWS};

use crate::{ActionIcon, ColorRole, IconKind, ROW_STYLE, Row, SelectionTransition};

pub const MIN_FONT_SCALE_PCT: u16 = 50;
pub const MAX_FONT_SCALE_PCT: u16 = 300;
pub const DEFAULT_FONT_SCALE_PCT: u16 = 100;
pub const ROW_TOP_PAD: u32 = 7;
pub const ROW_BOTTOM_PAD: u32 = 7;
pub const ROW_SECTION_GAP: u32 = 3;
pub const ROW_VERTICAL_PADDING: u32 = ROW_TOP_PAD + ROW_BOTTOM_PAD + ROW_SECTION_GAP;
pub const ROW_LINE_GAP: u32 = 2;
pub const ROW_LABEL_GAP: u32 = 8;
pub const ROW_META_GAP: u32 = 10;
pub const FOCUS_STROKE_WIDTH: u16 = 2;
pub const TOGGLE_HALO_DOT_TENTHS: u16 = 42;
pub const TOGGLE_HALO_CHECK_TENTHS: u16 = 108;
const MAX_WRAPPED_LINES: u32 = 16;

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

fn estimate_char_width_hundredths(ch: char) -> u32 {
    match ch {
        ' ' => 32,
        'i' | 'l' | 'I' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' | '`' => 34,
        'f' | 'j' | 'r' | 't' | '-' | '(' | ')' | '[' | ']' | '/' | '\\' => 42,
        'm' | 'w' | 'M' | 'W' | '@' | '%' | '×' => 84,
        '_' | 'A'..='Z' => 68,
        'a'..='z' | '0'..='9' => 56,
        c if c.is_ascii() => 58,
        c if ('\u{0400}'..='\u{04FF}').contains(&c) => 64,
        _ => 92,
    }
}

#[must_use]
pub fn estimate_text_width_dp(text: &str, text_size_dp: u16) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let units: u32 = text
        .chars()
        .map(estimate_char_width_hundredths)
        .fold(0_u32, u32::saturating_add);
    units
        .saturating_mul(u32::from(text_size_dp.max(8)))
        .div_ceil(100)
        .saturating_add(4)
}

fn is_wrap_delimiter(ch: char) -> bool {
    matches!(ch, ' ' | '_' | '-' | '.' | '/' | '\\')
}

#[must_use]
pub fn estimate_wrapped_line_count(text: &str, max_width_dp: u32, text_size_dp: u16) -> u32 {
    if text.is_empty() || max_width_dp == 0 {
        return 1;
    }
    let scale = u32::from(text_size_dp.max(8));
    let max_units = max_width_dp.saturating_mul(100).max(scale);
    let mut lines = 1_u32;
    let mut line_units = 0_u32;
    let mut token_units = 0_u32;

    for ch in text.chars() {
        let ch_units = estimate_char_width_hundredths(ch).saturating_mul(scale);
        if is_wrap_delimiter(ch) {
            let with_ch = token_units.saturating_add(ch_units);
            if line_units > 0 && line_units.saturating_add(with_ch) > max_units {
                lines = lines.saturating_add(1).min(MAX_WRAPPED_LINES);
                line_units = with_ch.min(max_units);
            } else {
                line_units = line_units.saturating_add(with_ch);
            }
            token_units = 0;
            continue;
        }
        token_units = token_units.saturating_add(ch_units);
        if token_units > max_units {
            if line_units > 0 {
                lines = lines.saturating_add(1).min(MAX_WRAPPED_LINES);
                line_units = 0;
            }
            while token_units > max_units {
                lines = lines.saturating_add(1).min(MAX_WRAPPED_LINES);
                token_units = token_units.saturating_sub(max_units);
            }
        }
    }
    if token_units > 0 && line_units > 0 && line_units.saturating_add(token_units) > max_units {
        lines = lines.saturating_add(1).min(MAX_WRAPPED_LINES);
    }
    lines.clamp(1, MAX_WRAPPED_LINES)
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LayoutConfig {
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub font_scale_pct: u16,
    pub reduced_motion: bool,
}

struct RowLanes {
    width: u32,
    icon_x: u32,
    icon_width: u32,
    label_x: u32,
    label_width: u32,
    toggle_x: u32,
    toggle_width: u32,
    meta_right: u32,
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

    fn lanes(self) -> RowLanes {
        let width = self.viewport_width.max(1);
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
        let meta_right = toggle_x.saturating_add(toggle_width);
        let icon_x = pad_start.min(toggle_x);
        let icon_width = target.min(toggle_x.saturating_sub(icon_x));
        let label_x = icon_x.saturating_add(icon_width);
        let label_end = toggle_x.saturating_sub(ROW_LABEL_GAP).max(label_x);
        let label_width = label_end.saturating_sub(label_x);
        RowLanes {
            width,
            icon_x,
            icon_width,
            label_x,
            label_width,
            toggle_x,
            toggle_width,
            meta_right,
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
        let min_content_height = ROW_TOP_PAD
            .saturating_add(line_height)
            .saturating_add(ROW_SECTION_GAP)
            .saturating_add(secondary_line_height)
            .saturating_add(ROW_BOTTOM_PAD);
        let row_height = u32::from(ROW_STYLE.target).max(min_content_height);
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

    fn top_meta_width_for_row(metrics: RowMetrics, lanes: &RowLanes, row: &Row) -> u32 {
        let top = row
            .trailing_top_meta
            .as_deref()
            .filter(|text| !text.is_empty());
        let bottom = row
            .trailing_bottom_meta
            .as_deref()
            .filter(|text| !text.is_empty());
        if top.is_none() && bottom.is_none() {
            return 0;
        }
        let meta_span = lanes.meta_right.saturating_sub(lanes.label_x);
        if meta_span < 96 {
            return 0;
        }
        let top_w = top.map_or(0, |t| {
            estimate_text_width_dp(t, metrics.secondary_text_size)
        });
        let bot_w = bottom.map_or(0, |t| {
            estimate_text_width_dp(t, metrics.secondary_text_size)
        });
        top_w
            .max(bot_w)
            .saturating_add(4)
            .min(meta_span.saturating_mul(42) / 100)
    }

    #[must_use]
    pub fn row_title_width(self, row: &Row) -> u32 {
        let metrics = self.metrics();
        let lanes = self.lanes();
        let max_title_right = lanes.toggle_x.saturating_sub(ROW_LABEL_GAP);
        let top_meta_w = Self::top_meta_width_for_row(metrics, &lanes, row);
        let title_right = if top_meta_w > 0 {
            let meta_left = lanes.meta_right.saturating_sub(top_meta_w);
            let min_right = lanes
                .label_x
                .saturating_add(lanes.label_width / 2)
                .min(max_title_right);
            max_title_right
                .min(meta_left.saturating_sub(ROW_LABEL_GAP))
                .max(min_right)
        } else {
            max_title_right
        };
        title_right.saturating_sub(lanes.label_x)
    }

    #[must_use]
    pub fn row_geometry(self, y: i32) -> RowGeometry {
        let metrics = self.metrics();
        let lanes = self.lanes();
        let height = metrics.row_height;
        let label_x_i32 = i32::try_from(lanes.label_x).unwrap_or(i32::MAX);
        let primary_y = y.saturating_add_unsigned(ROW_TOP_PAD);
        let secondary_y = y
            .saturating_add_unsigned(height)
            .saturating_sub_unsigned(ROW_BOTTOM_PAD)
            .saturating_sub_unsigned(metrics.secondary_line_height);

        RowGeometry {
            row_rect: Rect::new(0, y, lanes.width, height),
            activate_rect: Rect::new(0, y, lanes.toggle_x, height),
            icon_rect: Rect::new(
                i32::try_from(lanes.icon_x).unwrap_or(i32::MAX),
                y,
                lanes.icon_width,
                height,
            ),
            label_rect: Rect::new(label_x_i32, y, lanes.label_width, height),
            primary_label_rect: Rect::new(
                label_x_i32,
                primary_y,
                lanes.label_width,
                metrics.line_height,
            ),
            secondary_label_rect: Rect::new(
                label_x_i32,
                secondary_y,
                lanes.label_width,
                metrics.secondary_line_height,
            ),
            toggle_rect: Rect::new(
                i32::try_from(lanes.toggle_x).unwrap_or(i32::MAX),
                y,
                lanes.toggle_width,
                height,
            ),
            text_size: metrics.text_size,
            secondary_text_size: metrics.secondary_text_size,
            focus_stroke_width: FOCUS_STROKE_WIDTH,
        }
    }

    #[must_use]
    pub fn row_geometry_with_title_height(
        self,
        y: i32,
        row: &Row,
        title_height_dp: u32,
    ) -> RowGeometry {
        let metrics = self.metrics();
        let lanes = self.lanes();
        let title_width = self.row_title_width(row);
        let title_h = title_height_dp.max(metrics.line_height);
        let has_top = row
            .trailing_top_meta
            .as_deref()
            .is_some_and(|text| !text.is_empty());
        let has_sub_top = row
            .trailing_bottom_meta
            .as_deref()
            .is_some_and(|text| !text.is_empty());
        let top_meta_h = if has_top && has_sub_top {
            metrics
                .secondary_line_height
                .saturating_mul(2)
                .saturating_add(ROW_LINE_GAP)
        } else if has_top || has_sub_top {
            metrics.secondary_line_height
        } else {
            0
        };
        let upper_h = title_h.max(top_meta_h);
        let content_h = ROW_TOP_PAD
            .saturating_add(upper_h)
            .saturating_add(ROW_SECTION_GAP)
            .saturating_add(metrics.secondary_line_height)
            .saturating_add(ROW_BOTTOM_PAD);
        let height = metrics.row_height.max(content_h);
        let label_x_i32 = i32::try_from(lanes.label_x).unwrap_or(i32::MAX);
        let primary_y = y.saturating_add_unsigned(ROW_TOP_PAD);
        let secondary_y = y
            .saturating_add_unsigned(height)
            .saturating_sub_unsigned(ROW_BOTTOM_PAD)
            .saturating_sub_unsigned(metrics.secondary_line_height);
        let meta_span_w = lanes.meta_right.saturating_sub(lanes.label_x);

        RowGeometry {
            row_rect: Rect::new(0, y, lanes.width, height),
            activate_rect: Rect::new(0, y, lanes.toggle_x, height),
            icon_rect: Rect::new(
                i32::try_from(lanes.icon_x).unwrap_or(i32::MAX),
                y,
                lanes.icon_width,
                height,
            ),
            label_rect: Rect::new(label_x_i32, y, lanes.label_width, height),
            primary_label_rect: Rect::new(label_x_i32, primary_y, title_width, title_h),
            secondary_label_rect: Rect::new(
                label_x_i32,
                secondary_y,
                meta_span_w,
                metrics.secondary_line_height,
            ),
            toggle_rect: Rect::new(
                i32::try_from(lanes.toggle_x).unwrap_or(i32::MAX),
                y,
                lanes.toggle_width,
                height,
            ),
            text_size: metrics.text_size,
            secondary_text_size: metrics.secondary_text_size,
            focus_stroke_width: FOCUS_STROKE_WIDTH,
        }
    }

    #[must_use]
    pub fn row_geometry_for_row(self, y: i32, row: &Row) -> RowGeometry {
        let metrics = self.metrics();
        let title_width = self.row_title_width(row);
        let lines = estimate_wrapped_line_count(&row.name, title_width, metrics.text_size);
        let title_height = lines.saturating_mul(metrics.line_height);
        self.row_geometry_with_title_height(y, row, title_height)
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
    pub const fn meta_right(self) -> i32 {
        self.toggle_rect.right()
    }

    #[must_use]
    pub fn draw_commands(
        self,
        row: &Row,
        focused: Option<RowFocusPart>,
        progress_permille: u16,
    ) -> Vec<DrawCommand> {
        let mut commands = Vec::with_capacity(10);
        let row_bg = if row.selected {
            ColorRole::SelectedSurface
        } else {
            ColorRole::Surface
        };
        commands.push(DrawCommand::FillRect {
            rect: self.row_rect,
            color: row_bg,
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
            self.push_content_commands(row, &mut commands);
        }
        self.push_toggle_commands(row_bg, progress_permille, &mut commands);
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

    fn push_toggle_commands(
        self,
        row_bg: ColorRole,
        progress_permille: u16,
        commands: &mut Vec<DrawCommand>,
    ) {
        let clamped = progress_permille.min(SelectionTransition::MAX_PROGRESS_PERMILLE);
        let toggle_center = self.toggle_rect.center();
        let halo_span = u32::from(TOGGLE_HALO_CHECK_TENTHS - TOGGLE_HALO_DOT_TENTHS);
        let halo_radius = TOGGLE_HALO_DOT_TENTHS.saturating_add(
            u16::try_from(
                halo_span.saturating_mul(u32::from(clamped))
                    / u32::from(SelectionTransition::MAX_PROGRESS_PERMILLE),
            )
            .unwrap_or(0),
        );
        commands.push(DrawCommand::FillCircle {
            center: toggle_center,
            radius_tenths: halo_radius,
            color: row_bg,
        });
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
    }

    fn trailing_meta_width(self, top: Option<&str>, bottom: Option<&str>) -> u32 {
        let meta_span = u32::try_from(self.meta_right().saturating_sub(self.label_rect.x))
            .unwrap_or(self.label_rect.width);
        if (top.is_none() && bottom.is_none()) || meta_span < 96 {
            return 0;
        }
        let top_w = top.map_or(0, |t| estimate_text_width_dp(t, self.secondary_text_size));
        let bot_w = bottom.map_or(0, |t| estimate_text_width_dp(t, self.secondary_text_size));
        top_w
            .max(bot_w)
            .saturating_add(4)
            .min(meta_span.saturating_mul(42) / 100)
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
        let meta_right = self.meta_right();
        let trailing_x = meta_right.saturating_sub_unsigned(trailing_width);
        let line_h = self.secondary_label_rect.height.max(1);
        let top_y = self.primary_label_rect.y;
        if let Some(top_text) = top {
            commands.push(DrawCommand::DrawText {
                rect: Rect::new(trailing_x, top_y, trailing_width, line_h),
                text: top_text.to_owned(),
                size: self.secondary_text_size,
                color: ColorRole::Muted,
                ellipsis_middle: false,
                align_right: true,
                wrap: false,
            });
        }
        if let Some(bottom_text) = bottom {
            let bottom_y = if top.is_some() {
                top_y
                    .saturating_add_unsigned(line_h)
                    .saturating_add_unsigned(ROW_LINE_GAP)
            } else {
                top_y
            };
            commands.push(DrawCommand::DrawText {
                rect: Rect::new(trailing_x, bottom_y, trailing_width, line_h),
                text: bottom_text.to_owned(),
                size: self.secondary_text_size,
                color: ColorRole::Muted,
                ellipsis_middle: false,
                align_right: true,
                wrap: false,
            });
        }
    }

    fn push_left_badge_commands(
        row: &Row,
        left_x: i32,
        center_y: i32,
        commands: &mut Vec<DrawCommand>,
    ) -> u32 {
        let mut cursor = left_x.saturating_add(7);
        let mut used = 0_u32;
        if row.readonly {
            commands.push(DrawCommand::StrokeActionIcon {
                icon: ActionIcon::Lock,
                center: Point {
                    x: cursor,
                    y: center_y,
                },
                size: 14,
                color: ColorRole::Muted,
            });
            cursor = cursor.saturating_add(18);
            used = used.saturating_add(18);
        }
        if let Some(mode) = row.clipboard_state {
            let (icon, color) = match mode {
                ClipboardMode::Cut => (ActionIcon::Scissors, ColorRole::Muted),
                ClipboardMode::Copy => (ActionIcon::Copy, ColorRole::Action),
            };
            commands.push(DrawCommand::StrokeActionIcon {
                icon,
                center: Point {
                    x: cursor,
                    y: center_y,
                },
                size: 14,
                color,
            });
            used = used.saturating_add(18);
        }
        if used > 0 {
            used.saturating_add(ROW_LABEL_GAP)
        } else {
            0
        }
    }

    fn push_right_badge_commands(
        row: &Row,
        right_x: i32,
        center_y: i32,
        commands: &mut Vec<DrawCommand>,
    ) -> u32 {
        let mut cursor = right_x.saturating_sub(9);
        let mut used = 0_u32;
        if row.readonly {
            commands.push(DrawCommand::StrokeActionIcon {
                icon: ActionIcon::Lock,
                center: Point {
                    x: cursor,
                    y: center_y,
                },
                size: 14,
                color: ColorRole::Muted,
            });
            cursor = cursor.saturating_sub(20);
            used = used.saturating_add(20);
        }
        if let Some(mode) = row.clipboard_state {
            let (icon, color) = match mode {
                ClipboardMode::Cut => (ActionIcon::Scissors, ColorRole::Muted),
                ClipboardMode::Copy => (ActionIcon::Copy, ColorRole::Action),
            };
            commands.push(DrawCommand::StrokeActionIcon {
                icon,
                center: Point {
                    x: cursor,
                    y: center_y,
                },
                size: 14,
                color,
            });
            used = used.saturating_add(20);
        }
        used
    }

    fn push_file_bottom_meta_commands(self, row: &Row, commands: &mut Vec<DrawCommand>) {
        let bottom_y = self.secondary_label_rect.y;
        let bottom_h = self.secondary_label_rect.height;
        let meta_right = self.meta_right();
        let badge_space = Self::push_left_badge_commands(
            row,
            self.label_rect.x,
            self.secondary_label_rect.center().y,
            commands,
        );
        let min_left = self.label_rect.x.saturating_add_unsigned(badge_space);
        let avail_total = u32::try_from(meta_right.saturating_sub(min_left)).unwrap_or(0);
        if avail_total == 0 {
            return;
        }
        let size_text = row.size_meta.as_deref().filter(|text| !text.is_empty());
        let modified_text = row.modified_meta.as_deref().filter(|text| !text.is_empty());
        let size_w = size_text
            .map_or(0, |t| estimate_text_width_dp(t, self.secondary_text_size))
            .min(avail_total);
        if let Some(size) = size_text
            && size_w > 0
        {
            commands.push(DrawCommand::DrawText {
                rect: Rect::new(
                    meta_right.saturating_sub_unsigned(size_w),
                    bottom_y,
                    size_w,
                    bottom_h,
                ),
                text: size.to_owned(),
                size: self.secondary_text_size,
                color: ColorRole::Muted,
                ellipsis_middle: false,
                align_right: true,
                wrap: false,
            });
        }
        if let Some(modified) = modified_text {
            let mod_right = if size_w > 0 {
                meta_right
                    .saturating_sub_unsigned(size_w)
                    .saturating_sub_unsigned(ROW_META_GAP)
            } else {
                meta_right
            };
            let max_mod_w = u32::try_from(mod_right.saturating_sub(min_left)).unwrap_or(0);
            let mod_w = estimate_text_width_dp(modified, self.secondary_text_size).min(max_mod_w);
            if mod_w > 0 {
                commands.push(DrawCommand::DrawText {
                    rect: Rect::new(
                        mod_right.saturating_sub_unsigned(mod_w),
                        bottom_y,
                        mod_w,
                        bottom_h,
                    ),
                    text: modified.to_owned(),
                    size: self.secondary_text_size,
                    color: ColorRole::Muted,
                    ellipsis_middle: false,
                    align_right: true,
                    wrap: false,
                });
            }
        }
    }

    fn push_content_commands(self, row: &Row, commands: &mut Vec<DrawCommand>) {
        let trailing_top = row
            .trailing_top_meta
            .as_deref()
            .filter(|text| !text.is_empty());
        let trailing_bottom = row
            .trailing_bottom_meta
            .as_deref()
            .filter(|text| !text.is_empty());
        let trailing_width = self.trailing_meta_width(trailing_top, trailing_bottom);
        self.push_trailing_meta_commands(trailing_top, trailing_bottom, trailing_width, commands);

        let has_file_bottom = !row.folder
            && (row
                .size_meta
                .as_deref()
                .is_some_and(|text| !text.is_empty())
                || row
                    .modified_meta
                    .as_deref()
                    .is_some_and(|text| !text.is_empty()));
        if has_file_bottom {
            self.push_file_bottom_meta_commands(row, commands);
        } else {
            let badge_space = Self::push_right_badge_commands(
                row,
                self.label_rect.right(),
                self.secondary_label_rect.center().y,
                commands,
            );
            if let Some(sub) = row.subtitle.as_deref().filter(|text| !text.is_empty()) {
                let sub_width = self.label_rect.width.saturating_sub(badge_space);
                if sub_width > 0 {
                    commands.push(DrawCommand::DrawText {
                        rect: Rect::new(
                            self.secondary_label_rect.x,
                            self.secondary_label_rect.y,
                            sub_width,
                            self.secondary_label_rect.height,
                        ),
                        text: sub.to_owned(),
                        size: self.secondary_text_size,
                        color: ColorRole::Muted,
                        ellipsis_middle: false,
                        align_right: false,
                        wrap: false,
                    });
                }
            }
        }

        let max_title_right = self.label_rect.right();
        let title_right = if trailing_width > 0 {
            let meta_left = self.meta_right().saturating_sub_unsigned(trailing_width);
            let min_right = self
                .label_rect
                .x
                .saturating_add_unsigned(self.label_rect.width / 2)
                .min(max_title_right);
            max_title_right
                .min(meta_left.saturating_sub_unsigned(ROW_LABEL_GAP))
                .max(min_right)
        } else {
            max_title_right
        };
        let title_width = u32::try_from(title_right.saturating_sub(self.label_rect.x))
            .unwrap_or(0)
            .min(self.primary_label_rect.width.max(self.label_rect.width));
        let title_rect = Rect::new(
            self.primary_label_rect.x,
            self.primary_label_rect.y,
            title_width,
            self.primary_label_rect.height,
        );
        let title_color = if row.clipboard_state == Some(ClipboardMode::Cut) {
            ColorRole::Muted
        } else {
            ColorRole::Ink
        };
        commands.push(DrawCommand::DrawText {
            rect: title_rect,
            text: row.name.clone(),
            size: self.text_size,
            color: title_color,
            ellipsis_middle: false,
            align_right: false,
            wrap: true,
        });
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
        #[serde(default, skip_serializing_if = "is_false")]
        wrap: bool,
    },
}
