use super::{App, Input, control, invalidate, text};
use std::time::Instant;
use windows::Win32::{
    Foundation::HWND,
    UI::{
        Input::KeyboardAndMouse::{
            GetFocus, GetKeyState, SetFocus, VIRTUAL_KEY, VK_0, VK_ADD, VK_CONTROL, VK_ESCAPE,
            VK_LEFT, VK_MENU, VK_NUMPAD0, VK_OEM_4, VK_OEM_6, VK_OEM_COMMA, VK_OEM_MINUS,
            VK_OEM_PLUS, VK_RETURN, VK_RIGHT, VK_S, VK_SHIFT, VK_SUBTRACT, VK_T, VK_TAB, VK_W,
            VK_Y, VK_Z,
        },
        WindowsAndMessaging::{
            BS_OWNERDRAW, MSG, WINDOW_STYLE, WM_KEYDOWN, WM_SYSKEYDOWN, WS_TABSTOP,
        },
    },
};
use windows::core::{Result, w};
use zeex_core::{RotationDirection, TextDocumentSaveMode};
use zeex_ui::{Navigation, NavigationAction as Action, ROW_STYLE};

use super::editors::CloseTarget;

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
const PAGE: usize = 6;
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
    first: usize,
    page: usize,
    transition: Option<Instant>,
}

