use zeex_ui::{FolderWindow, LayoutConfig, Row, RowFocusPart, RowGeometry};

use super::theme;

pub(super) struct VisibleRowLayout {
    pub(super) index: u32,
    pub(super) geometry: RowGeometry,
}

pub(super) fn measure_row_title_height_dip(config: LayoutConfig, row: &Row) -> u32 {
    let metrics = config.metrics();
    let title_width = config.row_title_width(row);
    if title_width == 0 || row.name.is_empty() {
        return metrics.line_height;
    }
    let mut measured = None;
    theme::with_renderer(|drawing| {
        measured = drawing
            .measure_wrapped_title_height(&row.name, metrics.text_size, title_width)
            .ok();
        Ok(())
    });
    measured.unwrap_or_else(|| {
        config
            .row_geometry_for_row(0, row)
            .primary_label_rect
            .height
    })
}

pub(super) fn layout_visible_rows(
    config: LayoutConfig,
    folder: &FolderWindow,
    first_visible: u32,
) -> Vec<VisibleRowLayout> {
    let metrics = config.metrics();
    let count = metrics
        .visible_rows
        .min(folder.total.saturating_sub(first_visible));
    let viewport_limit = i32::try_from(config.viewport_height).unwrap_or(i32::MAX);
    let mut out = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
    let mut y = 0_i32;
    for slot in 0..count {
        if !out.is_empty() && y >= viewport_limit {
            break;
        }
        let index = first_visible.saturating_add(slot);
        let Some(row) = folder.row_at(index) else {
            continue;
        };
        let title_h = measure_row_title_height_dip(config, row);
        let geometry = config.row_geometry_with_title_height(y, row, title_h);
        y = geometry.row_rect.bottom();
        out.push(VisibleRowLayout { index, geometry });
    }
    out
}

pub(super) fn hit_test_visible_rows(
    config: LayoutConfig,
    folder: &FolderWindow,
    first_visible: u32,
    x_dip: i32,
    y_dip: i32,
) -> Option<(u32, Row, RowFocusPart)> {
    if y_dip < 0 {
        return None;
    }
    for item in layout_visible_rows(config, folder, first_visible) {
        if item.geometry.row_rect.contains(x_dip, y_dip) {
            let part = item.geometry.hit_test(x_dip, y_dip)?;
            let row = folder.row_at(item.index)?.clone();
            return Some((item.index, row, part));
        }
    }
    None
}

pub(super) fn visible_row_count_from(
    config: LayoutConfig,
    folder: &FolderWindow,
    first_visible: u32,
) -> u32 {
    let rows = layout_visible_rows(config, folder, first_visible);
    let viewport_limit = i32::try_from(config.viewport_height).unwrap_or(i32::MAX);
    let full_fit = rows
        .iter()
        .filter(|item| item.geometry.row_rect.bottom() <= viewport_limit)
        .count();
    u32::try_from(full_fit.max(1)).unwrap_or(1)
}
