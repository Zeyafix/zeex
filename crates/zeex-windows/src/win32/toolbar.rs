use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::WINDOW_STYLE};
use windows::core::{Result, w};
use zeex_core::SessionAction;
use zeex_ui::{ActionIcon, FolderToolbar, FolderWindow, ToolbarActionId};

use super::operations::PromptKind;
use super::{App, Input, control, create_owner_button, invalidate, text};

pub(super) const TOOLBAR_PRIMARY: usize = 540;
pub(super) const MAX_TOOLBAR_SLOTS: usize = 10;
pub(super) const TOOLBAR_DANGER: usize = 550;
pub(super) const TOOLBAR_DIVIDER: usize = 552;
pub(super) const MAX_TOOLBAR_DIVIDERS: usize = 4;
const STATIC_OWNERDRAW_STYLE: u32 = 0x000D;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ToolbarSlot {
    pub(super) action: ToolbarActionId,
    pub(super) icon: ActionIcon,
    pub(super) group_index: usize,
}

pub(super) struct ToolbarBar {
    primary_buttons: Vec<HWND>,
    danger_button: HWND,
    dividers: Vec<HWND>,
    slots: Vec<ToolbarSlot>,
    danger_slot: Option<(ToolbarActionId, ActionIcon)>,
}

impl ToolbarBar {
    pub(super) fn new(root: HWND) -> Result<Self> {
        let mut primary_buttons = Vec::with_capacity(MAX_TOOLBAR_SLOTS);
        for idx in 0..MAX_TOOLBAR_SLOTS {
            primary_buttons.push(create_owner_button(root, w!(""), TOOLBAR_PRIMARY + idx)?);
        }
        let danger_button = create_owner_button(root, w!("Delete"), TOOLBAR_DANGER)?;
        let mut dividers = Vec::with_capacity(MAX_TOOLBAR_DIVIDERS);
        for idx in 0..MAX_TOOLBAR_DIVIDERS {
            dividers.push(control(
                root,
                w!("STATIC"),
                w!(""),
                TOOLBAR_DIVIDER + idx,
                WINDOW_STYLE(STATIC_OWNERDRAW_STYLE),
            )?);
        }
        Ok(Self {
            primary_buttons,
            danger_button,
            dividers,
            slots: Vec::new(),
            danger_slot: None,
        })
    }

    pub(super) fn reset(&mut self) {
        self.slots.clear();
        self.danger_slot = None;
        for &btn in &self.primary_buttons {
            text(btn, "");
        }
        text(self.danger_button, "Delete");
    }

    pub(super) fn sync(&mut self, toolbar: Option<&FolderToolbar>) -> bool {
        let mut next_slots = Vec::new();
        let mut next_labels = Vec::new();
        if let Some(bar) = toolbar {
            for (group_index, group) in bar.primary_groups.iter().enumerate() {
                for control in &group.controls {
                    if next_slots.len() >= MAX_TOOLBAR_SLOTS {
                        break;
                    }
                    next_slots.push(ToolbarSlot {
                        action: control.id,
                        icon: control.icon,
                        group_index,
                    });
                    next_labels.push(control.label.as_str());
                }
            }
        }
        let next_danger = toolbar
            .and_then(|bar| bar.danger.as_ref())
            .map(|item| (item.id, item.icon, item.label.as_str()));
        let next_danger_key = next_danger.map(|(id, icon, _)| (id, icon));
        let changed = self.slots != next_slots || self.danger_slot != next_danger_key;
        self.slots = next_slots;
        self.danger_slot = next_danger_key;

        for (idx, &btn) in self.primary_buttons.iter().enumerate() {
            let label = next_labels.get(idx).copied().unwrap_or("");
            text(btn, label);
        }
        if let Some((_, _, label)) = next_danger {
            text(self.danger_button, label);
        } else {
            text(self.danger_button, "Delete");
        }
        if changed {
            self.invalidate_all();
        }
        changed
    }

    pub(super) fn invalidate_all(&self) {
        for &btn in &self.primary_buttons {
            invalidate(btn);
        }
        invalidate(self.danger_button);
        for &div in &self.dividers {
            invalidate(div);
        }
    }

    pub(super) fn icon_slots(&self) -> (Vec<ActionIcon>, Option<ActionIcon>) {
        (
            self.slots.iter().map(|slot| slot.icon).collect(),
            self.danger_slot.map(|(_, icon)| icon),
        )
    }

