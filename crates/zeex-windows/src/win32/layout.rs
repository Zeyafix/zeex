use std::cell::RefCell;
use std::collections::BTreeMap;

use windows::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Gdi::{HFONT, InvalidateRect, MONITORINFO},
    UI::WindowsAndMessaging::{
        BeginDeferWindowPos, DeferWindowPos, EndDeferWindowPos, SIZE_MINIMIZED, SWP_HIDEWINDOW,
        SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
        SetWindowPos, WM_SETFONT,
    },
};
use zeex_ui::ROW_STYLE;

use super::{App, bounds, editors, invalidate, send};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ControlPlacement {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    visible: bool,
    font: isize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlacementAction {
    Noop,
    Hide,
    Update {
        set_font: bool,
        move_resize: bool,
        show: bool,
        redraw_for_font: bool,
    },
}

pub(super) struct PlacementRequest {
    pub(super) hwnd: HWND,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) w: i32,
    pub(super) h: i32,
    pub(super) visible: bool,
}

struct WindowUpdate {
    hwnd: HWND,
    desired: ControlPlacement,
    move_resize: bool,
    show: bool,
}

struct PlannedLayout {
    hides: Vec<HWND>,
    updates: Vec<WindowUpdate>,
    redraw_only: Vec<HWND>,
}

pub(super) struct LayoutState {
    placements: BTreeMap<isize, ControlPlacement>,
}

impl LayoutState {
    pub(super) const fn new() -> Self {
        Self {
            placements: BTreeMap::new(),
        }
    }

    pub(super) fn apply(&mut self, font: HFONT, requests: Vec<PlacementRequest>) {
        let ordered = deduplicate_placements(requests);
        let planned = self.plan_changes(font, ordered);
        apply_window_positions(&planned.hides, &planned.updates);
        for hwnd in planned.redraw_only {
            invalidate(hwnd);
        }
    }

    fn plan_changes(&mut self, font: HFONT, ordered: Vec<PlacementRequest>) -> PlannedLayout {
        let font_raw = font.0 as isize;
        let mut hides = Vec::new();
        let mut updates = Vec::new();
        let mut redraw_only = Vec::new();

        for req in ordered {
            let key = req.hwnd.0 as isize;
            let previous = self.placements.get(&key).copied();
            let desired = ControlPlacement {
                x: req.x,
                y: req.y,
                w: req.w.max(1),
                h: req.h.max(1),
                visible: req.visible,
                font: font_raw,
            };
            match diff_placement(previous, desired) {
                PlacementAction::Noop => {}
                PlacementAction::Hide => {
                    if let Some(entry) = self.placements.get_mut(&key) {
                        entry.visible = false;
                    }
                    hides.push(req.hwnd);
                }
                PlacementAction::Update {
                    set_font,
                    move_resize,
                    show: should_show,
                    redraw_for_font,
                } => {
                    if set_font {
                        send(req.hwnd, WM_SETFONT, font.0 as usize, 0);
                    }
                    self.placements.insert(key, desired);
                    if move_resize || should_show {
                        updates.push(WindowUpdate {
                            hwnd: req.hwnd,
                            desired,
                            move_resize,
                            show: should_show,
                        });
                    } else if redraw_for_font {
                        redraw_only.push(req.hwnd);
                    }
                }
            }
        }
        PlannedLayout {
            hides,
            updates,
            redraw_only,
        }
    }

    pub(super) fn sync_hidden_fonts(&mut self, font: HFONT) {
        let font_raw = font.0 as isize;
        for (&raw, placement) in &mut self.placements {
            if !placement.visible && placement.font != font_raw {
                send(HWND(raw as *mut _), WM_SETFONT, font.0 as usize, 0);
                placement.font = font_raw;
            }
        }
    }

    pub(super) fn repaint_visible(&self, root: HWND, needs_erase: impl Fn(HWND) -> bool) {
        invalidate(root);
        for (&raw, placement) in &self.placements {
            if placement.visible {
                let hwnd = HWND(raw as *mut _);
                let erase = needs_erase(hwnd);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, erase);
                }
            }
        }
    }
}

pub(super) fn scale_px(value: i32, dpi: u16) -> i32 {
    value * i32::from(dpi) / 96
}

fn diff_placement(
    previous: Option<ControlPlacement>,
    desired: ControlPlacement,
) -> PlacementAction {
    if !desired.visible {
        if previous.is_some_and(|prev| prev.visible) {
            return PlacementAction::Hide;
        }
        return PlacementAction::Noop;
    }
    let set_font = previous.is_none_or(|prev| prev.font != desired.font);
    let move_resize = previous.is_none_or(|prev| {
        prev.x != desired.x || prev.y != desired.y || prev.w != desired.w || prev.h != desired.h
    });
    let show = previous.is_none_or(|prev| !prev.visible);
    if !set_font && !move_resize && !show {
        PlacementAction::Noop
    } else {
        PlacementAction::Update {
            set_font,
            move_resize,
            show,
            redraw_for_font: set_font && !move_resize && !show,
        }
    }
}

