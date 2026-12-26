use windows::Win32::{
    Foundation::HWND,
    UI::{Input::KeyboardAndMouse::SetFocus, WindowsAndMessaging::WINDOW_STYLE},
};
use windows::core::{Result, w};
use zeex_ui::FolderToolbar;

use super::{App, Input, control, create_owner_button, set_enabled, text};

pub(super) const CLIPBOARD_INSPECT: usize = 560;
pub(super) const CLIPBOARD_BACK: usize = 561;
pub(super) const CLIPBOARD_PANEL_PASTE: usize = 562;
pub(super) const CLIPBOARD_PANEL_CLEAR: usize = 563;
pub(super) const CLIPBOARD_PREV: usize = 564;
pub(super) const CLIPBOARD_NEXT: usize = 565;
pub(super) const CLIPBOARD_REMOVE: usize = 570;
pub(super) const CLIPBOARD_PAGE: usize = 6;

pub(super) struct ClipboardPanel {
    pub(super) open: bool,
    page: usize,
    pub(super) inspect_btn: HWND,
    pub(super) back: HWND,
    title: HWND,
    pub(super) paste_btn: HWND,
    pub(super) clear_btn: HWND,
    prev: HWND,
    next: HWND,
    rows: Vec<(HWND, HWND)>,
}

impl ClipboardPanel {
    pub(super) fn new(root: HWND) -> Result<Self> {
        let label = |name| control(root, w!("STATIC"), name, 0, WINDOW_STYLE::default());
        let mut rows = Vec::with_capacity(CLIPBOARD_PAGE);
        for slot in 0..CLIPBOARD_PAGE {
            rows.push((
                label(w!(""))?,
                create_owner_button(root, w!("×"), CLIPBOARD_REMOVE + slot)?,
            ));
        }
        Ok(Self {
            open: false,
            page: 0,
            inspect_btn: create_owner_button(root, w!("View items"), CLIPBOARD_INSPECT)?,
            back: create_owner_button(root, w!("Back to files"), CLIPBOARD_BACK)?,
            title: label(w!("Clipboard"))?,
            paste_btn: create_owner_button(root, w!("Paste here"), CLIPBOARD_PANEL_PASTE)?,
            clear_btn: create_owner_button(root, w!("Clear"), CLIPBOARD_PANEL_CLEAR)?,
            prev: create_owner_button(root, w!("Previous"), CLIPBOARD_PREV)?,
            next: create_owner_button(root, w!("Next"), CLIPBOARD_NEXT)?,
            rows,
        })
    }

    pub(super) fn reset(&mut self) {
        self.open = false;
        self.page = 0;
    }

    pub(super) fn hide_all(&self, place: &impl Fn(HWND, i32, i32, i32, i32, bool)) {
        for hwnd in [
            self.inspect_btn,
            self.back,
            self.title,
            self.paste_btn,
            self.clear_btn,
            self.prev,
            self.next,
        ] {
            place(hwnd, 0, 0, 1, 1, false);
        }
        for &(label_hwnd, remove_hwnd) in &self.rows {
            place(label_hwnd, 0, 0, 1, 1, false);
            place(remove_hwnd, 0, 0, 1, 1, false);
        }
    }

    pub(super) fn place_overlay(
        &self,
        visible: bool,
        toolbar: Option<&FolderToolbar>,
        area: [i32; 5],
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h, button, y] = area;
        let clipboard = visible
            .then(|| toolbar.and_then(|bar| bar.clipboard.as_ref()))
            .flatten();
        let active = clipboard.is_some();
        let readonly = toolbar.is_some_and(|bar| bar.readonly);
        let icon_btn = (h + 4).max(36);
        let clear_w = button.min(width / 4);
        let paste_w = if readonly { 0 } else { button.min(width / 4) };
        let actions_w = clear_w + if paste_w > 0 { paste_w + pad / 2 } else { 0 };

        if let Some(view) = clipboard {
            let title_text = if readonly {
                format!("{} · read-only", view.panel_title())
            } else {
                view.panel_title()
            };
            text(self.title, &title_text);
        }

        place(self.back, pad, y, icon_btn, h, active);
        place(
            self.title,
            pad + icon_btn + pad,
            y,
            (width - icon_btn - actions_w - pad * 2).max(40),
            h,
            active,
        );
        place(
            self.paste_btn,
            pad + width - actions_w,
            y,
            paste_w.max(1),
            h,
            active && !readonly,
        );
        set_enabled(self.paste_btn, !readonly);
        place(self.clear_btn, pad + width - clear_w, y, clear_w, h, active);