    pub(super) fn hide_all(
        &self,
        trash_btn: HWND,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        for &btn in &self.primary_buttons {
            place(btn, 0, 0, 1, 1, false);
        }
        place(self.danger_button, 0, 0, 1, 1, false);
        place(trash_btn, 0, 0, 1, 1, false);
        for &div in &self.dividers {
            place(div, 0, 0, 1, 1, false);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn place(
        &self,
        visible: bool,
        area: [i32; 4],
        y: i32,
        icon_btn: i32,
        div_w: i32,
        min_inline_status: i32,
        trash_btn: HWND,
        status: HWND,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) -> i32 {
        let [pad, width, h, _button] = area;
        if !visible {
            self.hide_all(trash_btn, place);
            return y;
        }
        let in_group_gap = (pad / 4).max(2);
        let right_x = pad + width - icon_btn;
        let show_danger = self.danger_slot.is_some();
        place(self.danger_button, right_x, y, icon_btn, h, show_danger);
        place(trash_btn, right_x, y, icon_btn, h, !show_danger);

        let right_div_x = right_x - div_w;
        let mut div_used = 0_usize;
        let mut cursor_x = pad;
        let mut prev_group: Option<usize> = None;

        for (idx, &btn) in self.primary_buttons.iter().enumerate() {
            let Some(slot) = self.slots.get(idx) else {
                place(btn, 0, 0, 1, 1, false);
                continue;
            };
            if let Some(prev) = prev_group {
                if prev == slot.group_index {
                    cursor_x += in_group_gap;
                } else {
                    if let Some(&div_hwnd) = self.dividers.get(div_used) {
                        let fits_div = cursor_x + div_w + icon_btn <= right_div_x;
                        place(div_hwnd, cursor_x, y, div_w, h, fits_div);
                        div_used += 1;
                    }
                    cursor_x += div_w;
                }
            }
            let fits = cursor_x + icon_btn <= right_div_x;
            place(btn, cursor_x, y, icon_btn, h, fits);
            if fits {
                cursor_x += icon_btn;
            }
            prev_group = Some(slot.group_index);
        }

        if let Some(&right_div) = self.dividers.get(div_used) {
            place(right_div, right_div_x, y, div_w, h, right_div_x >= cursor_x);
            div_used += 1;
        }
        for &unused_div in self.dividers.get(div_used..).unwrap_or_default() {
            place(unused_div, 0, 0, 1, 1, false);
        }

        let status_left = if self.slots.is_empty() {
            pad
        } else {
            cursor_x + pad
        };
        let inline_w = right_div_x - status_left - pad / 2;
        if inline_w >= min_inline_status {
            let text_offset = (h / 5).max(4);
            place(
                status,
                status_left,
                y + text_offset,
                inline_w,
                (h - text_offset).max(16),
                true,
            );
            y + h + pad / 2
        } else {
            let status_y = y + h + pad / 4;
            place(status, pad, status_y, width, h, true);
            status_y + h + pad / 4
        }
    }
}

impl App {
    pub(super) fn toolbar_click(&mut self, id: usize) -> bool {
        let action = if id == TOOLBAR_DANGER {
            self.toolbar_bar.danger_slot.map(|(act, _)| act)
        } else if (TOOLBAR_PRIMARY..TOOLBAR_PRIMARY + MAX_TOOLBAR_SLOTS).contains(&id) {
            self.toolbar_bar
                .slots
                .get(id - TOOLBAR_PRIMARY)
                .map(|slot| slot.action)
        } else {
            return false;
        };
        let Some(action) = action else {
            return true;
        };
        self.dispatch_toolbar_action(action);
        true
    }

    fn dispatch_toolbar_action(&mut self, action: ToolbarActionId) {
        match action {
            ToolbarActionId::CreateFile => self.open_prompt(PromptKind::CreateFile),
            ToolbarActionId::CreateFolder => self.open_prompt(PromptKind::CreateFolder),
            ToolbarActionId::Paste => {
                self.send_input(Input::Paste);
                self.restore_list_focus();
            }
            ToolbarActionId::CancelClipboard => {
                self.send_input(Input::ClearClipboard);
                self.restore_list_focus();
            }
            ToolbarActionId::Copy => {
                self.submit(SessionAction::CopySelected);
                self.restore_list_focus();
            }
            ToolbarActionId::Cut => {
                self.submit(SessionAction::CutSelected);
                self.restore_list_focus();
            }
            ToolbarActionId::Rename => {
                if let Some(from_path) = self
                    .toolbar
                    .as_ref()
                    .and_then(|bar| bar.selected_paths.first())
                    .cloned()
                {
                    self.open_prompt(PromptKind::Rename { from_path });
                }
            }
            ToolbarActionId::Delete => {
                self.send_input(Input::DeleteSelected);
                self.restore_list_focus();
            }
            ToolbarActionId::SelectAll => {
                self.submit(FolderWindow::select_all());
                self.restore_list_focus();
            }
            ToolbarActionId::ClearSelection => {
                self.submit(FolderWindow::clear_selection());
                self.restore_list_focus();
            }
            ToolbarActionId::OpenTrash => self.toggle_trash(!self.ops.trash_open),
            ToolbarActionId::EditText | ToolbarActionId::ViewText => {
                if let Some(path) = self
                    .toolbar
                    .as_ref()
                    .and_then(|bar| bar.selected_paths.first())
                    .cloned()
                {
                    self.open_text_editor(&path);
                }
            }
            ToolbarActionId::EditImage => {
                if let Some(path) = self
                    .toolbar
                    .as_ref()
                    .and_then(|bar| bar.selected_paths.first())
                    .cloned()
                {
                    self.open_image_viewer(&path);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use zeex_ui::ToolbarGroupKind;

    use super::*;

    fn fake_hwnd(id: usize) -> HWND {
        HWND(std::ptr::without_provenance_mut(id))
    }

    fn fake_bar() -> ToolbarBar {
        ToolbarBar {
            primary_buttons: (0..MAX_TOOLBAR_SLOTS).map(|i| fake_hwnd(100 + i)).collect(),
            danger_button: fake_hwnd(200),
            dividers: (0..MAX_TOOLBAR_DIVIDERS)
                .map(|i| fake_hwnd(300 + i))
                .collect(),
            slots: vec![
                ToolbarSlot {
                    action: ToolbarActionId::Copy,
                    icon: ActionIcon::Copy,
                    group_index: 0,
                },
                ToolbarSlot {
                    action: ToolbarActionId::Cut,
                    icon: ActionIcon::Scissors,
                    group_index: 0,
                },
                ToolbarSlot {
                    action: ToolbarActionId::SelectAll,
                    icon: ActionIcon::SelectAll,
                    group_index: 1,
                },
                ToolbarSlot {
                    action: ToolbarActionId::ClearSelection,
                    icon: ActionIcon::Clear,
                    group_index: 1,
                },
            ],
            danger_slot: Some((ToolbarActionId::Delete, ActionIcon::Trash)),
        }
    }

    #[test]
    fn toolbar_places_group_dividers_isolated_danger_and_wraps_status_when_narrow() {
        let bar = fake_bar();
        let trash = fake_hwnd(400);
        let status = fake_hwnd(401);
        let wide_rects = RefCell::new(BTreeMap::new());
        let wide_next_y = bar.place(
            true,
            [16, 808, 36, 124],
            68,
            40,
            12,
            200,
            trash,
            status,
            &|hwnd, x, y, w, h, vis| {
                wide_rects
                    .borrow_mut()
                    .insert(hwnd.0 as isize, (x, y, w, h, vis));
            },
        );
        let wide = wide_rects.into_inner();
        assert_eq!(wide_next_y, 68 + 36 + 8);
        assert_eq!(
            wide.get(&(bar.danger_button.0 as isize)).map(|r| r.4),
            Some(true)
        );
        assert_eq!(wide.get(&(trash.0 as isize)).map(|r| r.4), Some(false));
        assert_eq!(
            wide.get(&(status.0 as isize))
                .map(|r| (r.1 >= 68 && r.1 < 68 + 36, r.4)),
            Some((true, true))
        );
        assert_eq!(
            bar.dividers
                .first()
                .and_then(|d| wide.get(&(d.0 as isize)))
                .map(|r| r.4),
            Some(true)
        );
        assert_eq!(
            bar.dividers
                .get(1)
                .and_then(|d| wide.get(&(d.0 as isize)))
                .map(|r| r.4),
            Some(true)
        );

        let narrow_rects = RefCell::new(BTreeMap::new());
        let narrow_next_y = bar.place(
            true,
            [16, 420, 36, 90],
            68,
            40,
            12,
            200,
            trash,
            status,
            &|hwnd, x, y, w, h, vis| {
                narrow_rects
                    .borrow_mut()
                    .insert(hwnd.0 as isize, (x, y, w, h, vis));
            },
        );
        let narrow = narrow_rects.into_inner();
        assert!(narrow_next_y > 68 + 36 + 8);
        assert!(
            narrow
                .get(&(status.0 as isize))
                .is_some_and(|r| r.1 > 68 && r.4)
        );
        assert_eq!(ToolbarGroupKind::Selection.label(), "Selection");
    }
}
