use std::cell::{Cell, RefCell};
use std::time::Instant;

use windows::Win32::{
    Foundation::{HWND, RECT},
    UI::{
        Input::KeyboardAndMouse::{
            GetFocus, GetKeyState, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_LEFT,
            VK_MENU, VK_OEM_COMMA, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_T, VK_TAB, VK_UP, VK_W,
        },
        WindowsAndMessaging::{
            BS_OWNERDRAW, HWND_TOP, IsWindowVisible, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
            SetWindowPos, WINDOW_STYLE, WM_KEYDOWN, WM_SYSKEYDOWN, WS_CLIPSIBLINGS, WS_TABSTOP,
        },
    },
};
use windows::core::{HSTRING, PCWSTR, Result, w};
use zeex_ui::{
    Navigation, NavigationAction as Action, TabViewKind, tab_overview_columns, tabs_accessible_name,
};

use super::drawing_tabs::{tile_caption_height_px, tile_preview_rect_px};
pub(super) use super::tab_previews::register_tab_transition_class;
use super::tab_previews::{
    TAB_TRANSITION_CLASS, TAB_TRANSITION_CORNER_RADIUS_DIP, TAB_TRANSITION_MS,
    TabOverviewTransition, TabPreviewCache, TabPreviewImage, TabTileRenderSlot,
    TabTransitionPreviewState, capture_with_dc, child_rect_in_root, set_elliptic_close_region,
};
use super::{App, Input, bounds, control, invalidate, text, theme};

pub(super) const TABS: usize = 110;
pub(super) const NEW: usize = 111;
pub(super) const RESTORE: usize = 112;
pub(super) const EARLIER: usize = 113;
pub(super) const LATER: usize = 114;
const PREV_PAGE: usize = 115;
const NEXT_PAGE: usize = 116;
pub(super) const CRUMB: usize = 120;
pub(super) const TILE: usize = 130;
pub(super) const CLOSE: usize = 140;
const TAB_TRANSITION: usize = 155;
pub(super) const PAGE: usize = 10;
const TRAIL: usize = 3;

pub(super) struct TabBar {
    pub data: Option<Navigation>,
    pub open: bool,
    counter: HWND,
    new_tab: HWND,
    restore: HWND,
    earlier: HWND,
    later: HWND,
    prev_page: HWND,
    next_page: HWND,
    crumbs: Vec<HWND>,
    tiles: Vec<(HWND, HWND)>,
    transition_view: HWND,
    tile_preview_rects: RefCell<Vec<Option<RECT>>>,
    close_rgn_sizes: RefCell<Vec<(i32, i32)>>,
    last_columns: Cell<usize>,
    first: usize,
    page: usize,
    transition: Option<TabOverviewTransition>,
}