        let entries = clipboard.map_or(&[][..], |view| view.entries.as_slice());
        let pager_y = y + h + pad / 2;
        let has_prev = active && self.page > 0;
        let has_next = active && (self.page + 1) * CLIPBOARD_PAGE < entries.len();
        place(self.prev, pad, pager_y, button, h, has_prev);
        place(self.next, pad + button + pad, pager_y, button, h, has_next);

        let list_y = if has_prev || has_next {
            pager_y + h + pad / 2
        } else {
            y + h + pad
        };
        let remove_w = h;
        let label_w = (width - remove_w - pad / 2).max(40);
        for (slot, &(label_hwnd, remove_hwnd)) in self.rows.iter().enumerate() {
            let item = active
                .then(|| entries.get(self.page * CLIPBOARD_PAGE + slot))
                .flatten();
            let row_y = list_y + i32::try_from(slot).unwrap_or(0) * (h + pad / 2);
            if let Some(entry) = item {
                text(
                    label_hwnd,
                    &format!("{}  ·  {}", entry.name, entry.location_label),
                );
                text(
                    remove_hwnd,
                    &format!("Remove {} from clipboard", entry.name),
                );
            }
            let row_vis = item.is_some();
            place(label_hwnd, pad, row_y, label_w, h, row_vis);
            place(
                remove_hwnd,
                pad + label_w + pad / 2,
                row_y,
                remove_w,
                h,
                row_vis,
            );
        }
    }
}

impl App {
    pub(super) fn toggle_clipboard(&mut self, open: bool) {
        let has_items = self
            .toolbar
            .as_ref()
            .and_then(|bar| bar.clipboard.as_ref())
            .is_some_and(|view| !view.entries.is_empty());
        let next_open = open && self.folder.is_some() && has_items;
        self.clipboard.open = next_open;
        self.clipboard.page = 0;
        if next_open {
            self.tabs.open = false;
            self.volumes.open = false;
            self.ops.trash_open = false;
            self.list_focused = false;
        }
        self.layout();
        if next_open {
            unsafe {
                let _ = SetFocus(Some(self.clipboard.back));
            }
        } else {
            self.restore_list_focus();
        }
    }

    pub(super) fn sync_clipboard_open(&mut self) {
        let count = self
            .toolbar
            .as_ref()
            .and_then(|bar| bar.clipboard.as_ref())
            .map_or(0, |view| view.entries.len());
        if count == 0 {
            if self.clipboard.open {
                self.clipboard.open = false;
                self.clipboard.page = 0;
            }
        } else {
            let max_page = count.saturating_sub(1) / CLIPBOARD_PAGE;
            if self.clipboard.page > max_page {
                self.clipboard.page = max_page;
            }
        }
    }

    pub(super) fn clipboard_click(&mut self, id: usize) -> bool {
        match id {
            CLIPBOARD_INSPECT => self.toggle_clipboard(!self.clipboard.open),
            CLIPBOARD_BACK => self.toggle_clipboard(false),
            CLIPBOARD_PANEL_PASTE => {
                self.clipboard.open = false;
                self.send_input(Input::Paste);
                self.layout();
                self.restore_list_focus();
            }
            CLIPBOARD_PANEL_CLEAR => {
                self.clipboard.open = false;
                self.send_input(Input::ClearClipboard);
                self.layout();
                self.restore_list_focus();
            }
            CLIPBOARD_PREV => {
                self.clipboard.page = self.clipboard.page.saturating_sub(1);
                self.layout();
            }
            CLIPBOARD_NEXT => {
                let total = self
                    .toolbar
                    .as_ref()
                    .and_then(|bar| bar.clipboard.as_ref())
                    .map_or(0, |view| view.entries.len());
                if (self.clipboard.page + 1) * CLIPBOARD_PAGE < total {
                    self.clipboard.page += 1;
                    self.layout();
                }
            }
            _ if (CLIPBOARD_REMOVE..CLIPBOARD_REMOVE + CLIPBOARD_PAGE).contains(&id) => {
                let slot = id - CLIPBOARD_REMOVE;
                if let Some(path) = self
                    .toolbar
                    .as_ref()
                    .and_then(|bar| bar.clipboard.as_ref())
                    .and_then(|view| {
                        view.entries
                            .get(self.clipboard.page * CLIPBOARD_PAGE + slot)
                    })
                    .map(|entry| entry.path.clone())
                {
                    self.send_input(Input::RemoveClipboardEntry(path));
                }
            }
            _ => return false,
        }
        true
    }
}