pub(super) fn should_layout_for_size(size_type: usize, rect: RECT) -> bool {
    size_type != usize::try_from(SIZE_MINIMIZED).unwrap_or(1)
        && rect.right > rect.left
        && rect.bottom > rect.top
}

fn deduplicate_placements(requests: Vec<PlacementRequest>) -> Vec<PlacementRequest> {
    let mut ordered = Vec::with_capacity(requests.len());
    let mut positions = BTreeMap::new();
    for req in requests {
        let key = req.hwnd.0 as isize;
        if let Some(&slot) = positions.get(&key) {
            if let Some(existing) = ordered.get_mut(slot) {
                *existing = req;
            }
        } else {
            positions.insert(key, ordered.len());
            ordered.push(req);
        }
    }
    ordered
}

fn apply_window_positions(hides: &[HWND], updates: &[WindowUpdate]) {
    let total_swp = hides.len() + updates.len();
    if total_swp == 0 {
        return;
    }
    unsafe {
        let mut hdwp = BeginDeferWindowPos(i32::try_from(total_swp).unwrap_or(64)).ok();
        for &hwnd in hides {
            let flags = SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
            if let Some(handle) = hdwp {
                hdwp = DeferWindowPos(handle, hwnd, None, 0, 0, 0, 0, flags).ok();
            }
            if hdwp.is_none() {
                let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, flags);
            }
        }
        for update in updates {
            let mut flags = SWP_NOZORDER | SWP_NOACTIVATE;
            if update.move_resize {
                flags |= SWP_NOCOPYBITS;
            } else {
                flags |= SWP_NOMOVE | SWP_NOSIZE;
            }
            if update.show {
                flags |= SWP_SHOWWINDOW;
            }
            if let Some(handle) = hdwp {
                hdwp = DeferWindowPos(
                    handle,
                    update.hwnd,
                    None,
                    update.desired.x,
                    update.desired.y,
                    update.desired.w,
                    update.desired.h,
                    flags,
                )
                .ok();
            }
            if hdwp.is_none() {
                let _ = SetWindowPos(
                    update.hwnd,
                    None,
                    update.desired.x,
                    update.desired.y,
                    update.desired.w,
                    update.desired.h,
                    flags,
                );
            }
        }
        if let Some(handle) = hdwp {
            let _ = EndDeferWindowPos(handle);
        }
    }
}

pub(super) fn initial_window_size_for_monitor(
    dpi: u16,
    has_monitor: bool,
    info: &MONITORINFO,
) -> (i32, i32) {
    let (work_w, work_h) = if has_monitor {
        (
            info.rcWork.right - info.rcWork.left,
            info.rcWork.bottom - info.rcWork.top,
        )
    } else {
        (1920, 1040)
    };
    initial_window_size(dpi, work_w, work_h)
}

fn initial_window_size(dpi: u16, work_w: i32, work_h: i32) -> (i32, i32) {
    let dpi_i = i32::from(dpi.max(96));
    let desired_w = 840 * dpi_i / 96;
    let desired_h = 650 * dpi_i / 96;
    let max_w = (work_w - 40).max(456);
    let max_h = (work_h - 40).max(512);
    (desired_w.min(max_w), desired_h.min(max_h))
}