impl TabBar {
    pub(super) fn new(root: HWND) -> Result<Self> {
        let button = |id, name, extra: WINDOW_STYLE| {
            control(
                root,
                w!("BUTTON"),
                name,
                id,
                WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW.unsigned_abs()) | extra,
            )
        };
        let transition_class = HSTRING::from(TAB_TRANSITION_CLASS);
        let transition_view = control(
            root,
            PCWSTR(transition_class.as_ptr()),
            w!(""),
            TAB_TRANSITION,
            WS_CLIPSIBLINGS,
        )?;
        let tiles = (0..PAGE)
            .map(|i| {
                let close = button(CLOSE + i, w!(""), WS_CLIPSIBLINGS)?;
                let tile = button(TILE + i, w!(""), WS_CLIPSIBLINGS)?;
                Ok((tile, close))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            data: None,
            open: false,
            counter: button(TABS, w!("Tabs"), WINDOW_STYLE::default())?,
            new_tab: button(NEW, w!("New tab"), WINDOW_STYLE::default())?,
            restore: button(RESTORE, w!("Reopen tab"), WINDOW_STYLE::default())?,
            earlier: button(EARLIER, w!("Earlier folders"), WINDOW_STYLE::default())?,
            later: button(LATER, w!("Later folders"), WINDOW_STYLE::default())?,
            prev_page: button(PREV_PAGE, w!("Previous"), WINDOW_STYLE::default())?,
            next_page: button(NEXT_PAGE, w!("Next"), WINDOW_STYLE::default())?,
            crumbs: (0..TRAIL)
                .map(|i| button(CRUMB + i, w!(""), WINDOW_STYLE::default()))
                .collect::<Result<_>>()?,
            tiles,
            transition_view,
            tile_preview_rects: RefCell::new(vec![None; PAGE]),
            close_rgn_sizes: RefCell::new(vec![(0, 0); PAGE]),
            last_columns: Cell::new(2),
            first: 0,
            page: 0,
            transition: None,
        })
    }

    pub(super) fn reset(&mut self) {
        self.open = false;
        self.data = None;
        for &crumb in &self.crumbs {
            text(crumb, "");
        }
        for &(tile, close) in &self.tiles {
            text(tile, "");
            text(close, "");
        }
        if let Ok(mut rects) = self.tile_preview_rects.try_borrow_mut() {
            rects.fill(None);
        }
        self.transition = None;
        theme::set_tab_transition_preview(None);
        self.first = 0;
        self.page = 0;
    }

    pub(super) fn update(&mut self, next: Navigation) -> bool {
        let switched = self
            .data
            .as_ref()
            .is_some_and(|old| old.active != next.active);
        if self
            .data
            .as_ref()
            .is_none_or(|old| old.breadcrumbs != next.breadcrumbs)
            || switched
        {
            self.first = next.breadcrumbs.len().saturating_sub(TRAIL);
        }
        self.page = self.page.min(next.tabs.len().saturating_sub(1) / PAGE);
        self.data = Some(next);
        switched
    }

    pub(super) fn current_crumb_id(&self) -> Option<usize> {
        let nav = self.data.as_ref()?;
        let last = nav.breadcrumbs.len().checked_sub(1)?;
        let offset = last.checked_sub(self.first)?;
        (offset < TRAIL).then_some(CRUMB + offset)
    }

    pub(super) fn current_tile_slot(&self) -> Option<usize> {
        let nav = self.data.as_ref()?;
        (0..PAGE).find(|&slot| {
            nav.tabs
                .get(self.page * PAGE + slot)
                .is_some_and(|tab| tab.id == nav.active)
        })
    }

    pub(super) fn page_render_slots(
        &self,
        cache: &TabPreviewCache,
    ) -> Vec<Option<TabTileRenderSlot>> {
        let Some(nav) = self.data.as_ref() else {
            return Vec::new();
        };
        (0..PAGE)
            .map(|slot| {
                let tile = nav.tabs.get(self.page * PAGE + slot)?.clone();
                let preview = cache.peek(&tile.id, &tile.preview_stamp).cloned();
                Some(TabTileRenderSlot { tile, preview })
            })
            .collect()
    }

    pub(super) fn tile_preview_rect(&self, slot: usize) -> Option<RECT> {
        self.tile_preview_rects
            .try_borrow()
            .ok()
            .and_then(|rects| rects.get(slot).copied().flatten())
    }

    pub(super) fn raise_overlays(&self) {
        if self.transition.is_some() {
            unsafe {
                let _ = SetWindowPos(
                    self.transition_view,
                    Some(HWND_TOP),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            invalidate(self.transition_view);
        }
    }

    pub(super) fn invalidate_highlights(&self) {
        invalidate(self.counter);
        for &hwnd in &self.crumbs {
            invalidate(hwnd);
        }
        for &(tile, close) in &self.tiles {
            invalidate(tile);
            invalidate(close);
        }
    }

    pub(super) fn hide_all(&self, place: &impl Fn(HWND, i32, i32, i32, i32, bool)) {
        for hidden in [
            self.counter,
            self.new_tab,
            self.restore,
            self.earlier,
            self.later,
            self.prev_page,
            self.next_page,
            self.transition_view,
        ] {
            place(hidden, 0, 0, 1, 1, false);
        }
        for &hwnd in &self.crumbs {
            place(hwnd, 0, 0, 1, 1, false);
        }
        for &(tile, close) in &self.tiles {
            place(tile, 0, 0, 1, 1, false);
            place(close, 0, 0, 1, 1, false);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn place_breadcrumbs(
        &self,
        data: Option<&Navigation>,
        pad: i32,
        h: i32,
        crumb_left: i32,
        crumb_right: i32,
        char_px: i32,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let depth = data.map_or(0, |nav| nav.breadcrumbs.len());
        let show_crumbs = data.is_some();
        let crumb_avail = (crumb_right - crumb_left).max(0);
        let more = depth > TRAIL;
        let show_earlier = show_crumbs && self.first > 0;
        let show_later = show_crumbs && self.first + TRAIL < depth;
        let left_arrow = if show_earlier { h } else { 0 };
        let right_arrow = if show_later { h } else { 0 };
        let inner_avail = (crumb_avail - left_arrow - right_arrow).max(0);
        let visible_parts: Vec<&str> = (0..TRAIL)
            .filter_map(|i| data.and_then(|nav| nav.breadcrumbs.get(self.first + i)))
            .map(String::as_str)
            .collect();
        let min_crumb = (char_px * 7).max(48);
        let max_crumb = (char_px * 26).max(160);
        let raw_widths: Vec<i32> = visible_parts
            .iter()
            .enumerate()
            .map(|(i, part)| {
                let extra = if i > 0 { 4 } else { 0 };
                let chars = i32::try_from(part.chars().count()).unwrap_or(12);
                ((chars + extra) * char_px + pad + 4).clamp(min_crumb, max_crumb)
            })
            .collect();
        let sum_raw: i32 = raw_widths.iter().sum();
        let widths: Vec<i32> = if sum_raw > inner_avail && sum_raw > 0 {
            let count_i = i32::try_from(raw_widths.len()).unwrap_or(1).max(1);
            let floor_w = (inner_avail / count_i).min(min_crumb).max(24);
            raw_widths
                .iter()
                .map(|&w| (w * inner_avail / sum_raw).max(floor_w))
                .collect()
        } else {
            raw_widths
        };
        let mut cursor_x = crumb_left;
        place(self.earlier, cursor_x, pad, h, h, show_earlier);
        if show_earlier {
            cursor_x += h;
        }
        for (i, &hwnd) in self.crumbs.iter().enumerate() {
            let part = visible_parts.get(i).copied();
            text(hwnd, part.unwrap_or(""));
            if part.is_some() {
                let remaining = (crumb_right - right_arrow - cursor_x).max(0);
                let w = widths.get(i).copied().unwrap_or(min_crumb).min(remaining);
                place(hwnd, cursor_x, pad, w.max(1), h, show_crumbs && w >= 16);
                cursor_x += w;
            } else {
                place(hwnd, 0, 0, 1, 1, false);
            }
        }
        let later_x = if more {
            cursor_x.min(crumb_right - h).max(crumb_left)
        } else {
            crumb_right - h
        };
        place(self.later, later_x, pad, h, h, show_later);
    }

    fn update_close_region(&self, slot: usize, close: HWND, size: i32) {
        if let Ok(mut sizes) = self.close_rgn_sizes.try_borrow_mut()
            && let Some(entry) = sizes.get_mut(slot)
            && *entry != (size, size)
        {
            *entry = (size, size);
            set_elliptic_close_region(close, size);
        }
    }

    fn place_transition_overlay(&self, place: &impl Fn(HWND, i32, i32, i32, i32, bool)) {
        if let Some(anim) = &self.transition {
            let rect = anim.interpolated_rect();
            place(
                self.transition_view,
                rect.left,
                rect.top,
                (rect.right - rect.left).max(16),
                (rect.bottom - rect.top).max(16),
                true,
            );
        } else {
            place(self.transition_view, 0, 0, 1, 1, false);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn place_overview_grid(
        &self,
        area: [i32; 4],
        client_height: i32,
        dpi: u16,
        font_scale_pct: u16,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h, _button] = area;
        let data = self.data.as_ref();
        let count = data.map_or(0, |nav| nav.tabs.len());
        let y = h + 2 * pad;
        let dpi_i = i32::from(dpi.max(96));
        let scale_px = |dip: i32| dip * dpi_i / 96;
        let action_gap = (pad / 2).max(scale_px(8));
        let action_w = scale_px(148)
            .min((width - action_gap * 3) / 4)
            .max(scale_px(92));
        place(self.new_tab, pad, y, action_w, h, self.open);
        place(
            self.restore,
            pad + action_w + action_gap,
            y,
            action_w,
            h,
            self.open && data.is_some_and(|nav| nav.can_restore),
        );
        place(
            self.prev_page,
            pad + (action_w + action_gap) * 2,
            y,
            action_w,
            h,
            self.open && self.page > 0,
        );
        place(
            self.next_page,
            pad + (action_w + action_gap) * 3,
            y,
            action_w,
            h,
            self.open && (self.page + 1) * PAGE < count,
        );
        let width_dip =
            u32::try_from(width.max(1)).unwrap_or(1).saturating_mul(96) / u32::from(dpi.max(96));
        let cols = tab_overview_columns(width_dip, false).max(2);
        self.last_columns.set(cols);

        let grid_top = y + h + pad;
        let avail_h = (client_height - grid_top - pad).max(scale_px(180));
        let visible_count = data.filter(|_| self.open).map_or(0, |nav| {
            nav.tabs.len().saturating_sub(self.page * PAGE).min(PAGE)
        });
        let rows = visible_count.div_ceil(cols).max(1);
        let gap = pad.max(scale_px(12));
        let cols_i = i32::try_from(cols).unwrap_or(2).max(1);
        let rows_i = i32::try_from(rows).unwrap_or(1).max(1);
        let col_w = ((width - gap * (cols_i - 1)) / cols_i).max(scale_px(120));
        let caption_h = tile_caption_height_px(dpi, font_scale_pct);
        let ideal_preview_h = (col_w - scale_px(8)).max(scale_px(48)) * 4 / 3;
        let max_row_h = ((avail_h - gap * (rows_i - 1)) / rows_i).max(caption_h + scale_px(64));
        let card_h = (ideal_preview_h + caption_h + scale_px(10)).min(max_row_h);
        let close_sz = scale_px(28).clamp(24, 42);
        let close_pad = scale_px(6).max(4);

        let mut rects_guard = self.tile_preview_rects.try_borrow_mut().ok();
        for (i, &(tile, close)) in self.tiles.iter().enumerate() {
            let index = self.page * PAGE + i;
            let col_idx = i32::try_from(i % cols).unwrap_or(0);
            let row_idx = i32::try_from(i / cols).unwrap_or(0);
            let x = pad + col_idx * (col_w + gap);
            let origin = grid_top + row_idx * (card_h + gap);
            let tab = data
                .filter(|_| self.open)
                .and_then(|nav| nav.tabs.get(index));
            if let Some(tab) = tab {
                text(tile, &tab.accessible_name);
                text(close, &tab.close_accessible_name);
                let pr = tile_preview_rect_px(col_w, card_h, dpi, font_scale_pct);
                let root_pr = RECT {
                    left: x + pr.left,
                    top: origin + pr.top,
                    right: x + pr.right,
                    bottom: origin + pr.bottom,
                };
                if let Some(slot_rect) = rects_guard.as_mut().and_then(|v| v.get_mut(i)) {
                    *slot_rect = Some(root_pr);
                }
                let close_x = (root_pr.right - close_sz - close_pad).max(root_pr.left + 2);
                let close_y = root_pr.top + close_pad;
                self.update_close_region(i, close, close_sz);
                place(tile, x, origin, col_w, card_h, true);
                place(close, close_x, close_y, close_sz, close_sz, true);
            } else {
                if let Some(slot_rect) = rects_guard.as_mut().and_then(|v| v.get_mut(i)) {
                    *slot_rect = None;
                }
                place(tile, 0, 0, 1, 1, false);
                place(close, 0, 0, 1, 1, false);
            }
        }
        self.place_transition_overlay(place);
    }

    pub(super) fn place_in_editor(
        &self,
        area: [i32; 4],
        client_height: i32,
        dpi: u16,
        font_scale_pct: u16,
        icon_btn: i32,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, _width, h, _button] = area;
        let data = self.data.as_ref();
        let count = data.map_or(0, |nav| nav.tabs.len());
        text(self.counter, &tabs_accessible_name(count));
        place(self.counter, pad, pad, icon_btn, h, data.is_some());
        place(self.earlier, 0, 0, 1, 1, false);
        place(self.later, 0, 0, 1, 1, false);
        for &hwnd in &self.crumbs {
            place(hwnd, 0, 0, 1, 1, false);
        }
        self.place_overview_grid(area, client_height, dpi, font_scale_pct, place);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn place(
        &self,
        area: [i32; 4],
        client_height: i32,
        dpi: u16,
        font_scale_pct: u16,
        icon_btn: i32,
        crumb_left: i32,
        crumb_right: i32,
        char_px: i32,
        place: impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, _width, h, _button] = area;
        let data = self.data.as_ref();
        let count = data.map_or(0, |nav| nav.tabs.len());
        text(self.counter, &tabs_accessible_name(count));
        place(self.counter, pad, pad, icon_btn, h, data.is_some());
        self.place_breadcrumbs(data, pad, h, crumb_left, crumb_right, char_px, &place);
        self.place_overview_grid(area, client_height, dpi, font_scale_pct, &place);
    }

    fn overview_tab_order(&self) -> Vec<HWND> {
        let mut order = Vec::with_capacity(4 + PAGE * 2);
        for hwnd in [
            self.counter,
            self.new_tab,
            self.restore,
            self.prev_page,
            self.next_page,
        ] {
            if unsafe { IsWindowVisible(hwnd).as_bool() } {
                order.push(hwnd);
            }
        }
        for &(tile, close) in &self.tiles {
            if unsafe { IsWindowVisible(tile).as_bool() } {
                order.push(tile);
                if unsafe { IsWindowVisible(close).as_bool() } {
                    order.push(close);
                }
            }
        }
        order
    }

    fn handle_overview_key(&self, key: VIRTUAL_KEY, shift: bool) -> bool {
        let focused = unsafe { GetFocus() };
        if key == VK_TAB {
            let order = self.overview_tab_order();
            let Some(&first) = order.first() else {
                return false;
            };
            let next = if let Some(pos) = order.iter().position(|&h| h == focused) {
                if shift {
                    order
                        .get((pos + order.len() - 1) % order.len())
                        .copied()
                        .unwrap_or(first)
                } else {
                    order.get((pos + 1) % order.len()).copied().unwrap_or(first)
                }
            } else {
                first
            };
            unsafe {
                let _ = SetFocus(Some(next));
            }
            return true;
        }
        let tile_slot = self
            .tiles
            .iter()
            .position(|&(tile, close)| tile == focused || close == focused);
        let Some(slot) = tile_slot else {
            return false;
        };
        let visible_slots = self
            .tiles
            .iter()
            .filter(|&&(tile, _)| unsafe { IsWindowVisible(tile).as_bool() })
            .count();
        if visible_slots == 0 {
            return false;
        }
        let cols = self.last_columns.get().max(1);
        let next_slot = match key {
            VK_LEFT => slot.saturating_sub(1),
            VK_RIGHT => (slot + 1).min(visible_slots.saturating_sub(1)),
            VK_UP => slot.saturating_sub(cols),
            VK_DOWN => (slot + cols).min(visible_slots.saturating_sub(1)),
            _ => return false,
        };
        if let Some(&(target, _)) = self.tiles.get(next_slot) {
            unsafe {
                let _ = SetFocus(Some(target));
            }
            return true;
        }
        false
    }
}

impl App {
    fn active_view_kind(&self) -> TabViewKind {
        if self.editors.text_active() {
            TabViewKind::Text
        } else if self.editors.image_active() {
            TabViewKind::Image
        } else {
            TabViewKind::Folder
        }
    }

    fn content_rect_for_view_kind(&self, view_kind: TabViewKind) -> Option<RECT> {
        let target_hwnd = match view_kind {
            TabViewKind::Text if self.editors.text_active() => {
                Some(self.editors.text_input_handle())
            }
            TabViewKind::Image if self.editors.image_active() => {
                Some(self.editors.image_view_handle())
            }
            TabViewKind::Folder if !self.editors.overlay_active() => Some(self.list),
            _ => None,
        };
        let active_hwnd = if self.editors.text_active() {
            self.editors.text_input_handle()
        } else if self.editors.image_active() {
            self.editors.image_view_handle()
        } else {
            self.list
        };
        target_hwnd
            .and_then(|hwnd| child_rect_in_root(hwnd, self.root))
            .or_else(|| child_rect_in_root(active_hwnd, self.root))
            .or_else(|| {
                let root_rect = bounds(self.root);
                let top = self.scale(64);
                (root_rect.bottom > top + 40).then_some(RECT {
                    left: 0,
                    top,
                    right: root_rect.right,
                    bottom: root_rect.bottom,
                })
            })
    }

    pub(super) fn capture_active_tab_preview(&mut self) -> Option<TabPreviewImage> {
        if self.tabs.open {
            return None;
        }
        let active_tab = self
            .tabs
            .data
            .as_ref()
            .and_then(|nav| nav.tabs.iter().find(|tab| tab.id == nav.active))?
            .clone();
        let captured = if self.editors.text_active() {
            let rect = bounds(self.editors.text_input_handle());
            let w = rect.right - rect.left;
            let h = rect.bottom - rect.top;
            let dpi = self.dpi;
            let font_scale = self.font_scale_pct;
            let palette = self.palette;
            let content = self.editors.visible_text_preview();
            capture_with_dc(w, h, palette.surface, false, |dc, area| {
                theme::with_renderer(|drawing| {
                    drawing.render_text_preview(dc, &area, dpi, font_scale, palette, &content)
                });
            })
        } else if self.editors.image_active() {
            let rect = bounds(self.editors.image_view_handle());
            let w = rect.right - rect.left;
            let h = rect.bottom - rect.top;
            let dpi = self.dpi;
            let palette = self.palette;
            let reduced_motion = self.reduced_motion;
            capture_with_dc(w, h, palette.surface, true, |dc, area| {
                self.editors
                    .paint_image_to_dc(dc, area, dpi, palette, reduced_motion);
            })
        } else if let Some(folder) = self.folder.as_ref() {
            let rect = bounds(self.list);
            let w = rect.right - rect.left;
            let h = rect.bottom - rect.top;
            let is_empty = folder.total == 0;
            let dpi = self.dpi;
            let font_scale = self.font_scale_pct;
            let palette = self.palette;
            capture_with_dc(w, h, palette.surface, false, |dc, area| {
                if is_empty {
                    theme::with_renderer(|drawing| {
                        drawing.render_empty_folder_preview(dc, &area, dpi, font_scale, palette)
                    });
                } else {
                    self.paint_list_to_dc(dc, area);
                }
            })
        } else {
            None
        }?;
        self.tab_previews
            .insert(active_tab.id, active_tab.preview_stamp, captured.clone());
        Some(captured)
    }

    fn start_tab_transition(
        &mut self,
        from_rect: RECT,
        to_rect: RECT,
        preview: Option<TabPreviewImage>,
        expanding: bool,
        center_aligned: bool,
    ) {
        if self.reduced_motion {
            self.tabs.transition = None;
            theme::set_tab_transition_preview(None);
            return;
        }
        let Some(image) = preview else {
            self.tabs.transition = None;
            theme::set_tab_transition_preview(None);
            return;
        };
        let initial_radius = if expanding {
            TAB_TRANSITION_CORNER_RADIUS_DIP
        } else {
            0.0
        };
        theme::set_tab_transition_preview(Some(TabTransitionPreviewState {
            image,
            center_aligned,
            corner_radius_dip: initial_radius,
        }));
        self.tabs.transition = Some(TabOverviewTransition {
            started_at: Instant::now(),
            from_rect,
            to_rect,
            expanding,
        });
    }

    pub(super) fn show_tabs(&mut self, open: bool) {
        if open {
            self.save_active_tab_editor_viewport();
        }
        if self.tabs.data.is_none() {
            return;
        }
        let mut shrink_capture: Option<(RECT, TabPreviewImage, bool)> = None;
        let mut expand_from: Option<(RECT, Option<TabPreviewImage>, TabViewKind)> = None;
        if open {
            if self.editors.text_active() {
                self.flush_pending_text_sync(true);
            }
            let active_kind = self.active_view_kind();
            let content_rect = self.content_rect_for_view_kind(active_kind);
            let captured = self.capture_active_tab_preview();
            if let (Some(from_rect), Some(img)) = (content_rect, captured) {
                shrink_capture = Some((from_rect, img, active_kind == TabViewKind::Image));
            }
            self.volumes.open = false;
            self.ops.trash_open = false;
            self.clipboard.open = false;
        } else if self.tabs.open
            && self.tabs.transition.is_none()
            && let Some(slot) = self.tabs.current_tile_slot()
            && let Some(from_rect) = self.tabs.tile_preview_rect(slot)
        {
            let target_tab = self
                .tabs
                .data
                .as_ref()
                .and_then(|nav| nav.tabs.get(self.tabs.page * PAGE + slot));
            let view_kind = target_tab.map_or_else(|| self.active_view_kind(), |tab| tab.view_kind);
            let preview = target_tab
                .and_then(|tab| self.tab_previews.peek(&tab.id, &tab.preview_stamp).cloned());
            expand_from = Some((from_rect, preview, view_kind));
        }
        self.tabs.open = open;
        if let Some(nav) = self.tabs.data.as_ref() {
            self.tab_previews.reconcile(&nav.tabs);
        }
        let index = self
            .tabs
            .data
            .as_ref()
            .and_then(|nav| nav.tabs.iter().position(|tab| tab.id == nav.active))
            .unwrap_or_default();
        self.tabs.page = index / PAGE;
        self.layout();

        if open {
            if let Some((from_rect, img, center_aligned)) = shrink_capture
                && let Some(to_rect) = self.tabs.tile_preview_rect(index % PAGE)
            {
                self.start_tab_transition(from_rect, to_rect, Some(img), false, center_aligned);
                self.layout();
            }
        } else if let Some((from_rect, preview, view_kind)) = expand_from
            && let Some(to_rect) = self.content_rect_for_view_kind(view_kind)
        {
            self.start_tab_transition(
                from_rect,
                to_rect,
                preview,
                true,
                view_kind == TabViewKind::Image,
            );
            self.layout();
        }

        let focus = if open {
            self.tabs
                .tiles
                .get(index % PAGE)
                .map_or(self.tabs.new_tab, |pair| pair.0)
        } else {
            self.editors.active_focus_handle().unwrap_or(self.list)
        };
        unsafe {
            let _ = SetFocus(Some(focus));
        }
        self.list_focused = !open && !self.editors.overlay_active();
        self.sync_uia();
    }

    pub(super) fn animate_tabs(&mut self) {
        if let Some(anim) = &self.tabs.transition {
            if self.reduced_motion || anim.started_at.elapsed().as_millis() >= TAB_TRANSITION_MS {
                self.tabs.transition = None;
                theme::set_tab_transition_preview(None);
            } else {
                theme::update_tab_transition_corner_radius(anim.corner_radius_dip());
            }
            self.layout();
        }
    }

    fn navigate(&mut self, action: Action) {
        if let Action::Close { id } = action {
            self.request_close_tab_safely(id);
            return;
        }
        self.save_active_tab_editor_viewport();
        if !self.tabs.open {
            let _ = self.capture_active_tab_preview();
        }
        if let Some(connection) = &self.connection {
            if connection
                .input
                .try_send(Input::Navigate(action, self.first_visible))
                .is_err()
            {
                text(self.status, "Waiting for the phone. Try again.");
            } else if self.tabs.open {
                self.show_tabs(false);
            }
        }
    }

    pub(super) fn tab_click(&mut self, id: usize) {
        let Some(nav) = self.tabs.data.as_ref() else {
            return;
        };
        match id {
            TABS => return self.show_tabs(!self.tabs.open),
            NEW => return self.navigate(Action::New),
            RESTORE => return self.navigate(Action::Restore),
            EARLIER => self.tabs.first = self.tabs.first.saturating_sub(1),
            LATER if self.tabs.first + TRAIL < nav.breadcrumbs.len() => self.tabs.first += 1,
            PREV_PAGE => self.tabs.page = self.tabs.page.saturating_sub(1),
            NEXT_PAGE if (self.tabs.page + 1) * PAGE < nav.tabs.len() => self.tabs.page += 1,
            CRUMB..TILE if id - CRUMB < TRAIL => {
                let index = self.tabs.first + id - CRUMB;
                if let Ok(index) = u32::try_from(index) {
                    self.navigate(Action::Breadcrumb { index });
                }
                return;
            }
            TILE..
                if self.tabs.open
                    && ((id - TILE) < PAGE || (CLOSE..CLOSE + PAGE).contains(&id)) =>
            {
                let slot = if id >= CLOSE { id - CLOSE } else { id - TILE };
                if let Some(tab) = nav.tabs.get(self.tabs.page * PAGE + slot) {
                    let tab_id = tab.id.clone();
                    if id >= CLOSE {
                        self.navigate(Action::Close { id: tab_id });
                    } else {
                        let view_kind = tab.view_kind;
                        let expand_from = self.tabs.tile_preview_rect(slot);
                        let expand_preview =
                            self.tab_previews.get(&tab.id, &tab.preview_stamp).cloned();
                        let expand_to = self.content_rect_for_view_kind(view_kind);
                        if let (Some(from_rect), Some(to_rect)) = (expand_from, expand_to) {
                            self.start_tab_transition(
                                from_rect,
                                to_rect,
                                expand_preview,
                                true,
                                view_kind == TabViewKind::Image,
                            );
                        }
                        self.navigate(Action::Switch { id: tab_id });
                    }
                }
                return;
            }
            _ => return,
        }
        self.layout();
    }

    pub(super) fn shortcut(&mut self, msg: &MSG) -> bool {
        let down = |key: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(key.0)) < 0 };
        let key = VIRTUAL_KEY(u16::try_from(msg.wParam.0).unwrap_or_default());
        if let Some(handled) = self.settings_overlay_shortcut(msg, key) {
            return handled;
        }
        if msg.message == WM_KEYDOWN && down(VK_CONTROL) && key == VK_OEM_COMMA {
            if msg.lParam.0 & (1 << 30) == 0 {
                self.toggle_settings(!self.editors.settings_open());
            }
            return true;
        }
        if msg.message == WM_KEYDOWN && self.tabs.open && key == VK_ESCAPE {
            self.show_tabs(false);
            return true;
        }
        if msg.message == WM_KEYDOWN
            && self.tabs.open
            && !down(VK_CONTROL)
            && !down(VK_MENU)
            && self.tabs.handle_overview_key(key, down(VK_SHIFT))
        {
            return true;
        }
        if msg.message == WM_KEYDOWN
            && down(VK_CONTROL)
            && self.tabs.data.is_some()
            && self.ops.prompt.is_none()
            && self.ops.conflict.is_none()
            && self.handle_ctrl_tab_shortcut(msg, key, down)
        {
            return true;
        }
        if self.editors.text_active() {
            return self.text_editor_shortcut(msg, key, down);
        }
        if self.editors.image_active() {
            return self.image_viewer_shortcut(msg, key, down);
        }
        if self.folder.is_none() {
            if msg.message == WM_KEYDOWN
                && key == VK_RETURN
                && unsafe { GetFocus() } == self.pairing.address_input()
            {
                return self.handle_pairing_enter();
            }
            if msg.message == WM_KEYDOWN && key == VK_ESCAPE && self.connection.is_some() {
                self.cancel_pairing();
                return true;
            }
            return false;
        }
        if self.tabs.data.is_none() {
            return false;
        }
        if self.ops.prompt.is_some() {
            if msg.message == WM_KEYDOWN && key == VK_RETURN {
                self.submit_prompt();
                return true;
            }
            if msg.message == WM_KEYDOWN && key == VK_ESCAPE {
                self.cancel_prompt();
                return true;
            }
            return false;
        }
        if self.ops.conflict.is_some() {
            if msg.message == WM_KEYDOWN && key == VK_ESCAPE {
                self.cancel_conflict_panel();
                return true;
            }
            return false;
        }
        if msg.message == WM_KEYDOWN && key == VK_ESCAPE && self.dismiss_navigation_overlay() {
            return true;
        }
        if msg.message == WM_SYSKEYDOWN && (key == VK_LEFT || key == VK_UP) && down(VK_MENU) {
            self.dismiss_all_navigation_overlays();
            self.submit(zeex_core::SessionAction::NavigateUp);
        } else if msg.message == WM_KEYDOWN && self.tabs.open && key == VK_ESCAPE {
            self.show_tabs(false);
        } else {
            return false;
        }
        true
    }

    fn handle_ctrl_tab_shortcut(
        &mut self,
        msg: &MSG,
        key: VIRTUAL_KEY,
        down: impl Fn(VIRTUAL_KEY) -> bool,
    ) -> bool {
        let Some(nav) = self.tabs.data.as_ref() else {
            return false;
        };
        let action = match key {
            VK_T if down(VK_SHIFT) && nav.can_restore => Action::Restore,
            VK_T if !down(VK_SHIFT) => Action::New,
            VK_W => Action::Close {
                id: nav.active.clone(),
            },
            VK_TAB if down(VK_SHIFT) => Action::Previous,
            VK_TAB => Action::Next,
            _ => return false,
        };
        if msg.lParam.0 & (1 << 30) == 0 {
            self.navigate(action);
        }
        true
    }

    fn dismiss_navigation_overlay(&mut self) -> bool {
        if self.volumes.open {
            self.show_volumes(false);
        } else if self.ops.trash_open {
            self.toggle_trash(false);
        } else if self.clipboard.open {
            self.toggle_clipboard(false);
        } else {
            return false;
        }
        true
    }

    fn dismiss_all_navigation_overlays(&mut self) {
        if self.volumes.open {
            self.show_volumes(false);
        }
        if self.ops.trash_open {
            self.toggle_trash(false);
        }
        if self.clipboard.open {
            self.toggle_clipboard(false);
        }
        if self.tabs.open {
            self.show_tabs(false);
        }
    }
}