impl TabBar {
    pub(super) fn new(root: HWND) -> Result<Self> {
        let button = |id, name| {
            control(
                root,
                w!("BUTTON"),
                name,
                id,
                WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW.unsigned_abs()),
            )
        };
        Ok(Self {
            data: None,
            open: false,
            counter: button(TABS, w!("Tabs"))?,
            new_tab: button(NEW, w!("New tab"))?,
            restore: button(RESTORE, w!("Reopen tab"))?,
            earlier: button(EARLIER, w!("Earlier folders"))?,
            later: button(LATER, w!("Later folders"))?,
            prev_page: button(PREV_PAGE, w!("Previous"))?,
            next_page: button(NEXT_PAGE, w!("Next"))?,
            crumbs: (0..TRAIL)
                .map(|i| button(CRUMB + i, w!("")))
                .collect::<Result<_>>()?,
            tiles: (0..PAGE)
                .map(|i| Ok((button(TILE + i, w!(""))?, button(CLOSE + i, w!(""))?)))
                .collect::<Result<_>>()?,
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
        self.transition = None;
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

    pub(super) fn invalidate_highlights(&self) {
        for &hwnd in &self.crumbs {
            invalidate(hwnd);
        }
        for &(tile, close) in &self.tiles {
            invalidate(tile);
            invalidate(close);
        }
    }

    pub(super) fn place(&self, area: [i32; 4], place: impl Fn(HWND, i32, i32, i32, i32, bool)) {
        let [pad, width, h, button] = area;
        let data = self.data.as_ref();
        let count = data.map_or(0, |nav| nav.tabs.len());
        let depth = data.map_or(0, |nav| nav.breadcrumbs.len());
        text(self.counter, &format!("Tabs ({count})"));
        place(self.counter, pad, pad, button, h, data.is_some());
        let top = h + 2 * pad;
        let more = depth > TRAIL;
        let arrow = if more { h } else { 0 };
        place(self.earlier, pad, top, h, h, self.first > 0);
        place(
            self.later,
            pad + width - h,
            top,
            h,
            h,
            self.first + TRAIL < depth,
        );
        let crumb_width = (width - 2 * arrow) / i32::try_from(depth.clamp(1, TRAIL)).unwrap_or(1);
        for (i, &hwnd) in self.crumbs.iter().enumerate() {
            let part = data.and_then(|nav| nav.breadcrumbs.get(self.first + i));
            let x = pad + arrow + i32::try_from(i).unwrap_or_default() * crumb_width;
            text(hwnd, part.map_or("", String::as_str));
            place(hwnd, x, top, crumb_width, h, part.is_some());
        }
        let y = top + h + pad;
        let slot = width / 4;
        place(self.new_tab, pad, y, slot, h, self.open);
        place(
            self.restore,
            pad + slot,
            y,
            slot,
            h,
            self.open && data.is_some_and(|nav| nav.can_restore),
        );
        place(
            self.prev_page,
            pad + slot * 2,
            y,
            slot,
            h,
            self.open && self.page > 0,
        );
        place(
            self.next_page,
            pad + slot * 3,
            y,
            slot,
            h,
            self.open && (self.page + 1) * PAGE < count,
        );
        let tile_width = (width - pad) / 2;
        let slide = self.transition.map_or(0, |start| {
            let elapsed = i32::try_from(start.elapsed().as_millis()).unwrap_or(i32::MAX);
            let duration = i32::from(ROW_STYLE.transition_ms);
            pad * (duration - elapsed).max(0) / duration
        });
        for (i, &(tile, close)) in self.tiles.iter().enumerate() {
            let index = self.page * PAGE + i;
            let x = if i % 2 == 0 {
                pad
            } else {
                pad * 2 + tile_width
            };
            let row = i32::try_from(i / 2).unwrap_or_default();
            let origin = y + h + pad + row * (h * 2 + pad) + slide;
            let tab = data
                .filter(|_| self.open)
                .and_then(|nav| nav.tabs.get(index));
            if let Some(tab) = tab {
                let prefix = if data.is_some_and(|nav| nav.active == tab.id) {
                    "Active tab"
                } else {
                    "Tab"
                };
                text(tile, &format!("{prefix} {} · {}", index + 1, tab.title));
                text(close, &format!("Close tab {} · {}", index + 1, tab.title));
            }
            let visible = tab.is_some();
            place(tile, x, origin, tile_width - h, 2 * h, visible);
            place(close, x + tile_width - h, origin, h, 2 * h, visible);
        }
    }
}

impl App {
    pub(super) fn show_tabs(&mut self, open: bool) {
        let Some(nav) = self.tabs.data.as_ref() else {
            return;
        };
        if open {
            self.volumes.open = false;
            self.ops.trash_open = false;
        }
        self.tabs.open = open;
        let index = nav
            .tabs
            .iter()
            .position(|tab| tab.id == nav.active)
            .unwrap_or_default();
        self.tabs.page = index / PAGE;
        self.tabs.transition = (open && !self.reduced_motion).then(Instant::now);
        self.layout();
        let focus = if open {
            self.tabs
                .tiles
                .get(index % PAGE)
                .map_or(self.tabs.new_tab, |pair| pair.0)
        } else {
            self.list
        };
        unsafe {
            let _ = SetFocus(Some(focus));
        }
        self.list_focused = !open;
        self.sync_uia();
    }

    pub(super) fn animate_tabs(&mut self) {
        if let Some(start) = self.tabs.transition {
            if self.reduced_motion
                || start.elapsed().as_millis() >= u128::from(ROW_STYLE.transition_ms)
            {
                self.tabs.transition = None;
            }
            self.layout();
        }
    }

    fn navigate(&mut self, action: Action) {
        if let Some(connection) = &self.connection {
            let leave = !matches!(action, Action::Close { .. });
            if connection
                .input
                .try_send(Input::Navigate(action, self.first_visible))
                .is_err()
            {
                text(self.status, "Waiting for the phone. Try again.");
            } else if leave && self.tabs.open {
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
                    self.navigate(if id >= CLOSE {
                        Action::Close { id: tab_id }
                    } else {
                        Action::Switch { id: tab_id }
                    });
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
        if msg.message == WM_KEYDOWN && self.editors.settings_open {
            if key == VK_ESCAPE {
                self.toggle_settings(false);
                return true;
            }
            return false;
        }
        if msg.message == WM_KEYDOWN && down(VK_CONTROL) && key == VK_OEM_COMMA {
            if msg.lParam.0 & (1 << 30) == 0 {
                self.toggle_settings(!self.editors.settings_open);
            }
            return true;
        }
        if self.editors.text_mode.is_some() {
            return self.text_editor_shortcut(msg, key, down);
        }
        if self.editors.image_mode.is_some() {
            return self.image_viewer_shortcut(msg, key, down);
        }
        if self.folder.is_none() {
            if msg.message == WM_KEYDOWN
                && key == VK_RETURN
                && unsafe { GetFocus() } == self.address.input
            {
                return self.handle_pairing_enter();
            }
            if msg.message == WM_KEYDOWN && key == VK_ESCAPE && self.connection.is_some() {
                self.cancel_pairing();
                return true;
            }
            return false;
        }
        let Some(nav) = self.tabs.data.as_ref() else {
            return false;
        };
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
        if msg.message == WM_KEYDOWN && self.volumes.open && key == VK_ESCAPE {
            self.show_volumes(false);
            return true;
        }
        if msg.message == WM_KEYDOWN && self.ops.trash_open && key == VK_ESCAPE {
            self.toggle_trash(false);
            return true;
        }
        if msg.message == WM_SYSKEYDOWN && key == VK_LEFT && down(VK_MENU) {
            if self.volumes.open {
                self.show_volumes(false);
            }
            if self.ops.trash_open {
                self.toggle_trash(false);
            }
            if self.tabs.open {
                self.show_tabs(false);
            }
            self.submit(zeex_core::SessionAction::NavigateUp);
        } else if msg.message == WM_KEYDOWN && self.tabs.open && key == VK_ESCAPE {
            self.show_tabs(false);
        } else if msg.message == WM_KEYDOWN && down(VK_CONTROL) {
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
        } else {
            return false;
        }
        true
    }

    fn text_editor_shortcut(
        &mut self,
        msg: &MSG,
        key: VIRTUAL_KEY,
        down: impl Fn(VIRTUAL_KEY) -> bool,
    ) -> bool {
        if msg.message != WM_KEYDOWN {
            return false;
        }
        if key == VK_ESCAPE {
            if self.editors.text_confirm.is_some() {
                self.editors.text_confirm = None;
                self.layout();
            } else {
                self.request_close_text_editor(CloseTarget::BackToFiles);
            }
            return true;
        }
        if !down(VK_CONTROL) {
            return false;
        }
        match key {
            VK_S => {
                self.trigger_text_save(TextDocumentSaveMode::StrictRevision, false);
                true
            }
            VK_Z if down(VK_SHIFT) => {
                self.trigger_text_redo();
                true
            }
            VK_Z => {
                self.trigger_text_undo();
                true
            }
            VK_Y => {
                self.trigger_text_redo();
                true
            }
            _ => false,
        }
    }

    fn image_viewer_shortcut(
        &mut self,
        msg: &MSG,
        key: VIRTUAL_KEY,
        down: impl Fn(VIRTUAL_KEY) -> bool,
    ) -> bool {
        if msg.message != WM_KEYDOWN {
            return false;
        }
        match key {
            VK_ESCAPE => self.close_image_viewer(),
            VK_OEM_4 => self.rotate_active_image(RotationDirection::Left90),
            VK_OEM_6 => self.rotate_active_image(RotationDirection::Right90),
            VK_LEFT if down(VK_CONTROL) => self.rotate_active_image(RotationDirection::Left90),
            VK_RIGHT if down(VK_CONTROL) => self.rotate_active_image(RotationDirection::Right90),
            VK_OEM_PLUS | VK_ADD => self.zoom_image(true),
            VK_OEM_MINUS | VK_SUBTRACT => self.zoom_image(false),
            VK_0 | VK_NUMPAD0 => {
                self.editors.image_zoom = 100;
                self.editors.image_pan = (0.0, 0.0);
                self.update_image_header();
                invalidate(self.editors.image_view);
            }
            _ => return false,
        }
        true
    }
}