impl App {
    fn collect_editor_overlay(
        &self,
        rect: RECT,
        area: [i32; 4],
        connected: bool,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h, button] = area;
        for hidden in [
            self.pc_status_btn,
            self.settings_btn,
            self.disconnect,
            self.status,
            self.list,
        ] {
            place(hidden, 0, 0, 1, 1, false);
        }
        self.pairing.hide_controls(place);
        let icon_btn = self.scale(40).max(h);
        let show_editor_tabs = !self.editors.settings_open()
            && !self.editors.pc_access_open()
            && self.tabs.data.is_some();
        if show_editor_tabs {
            self.tabs.place_in_editor(
                area,
                rect.bottom,
                self.dpi,
                self.font_scale_pct,
                icon_btn,
                place,
            );
        } else {
            self.tabs.hide_all(place);
        }
        self.toolbar_bar.hide_all(self.ops.trash_btn, place);
        self.volumes.hide_all(place);
        self.clipboard.hide_all(place);
        let overlay_top = h + 2 * pad;
        self.ops.place(
            false,
            false,
            None,
            self.clipboard.inspect_btn,
            [pad, width, h, button, overlay_top, overlay_top],
            place,
        );
        let left_inset = if show_editor_tabs {
            icon_btn + pad / 2
        } else {
            0
        };
        self.editors.place(
            rect,
            area,
            self.dpi,
            self.font_scale_pct,
            connected,
            show_editor_tabs && self.tabs.open,
            left_inset,
            place,
        );
    }

    fn place_top_right_controls(
        &self,
        rect: RECT,
        area: [i32; 4],
        icon_btn: i32,
        gap: i32,
        connected: bool,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h, _] = area;
        if connected {
            place(
                self.disconnect,
                rect.right - pad - icon_btn,
                pad,
                icon_btn,
                h,
                true,
            );
            place(
                self.settings_btn,
                rect.right - pad - icon_btn * 2 - gap,
                pad,
                icon_btn,
                h,
                true,
            );
            place(
                self.pc_status_btn,
                rect.right - pad - icon_btn * 3 - gap * 2,
                pad,
                icon_btn,
                h,
                true,
            );
            self.pairing.hide_controls(place);
        } else {
            place(
                self.settings_btn,
                rect.right - pad - icon_btn,
                pad,
                icon_btn,
                h,
                true,
            );
            place(self.pc_status_btn, 0, 0, 1, 1, false);
            place(self.disconnect, 0, 0, 1, 1, false);
            self.pairing
                .place(rect, [pad, width, h], self.dpi, self.status, place);
        }
    }

    fn collect_main_layout(
        &self,
        rect: RECT,
        area: [i32; 4],
        connected: bool,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h, button] = area;
        let icon_btn = self.scale(40).max(h);
        let gap = pad / 2;
        self.editors.place(
            rect,
            area,
            self.dpi,
            self.font_scale_pct,
            connected,
            false,
            0,
            place,
        );
        self.place_top_right_controls(rect, area, icon_btn, gap, connected, place);

        let overlay = self.ops.overlay_active() || self.volumes.open || self.clipboard.open;
        let overlay_top = h + 2 * pad;
        let crumb_right = self.volumes.place(
            connected,
            self.ops.prompt.is_some() || self.ops.conflict.is_some(),
            [pad, width, h, button],
            icon_btn,
            self.scale(74),
            place,
        );
        let char_px = self.scale(
            (i32::from(ROW_STYLE.text) * i32::from(self.font_scale_pct.max(100)) / 100) * 11 / 20,
        );
        self.tabs.place(
            [pad, width, h, button],
            rect.bottom,
            self.dpi,
            self.font_scale_pct,
            icon_btn,
            pad + icon_btn + gap,
            crumb_right,
            char_px.max(6),
            place,
        );

        let show_toolbar = connected && !self.tabs.open && !overlay;
        let toolbar_y = h + pad + gap;
        let after_toolbar_y = self.toolbar_bar.place(
            show_toolbar,
            [pad, width, h, button],
            toolbar_y,
            icon_btn,
            self.scale(12),
            self.scale(200),
            self.ops.trash_btn,
            self.status,
            place,
        );
        if connected && !show_toolbar {
            place(self.status, 0, 0, 1, 1, false);
        }

        self.ops.place(
            connected,
            self.tabs.open || self.volumes.open || self.clipboard.open,
            self.toolbar.as_ref(),
            self.clipboard.inspect_btn,
            [pad, width, h, button, overlay_top, after_toolbar_y],
            place,
        );
        self.clipboard.place_overlay(
            connected
                && !self.tabs.open
                && !self.volumes.open
                && !self.ops.overlay_active()
                && self.clipboard.open,
            self.toolbar.as_ref(),
            [pad, width, h, button, overlay_top],
            place,
        );
        let has_banner = show_toolbar && self.ops.banner_visible(self.toolbar.as_ref());
        let transfer_bar_h = (h / 3).max(8);
        let list_y = if has_banner {
            after_toolbar_y + self.ops.banner_height(h, transfer_bar_h, gap)
        } else {
            after_toolbar_y
        };
        place(
            self.list,
            0,
            list_y,
            rect.right,
            rect.bottom - list_y,
            show_toolbar,
        );
    }

    pub(super) fn layout(&mut self) {
        let delta = self.sync_chrome();
        let rect = bounds(self.root);
        let pad = self.scale(i32::from(ROW_STYLE.gutter));
        let width = rect.right - pad * 2;
        let button = self.scale(124).min((width - pad) / 5).max(self.scale(76));
        let h = editors::scaled_control_height(self.dpi, self.font_scale_pct);
        let connected = self.folder.is_some();
        let area = [pad, width, h, button];
        let queue = RefCell::new(Vec::with_capacity(96));
        let place = |hwnd, x, y, w, height, visible| {
            queue.borrow_mut().push(PlacementRequest {
                hwnd,
                x,
                y,
                w,
                h: height,
                visible,
            });
        };

        if self.editors.overlay_active() {
            self.collect_editor_overlay(rect, area, connected, &place);
        } else {
            self.collect_main_layout(rect, area, connected, &place);
        }

        self.layout_state.apply(self.font, queue.into_inner());
        self.tabs.raise_overlays();
        if delta.tab_highlight_changed {
            self.tabs.invalidate_highlights();
        }
        if delta.connected_changed {
            invalidate(self.status);
        }
        self.sync_scrollbar();
        self.sync_uia();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ControlPlacement, HWND, PlacementAction, PlacementRequest, RECT, SIZE_MINIMIZED,
        deduplicate_placements, diff_placement, initial_window_size, should_layout_for_size,
    };

    #[test]
    fn initial_window_size_scales_with_dpi_and_clamps_to_work_area() {
        assert_eq!(initial_window_size(96, 1920, 1040), (840, 650));
        assert_eq!(initial_window_size(144, 1920, 1040), (1260, 975));
        assert_eq!(initial_window_size(144, 1024, 728), (984, 688));
        assert_eq!(initial_window_size(192, 1280, 800), (1240, 760));
    }

    #[test]
    fn wm_size_skips_layout_when_minimized_or_zero_client_rect() {
        let zero = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let restored = RECT {
            left: 0,
            top: 0,
            right: 824,
            bottom: 611,
        };
        let minimized = usize::try_from(SIZE_MINIMIZED).unwrap_or(1);
        assert!(!should_layout_for_size(minimized, zero));
        assert!(!should_layout_for_size(minimized, restored));
        assert!(!should_layout_for_size(0, zero));
        assert!(should_layout_for_size(0, restored));
        assert!(should_layout_for_size(2, restored));
    }

    #[test]
    fn placement_diff_skips_unchanged_controls_and_hides_in_place() {
        let hidden = ControlPlacement {
            x: 24,
            y: 48,
            w: 180,
            h: 36,
            visible: false,
            font: 10,
        };
        assert_eq!(diff_placement(None, hidden), PlacementAction::Noop);
        assert_eq!(diff_placement(Some(hidden), hidden), PlacementAction::Noop);

        let visible = ControlPlacement {
            visible: true,
            ..hidden
        };
        assert_eq!(
            diff_placement(None, visible),
            PlacementAction::Update {
                set_font: true,
                move_resize: true,
                show: true,
                redraw_for_font: false,
            }
        );
        assert_eq!(
            diff_placement(Some(hidden), visible),
            PlacementAction::Update {
                set_font: false,
                move_resize: false,
                show: true,
                redraw_for_font: false,
            }
        );
        assert_eq!(
            diff_placement(Some(visible), visible),
            PlacementAction::Noop
        );
        assert_eq!(diff_placement(Some(visible), hidden), PlacementAction::Hide);

        let new_font = ControlPlacement {
            font: 20,
            ..visible
        };
        assert_eq!(
            diff_placement(Some(visible), new_font),
            PlacementAction::Update {
                set_font: true,
                move_resize: false,
                show: false,
                redraw_for_font: true,
            }
        );

        let moved = ControlPlacement { x: 40, ..visible };
        assert_eq!(
            diff_placement(Some(visible), moved),
            PlacementAction::Update {
                set_font: false,
                move_resize: true,
                show: false,
                redraw_for_font: false,
            }
        );
    }

    #[test]
    fn deduplicate_placements_retains_latest_request_in_first_seen_order() {
        let first = HWND(std::ptr::without_provenance_mut(1));
        let second = HWND(std::ptr::without_provenance_mut(2));
        let deduped = deduplicate_placements(vec![
            PlacementRequest {
                hwnd: first,
                x: 0,
                y: 0,
                w: 1,
                h: 1,
                visible: false,
            },
            PlacementRequest {
                hwnd: second,
                x: 10,
                y: 20,
                w: 30,
                h: 40,
                visible: true,
            },
            PlacementRequest {
                hwnd: first,
                x: 50,
                y: 60,
                w: 100,
                h: 36,
                visible: true,
            },
        ]);
        assert_eq!(deduped.len(), 2);
        assert!(deduped.first().is_some_and(|req| {
            req.hwnd == first && req.x == 50 && req.y == 60 && req.w == 100 && req.visible
        }));
        assert!(
            deduped
                .get(1)
                .is_some_and(|req| req.hwnd == second && req.x == 10 && req.visible)
        );
    }
}
