use std::time::Instant;

use windows::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::ClientToScreen,
    UI::{
        Controls::{EM_SETLIMITTEXT, EM_SETSEL},
        Input::KeyboardAndMouse::{GetFocus, SetFocus},
        WindowsAndMessaging::{
            BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_OWNERDRAW, ES_AUTOHSCROLL, ES_NOHIDESEL,
            WINDOW_STYLE, WS_BORDER, WS_TABSTOP,
        },
    },
};
use windows::core::{Result, w};
use zeex_core::{
    ClipboardMode, ConflictPolicy, ConflictResolution, FolderContextAction, SelectionContextAction,
    SessionAction, StorageEntryKind, TrashItemId,
};
use zeex_ui::{
    ConflictDialogView, FileViewerKind, FolderToolbar, TrashEntryView, entry_name,
    file_viewer_kind, is_undo_banner_expired, rename_selection_range,
};

use super::shell::{
    MenuEntry, confirm_destructive, pick_download_destination, pick_upload_files,
    pick_upload_folder, show_context_menu,
};
use super::transfer::{TRANSFER_PROGRESS_BAR, TransferBarState};
use super::{App, Input, bounds, control, invalidate, read, send, set_enabled, text, theme};

pub(super) const TRASH_OPEN: usize = 200;
pub(super) const TRASH_BACK: usize = 201;
pub(super) const TRASH_EMPTY: usize = 202;
pub(super) const TRASH_PREV: usize = 203;
pub(super) const TRASH_NEXT: usize = 204;
pub(super) const UNDO_BTN: usize = 205;
pub(super) const UNDO_DISMISS: usize = 206;
pub(super) const CLIPBOARD_PASTE: usize = 207;
pub(super) const CLIPBOARD_CANCEL: usize = 208;
pub(super) const TRANSFER_CANCEL: usize = 209;
pub(super) const PROMPT_INPUT: usize = 210;
pub(super) const PROMPT_OK: usize = 211;
pub(super) const PROMPT_CANCEL: usize = 212;
pub(super) const CONFLICT_OVERWRITE: usize = 213;
pub(super) const CONFLICT_SKIP: usize = 214;
pub(super) const CONFLICT_RENAME: usize = 215;
pub(super) const CONFLICT_CANCEL: usize = 216;
pub(super) const CONFLICT_APPLY_ALL: usize = 217;
pub(super) const TRASH_PLACEHOLDER: usize = 218;
pub(super) const TRASH_RESTORE: usize = 220;
pub(super) const TRASH_DELETE: usize = 230;
const TRASH_PAGE: usize = 6;

const MENU_OPEN: u32 = 1;
const MENU_COPY: u32 = 2;
const MENU_CUT: u32 = 3;
const MENU_RENAME: u32 = 4;
const MENU_DELETE: u32 = 5;
const MENU_DOWNLOAD: u32 = 6;
const MENU_EDIT_TEXT: u32 = 7;
const MENU_VIEW_IMAGE: u32 = 8;
const MENU_CREATE_FILE: u32 = 10;
const MENU_CREATE_FOLDER: u32 = 11;
const MENU_PASTE: u32 = 12;
const MENU_CANCEL_CLIPBOARD: u32 = 13;
const MENU_UPLOAD_FILES: u32 = 14;
const MENU_UPLOAD_FOLDER: u32 = 15;

pub(super) enum PromptKind {
    CreateFile,
    CreateFolder,
    Rename { from_path: String },
}

pub(super) struct UndoBanner {
    pub message: String,
    pub item_ids: Vec<TrashItemId>,
    pub shown_at: Instant,
}

impl UndoBanner {
    pub(super) fn new(message: String, item_ids: Vec<TrashItemId>, shown_at: Instant) -> Self {
        Self {
            message,
            item_ids,
            shown_at,
        }
    }

    pub(super) fn is_expired_at(&self, now: Instant) -> bool {
        let elapsed_ms = u64::try_from(now.saturating_duration_since(self.shown_at).as_millis())
            .unwrap_or(u64::MAX);
        is_undo_banner_expired(elapsed_ms)
    }
}

pub(super) fn show_undo_banner(
    slot: &mut Option<UndoBanner>,
    message: String,
    item_ids: Vec<TrashItemId>,
    now: Instant,
) {
    if item_ids.is_empty() {
        *slot = None;
    } else {
        *slot = Some(UndoBanner::new(message, item_ids, now));
    }
}

pub(super) fn expire_undo_banner(slot: &mut Option<UndoBanner>, now: Instant) -> bool {
    if slot
        .as_ref()
        .is_some_and(|banner| banner.is_expired_at(now))
    {
        *slot = None;
        true
    } else {
        false
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct TrashEmptyUiState {
    emptying: bool,
}

impl TrashEmptyUiState {
    pub(super) const fn is_emptying(self) -> bool {
        self.emptying
    }

    pub(super) const fn can_trigger_empty(self, item_count: usize) -> bool {
        !self.emptying && item_count > 0
    }

    pub(super) fn begin_empty(&mut self, item_count: usize) -> bool {
        if !self.can_trigger_empty(item_count) {
            return false;
        }
        self.emptying = true;
        true
    }

    pub(super) fn finish_empty(&mut self) -> bool {
        let was_emptying = self.emptying;
        self.emptying = false;
        was_emptying
    }

    pub(super) const fn should_fetch_on_open(self) -> bool {
        !self.emptying
    }

    pub(super) const fn accepts_list_update(self) -> bool {
        !self.emptying
    }

    pub(super) fn reset(&mut self) {
        self.emptying = false;
    }
}

pub(super) struct OpsPanel {
    pub trash_btn: HWND,
    pub trash_open: bool,
    pub trash_empty_state: TrashEmptyUiState,
    pub trash_items: Vec<TrashEntryView>,
    trash_page: usize,
    trash_back: HWND,
    trash_title: HWND,
    pub trash_empty: HWND,
    trash_placeholder: HWND,
    trash_prev: HWND,
    trash_next: HWND,
    trash_rows: Vec<(HWND, HWND, HWND)>,
    pub banner_text: HWND,
    pub transfer_bar: HWND,
    pub banner_primary: HWND,
    pub banner_secondary: HWND,
    pub undo: Option<UndoBanner>,
    pub transfer: Option<TransferBarState>,
    pub prompt: Option<PromptKind>,
    prompt_title: HWND,
    pub prompt_input: HWND,
    pub prompt_ok: HWND,
    prompt_cancel: HWND,
    pub conflict: Option<ConflictDialogView>,
    conflict_title: HWND,
    conflict_body: HWND,
    conflict_apply_all: HWND,
    pub conflict_overwrite: HWND,
    conflict_skip: HWND,
    conflict_rename: HWND,
    conflict_cancel: HWND,
}

impl OpsPanel {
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
        let label = |name| control(root, w!("STATIC"), name, 0, WINDOW_STYLE::default());
        let prompt_input = control(
            root,
            w!("EDIT"),
            w!(""),
            PROMPT_INPUT,
            WS_TABSTOP
                | WS_BORDER
                | WINDOW_STYLE(ES_AUTOHSCROLL.unsigned_abs() | ES_NOHIDESEL.unsigned_abs()),
        )?;
        send(prompt_input, EM_SETLIMITTEXT, 255, 0);
        let conflict_apply_all = control(
            root,
            w!("BUTTON"),
            w!("Apply to all"),
            CONFLICT_APPLY_ALL,
            WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX.unsigned_abs()),
        )?;
        let mut trash_rows = Vec::with_capacity(TRASH_PAGE);
        for i in 0..TRASH_PAGE {
            trash_rows.push((
                label(w!(""))?,
                button(TRASH_RESTORE + i, w!("Restore"))?,
                button(TRASH_DELETE + i, w!("×"))?,
            ));
        }
        Ok(Self {
            trash_btn: button(TRASH_OPEN, w!("Trash"))?,
            trash_open: false,
            trash_empty_state: TrashEmptyUiState::default(),
            trash_items: Vec::new(),
            trash_page: 0,
            trash_back: button(TRASH_BACK, w!("Back to files"))?,
            trash_title: label(w!("Trash"))?,
            trash_empty: button(TRASH_EMPTY, w!("Empty Trash"))?,
            trash_placeholder: control(
                root,
                w!("STATIC"),
                w!("Emptying Trash…"),
                TRASH_PLACEHOLDER,
                WINDOW_STYLE::default(),
            )?,
            trash_prev: button(TRASH_PREV, w!("Previous"))?,
            trash_next: button(TRASH_NEXT, w!("Next"))?,
            trash_rows,
            banner_text: label(w!(""))?,
            transfer_bar: control(
                root,
                w!("BUTTON"),
                w!("Transfer progress"),
                TRANSFER_PROGRESS_BAR,
                WINDOW_STYLE(BS_OWNERDRAW.unsigned_abs()),
            )?,
            banner_primary: button(UNDO_BTN, w!("Undo"))?,
            banner_secondary: button(UNDO_DISMISS, w!("Dismiss"))?,
            undo: None,
            transfer: None,
            prompt: None,
            prompt_title: label(w!(""))?,
            prompt_input,
            prompt_ok: button(PROMPT_OK, w!("Create"))?,
            prompt_cancel: button(PROMPT_CANCEL, w!("Cancel"))?,
            conflict: None,
            conflict_title: label(w!("Name conflict"))?,
            conflict_body: label(w!(""))?,
            conflict_apply_all,
            conflict_overwrite: button(CONFLICT_OVERWRITE, w!("Overwrite"))?,
            conflict_skip: button(CONFLICT_SKIP, w!("Skip"))?,
            conflict_rename: button(CONFLICT_RENAME, w!("Rename"))?,
            conflict_cancel: button(CONFLICT_CANCEL, w!("Cancel"))?,
        })
    }

    pub(super) fn reset(&mut self) {
        self.trash_open = false;
        self.trash_empty_state.reset();
        self.trash_items.clear();
        self.trash_page = 0;
        self.undo = None;
        self.transfer = None;
        self.prompt = None;
        self.conflict = None;
    }

    pub(super) fn show_undo(&mut self, message: String, item_ids: Vec<TrashItemId>, now: Instant) {
        show_undo_banner(&mut self.undo, message, item_ids, now);
    }

    pub(super) fn expire_undo_at(&mut self, now: Instant) -> bool {
        expire_undo_banner(&mut self.undo, now)
    }

    pub(super) fn overlay_active(&self) -> bool {
        self.trash_open || self.prompt.is_some() || self.conflict.is_some()
    }

    pub(super) fn banner_visible(&self, toolbar: Option<&FolderToolbar>) -> bool {
        self.transfer.is_some()
            || self.undo.is_some()
            || toolbar.is_some_and(|bar| bar.clipboard_count > 0)
    }

    pub(super) const fn banner_height(&self, h: i32, bar_h: i32, gap: i32) -> i32 {
        if self.transfer.is_some() {
            h + bar_h + gap
        } else {
            h + gap
        }
    }

    pub(super) fn place(
        &self,
        connected: bool,
        tabs_open: bool,
        toolbar: Option<&FolderToolbar>,
        inspect_btn: HWND,
        area: [i32; 6],
        place: impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h, button, overlay_top, banner_y] = area;

        let show_banner =
            connected && !tabs_open && !self.overlay_active() && self.banner_visible(toolbar);
        if show_banner {
            self.place_banner(
                toolbar,
                inspect_btn,
                pad,
                width,
                banner_y,
                h,
                button,
                &place,
            );
        } else {
            place(self.banner_text, 0, 0, 1, 1, false);
            place(self.transfer_bar, 0, 0, 1, 1, false);
            place(inspect_btn, 0, 0, 1, 1, false);
            place(self.banner_primary, 0, 0, 1, 1, false);
            place(self.banner_secondary, 0, 0, 1, 1, false);
        }

        self.place_prompt(
            connected && self.prompt.is_some(),
            pad,
            width,
            overlay_top,
            h,
            button,
            &place,
        );
        self.place_conflict(
            connected && self.conflict.is_some(),
            pad,
            width,
            overlay_top,
            h,
            button,
            &place,
        );
        self.place_trash(
            connected
                && !tabs_open
                && self.trash_open
                && self.prompt.is_none()
                && self.conflict.is_none(),
            pad,
            width,
            overlay_top,
            h,
            button,
            &place,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn place_banner(
        &self,
        toolbar: Option<&FolderToolbar>,
        inspect_btn: HWND,
        pad: i32,
        width: i32,
        y: i32,
        h: i32,
        button: i32,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let btn_w = button;
        if let Some(state) = &self.transfer {
            text(self.banner_text, &state.label);
            text(self.transfer_bar, &state.accessible_name);
            text(self.banner_primary, "Cancel");
            set_enabled(self.banner_primary, state.can_cancel);
            let bar_h = (h / 3).max(8);
            let text_w = (width - btn_w - pad).max(40);
            place(inspect_btn, 0, 0, 1, 1, false);
            place(self.banner_text, pad, y, text_w, h, true);
            place(self.transfer_bar, pad, y + h, text_w, bar_h, true);
            place(
                self.banner_primary,
                pad + width - btn_w,
                y + bar_h / 2,
                btn_w,
                h,
                true,
            );
            place(self.banner_secondary, 0, 0, 1, 1, false);
        } else if let Some(undo) = &self.undo {
            place(self.transfer_bar, 0, 0, 1, 1, false);
            let dismiss_w = (h + 4).max(36);
            text(self.banner_text, &undo.message);
            text(self.banner_primary, "Undo");
            set_enabled(self.banner_primary, true);
            text(self.banner_secondary, "Dismiss");
            place(inspect_btn, 0, 0, 1, 1, false);
            place(
                self.banner_text,
                pad,
                y,
                width - btn_w - dismiss_w - 2 * pad,
                h,
                true,
            );
            place(
                self.banner_primary,
                pad + width - btn_w - dismiss_w - pad / 2,
                y,
                btn_w,
                h,
                true,
            );
            place(
                self.banner_secondary,
                pad + width - dismiss_w,
                y,
                dismiss_w,
                h,
                true,
            );
        } else if let Some(bar) = toolbar.filter(|b| b.clipboard_count > 0) {
            place(self.transfer_bar, 0, 0, 1, 1, false);
            let summary = bar.clipboard.as_ref().map_or_else(
                || {
                    let verb = match bar.clipboard_mode {
                        Some(ClipboardMode::Cut) => "ready to move",
                        Some(ClipboardMode::Copy) | None => "copied",
                    };
                    format!("Clipboard: {} item(s) {verb}", bar.clipboard_count)
                },
                |clip| clip.summary.clone(),
            );
            let label = if bar.readonly {
                format!("{summary} · folder is read-only")
            } else {
                summary
            };
            text(self.banner_text, &label);
            text(inspect_btn, "View items");
            text(self.banner_primary, "Paste");
            set_enabled(self.banner_primary, !bar.readonly);
            text(self.banner_secondary, "Cancel clipboard");
            let gap = pad / 2;
            let inspect_w = btn_w.min(width / 5);
            let cancel_w = (btn_w * 5 / 4).min(width / 4);
            let paste_w = if bar.readonly {
                0
            } else {
                btn_w.min(width / 6)
            };
            let controls_w =
                inspect_w + gap + cancel_w + if paste_w > 0 { paste_w + gap } else { 0 };
            let text_w = (width - controls_w - pad).max(40);
            let mut cursor_x = pad + width - controls_w;
            place(self.banner_text, pad, y, text_w, h, true);
            place(inspect_btn, cursor_x, y, inspect_w, h, true);
            cursor_x += inspect_w + gap;
            if bar.readonly {
                place(self.banner_primary, 0, 0, 1, 1, false);
            } else {
                place(self.banner_primary, cursor_x, y, paste_w, h, true);
                cursor_x += paste_w + gap;
            }
            place(self.banner_secondary, cursor_x, y, cancel_w, h, true);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn place_prompt(
        &self,
        visible: bool,
        pad: i32,
        width: i32,
        y: i32,
        h: i32,
        button: i32,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let form = width.min(520);
        let left = pad + (width - form) / 2;
        place(self.prompt_title, left, y + pad, form, h, visible);
        place(self.prompt_input, left, y + pad + h, form, h, visible);
        let btn_y = y + pad * 2 + h * 2;
        place(self.prompt_ok, left, btn_y, button, h, visible);
        place(
            self.prompt_cancel,
            left + button + pad,
            btn_y,
            button,
            h,
            visible,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn place_conflict(
        &self,
        visible: bool,
        pad: i32,
        width: i32,
        y: i32,
        h: i32,
        button: i32,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let form = width.min(600);
        let left = pad + (width - form) / 2;
        place(self.conflict_title, left, y + pad, form, h, visible);
        place(self.conflict_body, left, y + pad + h, form, h * 3, visible);
        let check_y = y + pad * 2 + h * 4;
        place(self.conflict_apply_all, left, check_y, form, h, visible);
        let btn_y = check_y + h + pad;
        let bw = button.min((form - 3 * pad) / 4).max(76);
        place(self.conflict_overwrite, left, btn_y, bw, h, visible);
        place(self.conflict_skip, left + bw + pad, btn_y, bw, h, visible);
        place(
            self.conflict_rename,
            left + (bw + pad) * 2,
            btn_y,
            bw,
            h,
            visible,
        );
        place(
            self.conflict_cancel,
            left + (bw + pad) * 3,
            btn_y,
            bw,
            h,
            visible,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn place_trash(
        &self,
        visible: bool,
        pad: i32,
        width: i32,
        y: i32,
        h: i32,
        button: i32,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let icon_btn = (h + 4).max(36);
        place(self.trash_back, pad, y, icon_btn, h, visible);
        let empty_w = (button + 20).min(width / 3);
        place(
            self.trash_title,
            pad + icon_btn + pad,
            y,
            (width - icon_btn - empty_w - pad * 2).max(40),
            h,
            visible,
        );
        place(
            self.trash_empty,
            pad + width - empty_w,
            y,
            empty_w,
            h,
            visible,
        );
        let emptying = self.trash_empty_state.is_emptying();
        set_enabled(
            self.trash_empty,
            self.trash_empty_state
                .can_trigger_empty(self.trash_items.len()),
        );
        let pager_y = y + h + pad / 2;
        let has_prev = visible && !emptying && self.trash_page > 0;
        let has_next =
            visible && !emptying && (self.trash_page + 1) * TRASH_PAGE < self.trash_items.len();
        place(self.trash_prev, pad, pager_y, button, h, has_prev);
        place(
            self.trash_next,
            pad + button + pad,
            pager_y,
            button,
            h,
            has_next,
        );

        let list_y = if has_prev || has_next {
            pager_y + h + pad / 2
        } else {
            y + h + pad
        };
        place(
            self.trash_placeholder,
            pad,
            list_y,
            width,
            h,
            visible && emptying,
        );
        let del_w = h;
        let res_w = button;
        let label_w = (width - res_w - del_w - pad).max(40);
        if visible && emptying {
            text(self.trash_title, "Trash");
            text(self.trash_placeholder, "Emptying Trash…");
        } else if visible && self.trash_items.is_empty() {
            text(self.trash_title, "Trash · empty");
        } else if visible {
            text(
                self.trash_title,
                &format!("Trash ({} item(s))", self.trash_items.len()),
            );
        }
        for (slot, &(label_hwnd, restore_hwnd, delete_hwnd)) in self.trash_rows.iter().enumerate() {
            let item = (visible && !emptying)
                .then(|| self.trash_items.get(self.trash_page * TRASH_PAGE + slot))
                .flatten();
            let row_y = list_y + i32::try_from(slot).unwrap_or(0) * (h + pad / 2);
            if let Some(entry) = item {
                text(
                    label_hwnd,
                    &format!("{}  ·  {}", entry.name, entry.subtitle),
                );
                text(restore_hwnd, &format!("Restore {}", entry.name));
                text(delete_hwnd, &format!("Delete {} permanently", entry.name));
            }
            let row_vis = item.is_some();
            place(label_hwnd, pad, row_y, label_w, h, row_vis);
            place(
                restore_hwnd,
                pad + label_w + pad / 2,
                row_y,
                res_w,
                h,
                row_vis,
            );
            place(
                delete_hwnd,
                pad + label_w + pad / 2 + res_w + pad / 2,
                row_y,
                del_w,
                h,
                row_vis,
            );
        }
    }

    pub(super) fn needs_theme_erase(&self, hwnd: HWND) -> bool {
        hwnd == self.prompt_input || hwnd == self.conflict_apply_all
    }
}

impl App {
    pub(super) fn send_input(&self, input: Input) {
        if let Some(c) = &self.connection
            && c.input.try_send(input).is_err()
        {
            text(self.status, "Waiting for the phone. Try again.");
        }
    }

    pub(super) fn restore_list_focus(&mut self) {
        if self.folder.is_some()
            && !self.tabs.open
            && !self.volumes.open
            && !self.clipboard.open
            && !self.ops.overlay_active()
            && !self.editors.overlay_active()
        {
            unsafe {
                let _ = SetFocus(Some(self.list));
            }
            self.list_focused = true;
            self.sync_uia();
            self.raise_current_focus();
        }
    }

    pub(super) fn sync_selected_entry_kind(&mut self) {
        let Some(folder) = self.folder.as_ref() else {
            self.selected_entry_kind = None;
            return;
        };
        self.selected_entry_kind = self
            .toolbar
            .as_ref()
            .filter(|bar| bar.selected_paths.len() == 1)
            .and_then(|bar| bar.selected_paths.first())
            .and_then(|path| {
                folder
                    .rows
                    .iter()
                    .find(|row| row.path == *path)
                    .map(|row| {
                        let kind = if row.folder {
                            StorageEntryKind::Directory
                        } else {
                            StorageEntryKind::File
                        };
                        (path.clone(), kind)
                    })
                    .or_else(|| {
                        self.selected_entry_kind
                            .as_ref()
                            .filter(|(prev, _)| prev == path)
                            .cloned()
                    })
            });
    }

    fn resolve_entry_kind(&self, path: &str) -> StorageEntryKind {
        self.folder
            .as_ref()
            .and_then(|window| window.rows.iter().find(|row| row.path == path))
            .map(|row| {
                if row.folder {
                    StorageEntryKind::Directory
                } else {
                    StorageEntryKind::File
                }
            })
            .or_else(|| {
                self.selected_entry_kind
                    .as_ref()
                    .filter(|(prev, _)| prev == path)
                    .map(|(_, kind)| *kind)
            })
            .unwrap_or(StorageEntryKind::File)
    }

    pub(super) fn open_prompt(&mut self, kind: PromptKind) {
        let (title, initial, ok_label, selection) = match &kind {
            PromptKind::CreateFile => ("Create file", String::new(), "Create", (0, 0)),
            PromptKind::CreateFolder => ("Create folder", String::new(), "Create", (0, 0)),
            PromptKind::Rename { from_path } => {
                let current_name = entry_name(from_path).to_owned();
                let range =
                    rename_selection_range(&current_name, self.resolve_entry_kind(from_path));
                ("Rename item", current_name, "Rename", range)
            }
        };
        text(self.ops.prompt_title, title);
        text(self.ops.prompt_input, &initial);
        text(self.ops.prompt_ok, ok_label);
        self.ops.prompt = Some(kind);
        self.tabs.open = false;
        self.volumes.open = false;
        self.clipboard.open = false;
        self.list_focused = false;
        self.layout();
        unsafe {
            let _ = SetFocus(Some(self.ops.prompt_input));
        }
        send(
            self.ops.prompt_input,
            EM_SETSEL,
            selection.0,
            isize::try_from(selection.1).unwrap_or(isize::MAX),
        );
    }

    pub(super) fn submit_prompt(&mut self) {
        let Some(kind) = self.ops.prompt.take() else {
            return;
        };
        let raw = read(self.ops.prompt_input);
        let name = raw.trim();
        if name.is_empty() || name.contains('/') || name.contains('\\') {
            text(self.status, "Enter a valid name without slashes.");
            self.ops.prompt = Some(kind);
            return;
        }
        match kind {
            PromptKind::CreateFile => self.send_input(Input::CreateFile(name.to_owned())),
            PromptKind::CreateFolder => self.send_input(Input::CreateFolder(name.to_owned())),
            PromptKind::Rename { from_path } => {
                if name != entry_name(&from_path) {
                    self.send_input(Input::Rename {
                        from_path,
                        new_name: name.to_owned(),
                    });
                }
            }
        }
        self.layout();
        self.restore_list_focus();
    }

    pub(super) fn cancel_prompt(&mut self) {
        if self.ops.prompt.take().is_some() {
            self.layout();
            self.restore_list_focus();
        }
    }

    pub(super) fn show_conflict(&mut self, view: ConflictDialogView) {
        text(self.ops.conflict_title, &view.title);
        text(self.ops.conflict_body, &view.message);
        send(self.ops.conflict_apply_all, BM_SETCHECK, 0, 0);
        self.ops.conflict = Some(view);
        self.list_focused = false;
        self.layout();
        unsafe {
            let _ = SetFocus(Some(self.ops.conflict_overwrite));
        }
    }

    fn resolve_conflict_click(&mut self, policy: ConflictPolicy) {
        if self.ops.conflict.take().is_none() {
            return;
        }
        let apply_to_all = send(self.ops.conflict_apply_all, BM_GETCHECK, 0, 0) != 0;
        self.send_input(Input::ResolveConflict(ConflictResolution {
            policy,
            apply_to_all,
        }));
        self.layout();
        self.restore_list_focus();
    }

    pub(super) fn cancel_conflict_panel(&mut self) {
        if self.ops.conflict.take().is_some() {
            self.send_input(Input::CancelConflict);
            self.layout();
            self.restore_list_focus();
        }
    }

    pub(super) fn toggle_trash(&mut self, open: bool) {
        if self.folder.is_none() {
            return;
        }
        self.ops.trash_open = open;
        self.ops.trash_page = 0;
        if open {
            self.tabs.open = false;
            self.volumes.open = false;
            self.clipboard.open = false;
            self.list_focused = false;
            if self.ops.trash_empty_state.should_fetch_on_open() {
                self.send_input(Input::ListTrash);
            }
        }
        self.layout();
        if open {
            unsafe {
                let _ = SetFocus(Some(self.ops.trash_back));
            }
        } else {
            self.restore_list_focus();
        }
    }

    pub(super) fn show_trash(&mut self, items: Vec<TrashEntryView>) {
        if !self.ops.trash_empty_state.accepts_list_update() {
            return;
        }
        self.ops.trash_items = items;
        self.ops.trash_page = self
            .ops
            .trash_page
            .min(self.ops.trash_items.len().saturating_sub(1) / TRASH_PAGE);
        self.layout();
    }

    pub(super) fn finish_empty_trash(&mut self, ok: bool, message: &str) {
        let _ = self.ops.trash_empty_state.finish_empty();
        if ok {
            self.ops.trash_items.clear();
            self.ops.trash_page = 0;
        }
        text(self.status, message);
        self.layout();
    }

    pub(super) fn show_transfer_progress(&mut self, label: &str, done: u64, total: u64) {
        let prev_phase = self
            .ops
            .transfer
            .as_ref()
            .map_or(0, |existing| existing.pulse_phase_permille);
        let mut next = TransferBarState::from_local_stream(label, done, total);
        next.pulse_phase_permille = prev_phase;
        let needs_layout = self.ops.transfer.is_none();
        theme::sync_transfer_bar_chrome(next.visual());
        self.ops.transfer = Some(next);
        if needs_layout {
            self.layout();
        } else if let Some(state) = &self.ops.transfer {
            text(self.ops.banner_text, &state.label);
            text(self.ops.transfer_bar, &state.accessible_name);
            invalidate(self.ops.transfer_bar);
        }
    }

    pub(super) fn finish_transfer(&mut self, message: &str) {
        self.ops.transfer = None;
        text(self.status, message);
        self.layout();
    }

    pub(super) fn start_upload_files(&mut self) {
        if self.folder.as_ref().is_some_and(|w| w.readonly) {
            text(self.status, "Read-only folder — cannot upload here.");
            return;
        }
        if let Some(paths) = pick_upload_files(self.root) {
            self.send_input(Input::UploadPaths(paths));
        }
        self.restore_list_focus();
    }

    pub(super) fn start_upload_folder(&mut self) {
        if self.folder.as_ref().is_some_and(|w| w.readonly) {
            text(self.status, "Read-only folder — cannot upload here.");
            return;
        }
        if let Some(folder) = pick_upload_folder(self.root) {
            self.send_input(Input::UploadPaths(vec![folder]));
        }
        self.restore_list_focus();
    }

    pub(super) fn start_download_selected(&mut self) {
        let Some(toolbar) = self.toolbar.as_ref() else {
            return;
        };
        let Some(remote_path) = toolbar.selected_paths.first().cloned() else {
            return;
        };
        let is_folder = self
            .folder
            .as_ref()
            .and_then(|window| window.rows.iter().find(|row| row.path == remote_path))
            .is_some_and(|row| row.folder);
        let default_name = entry_name(&remote_path).to_owned();
        if let Some(destination) = pick_download_destination(self.root, &default_name, is_folder) {
            self.send_input(Input::DownloadEntry {
                remote_path,
                folder: is_folder,
                local_destination: destination,
            });
        }
        self.restore_list_focus();
    }

    fn build_selection_menu_entries(&self, folder: &zeex_ui::FolderWindow) -> Vec<MenuEntry> {
        let mut entries = Vec::new();
        let acts = &folder.actions.selection_actions;
        if folder.selected == 1 && acts.contains(&SelectionContextAction::Open) {
            entries.push(MenuEntry::Item {
                id: MENU_OPEN,
                label: "Open",
            });
        }
        if folder.selected == 1
            && let Some(path) = self
                .toolbar
                .as_ref()
                .and_then(|bar| bar.selected_paths.first())
        {
            match file_viewer_kind(entry_name(path)) {
                Some(FileViewerKind::Text) => entries.push(MenuEntry::Item {
                    id: MENU_EDIT_TEXT,
                    label: if acts.contains(&SelectionContextAction::ViewText) {
                        "View text"
                    } else {
                        "Edit text"
                    },
                }),
                Some(FileViewerKind::Image) => entries.push(MenuEntry::Item {
                    id: MENU_VIEW_IMAGE,
                    label: "View image",
                }),
                None => {}
            }
        }
        if acts.contains(&SelectionContextAction::Copy) {
            entries.push(MenuEntry::Item {
                id: MENU_COPY,
                label: "Copy",
            });
        }
        if acts.contains(&SelectionContextAction::Cut) {
            entries.push(MenuEntry::Item {
                id: MENU_CUT,
                label: "Cut",
            });
        }
        if folder.selected == 1 && acts.contains(&SelectionContextAction::Rename) {
            entries.push(MenuEntry::Item {
                id: MENU_RENAME,
                label: "Rename",
            });
        }
        if folder.selected == 1 {
            entries.push(MenuEntry::Item {
                id: MENU_DOWNLOAD,
                label: "Download…",
            });
        }
        if acts.contains(&SelectionContextAction::Delete) {
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::Item {
                id: MENU_DELETE,
                label: "Delete",
            });
        }
        entries
    }

    fn build_list_menu_entries(&self, on_item: bool) -> Vec<MenuEntry> {
        let Some(folder) = self.folder.as_ref() else {
            return Vec::new();
        };
        if on_item && folder.selected > 0 {
            return self.build_selection_menu_entries(folder);
        }
        let mut entries = Vec::new();
        let acts = &folder.actions.folder_actions;
        if acts.contains(&FolderContextAction::CreateFile) {
            entries.push(MenuEntry::Item {
                id: MENU_CREATE_FILE,
                label: "Create file…",
            });
        }
        if acts.contains(&FolderContextAction::CreateDirectory) {
            entries.push(MenuEntry::Item {
                id: MENU_CREATE_FOLDER,
                label: "Create folder…",
            });
        }
        if acts.contains(&FolderContextAction::Paste) {
            entries.push(MenuEntry::Item {
                id: MENU_PASTE,
                label: "Paste",
            });
        }
        if acts.contains(&FolderContextAction::CancelClipboard) {
            entries.push(MenuEntry::Item {
                id: MENU_CANCEL_CLIPBOARD,
                label: "Cancel clipboard",
            });
        }
        if !folder.readonly {
            if !entries.is_empty() {
                entries.push(MenuEntry::Separator);
            }
            entries.push(MenuEntry::Item {
                id: MENU_UPLOAD_FILES,
                label: "Upload files…",
            });
            entries.push(MenuEntry::Item {
                id: MENU_UPLOAD_FOLDER,
                label: "Upload folder…",
            });
        }
        entries
    }

    pub(super) fn show_list_context_menu(&mut self, screen_x: i32, screen_y: i32, on_item: bool) {
        let entries = self.build_list_menu_entries(on_item);
        if entries.is_empty() {
            return;
        }
        if let Some(choice) = show_context_menu(self.root, screen_x, screen_y, &entries) {
            self.dispatch_menu_choice(choice);
        }
        self.restore_list_focus();
    }

    pub(super) fn context_menu_anchor(&self) -> (i32, i32) {
        let area = bounds(self.list);
        let mut pt = POINT {
            x: (area.left + area.right) / 3,
            y: (area.top + area.bottom) / 3,
        };
        unsafe {
            let _ = ClientToScreen(self.list, &raw mut pt);
        }
        (pt.x, pt.y)
    }

    fn dispatch_menu_choice(&mut self, choice: u32) {
        match choice {
            MENU_OPEN => {
                if let Some((row, _)) = self.focused_row()
                    && row.folder
                {
                    self.submit(row.activate());
                } else if let Some(path) = self
                    .toolbar
                    .as_ref()
                    .and_then(|bar| bar.selected_paths.first())
                    .cloned()
                    && self
                        .folder
                        .as_ref()
                        .and_then(|w| w.rows.iter().find(|r| r.path == path))
                        .is_some_and(|r| r.folder)
                {
                    self.submit(SessionAction::NavigateTo { path });
                }
            }
            MENU_COPY => self.submit(SessionAction::CopySelected),
            MENU_CUT => self.submit(SessionAction::CutSelected),
            MENU_RENAME => {
                if let Some(from_path) = self
                    .toolbar
                    .as_ref()
                    .and_then(|bar| bar.selected_paths.first())
                    .cloned()
                {
                    self.open_prompt(PromptKind::Rename { from_path });
                }
            }
            MENU_DELETE => self.send_input(Input::DeleteSelected),
            MENU_DOWNLOAD => self.start_download_selected(),
            MENU_EDIT_TEXT => {
                if let Some(path) = self
                    .toolbar
                    .as_ref()
                    .and_then(|bar| bar.selected_paths.first())
                    .cloned()
                {
                    self.open_text_editor(&path);
                }
            }
            MENU_VIEW_IMAGE => {
                if let Some(path) = self
                    .toolbar
                    .as_ref()
                    .and_then(|bar| bar.selected_paths.first())
                    .cloned()
                {
                    self.open_image_viewer(&path);
                }
            }
            MENU_CREATE_FILE => self.open_prompt(PromptKind::CreateFile),
            MENU_CREATE_FOLDER => self.open_prompt(PromptKind::CreateFolder),
            MENU_PASTE => self.send_input(Input::Paste),
            MENU_CANCEL_CLIPBOARD => self.send_input(Input::ClearClipboard),
            MENU_UPLOAD_FILES => self.start_upload_files(),
            MENU_UPLOAD_FOLDER => self.start_upload_folder(),
            _ => {}
        }
    }

    pub(super) fn trigger_undo(&mut self) {
        if let Some(undo) = self.ops.undo.take() {
            self.send_input(Input::RestoreTrash(undo.item_ids));
            self.layout();
        }
    }

    pub(super) fn tick_undo_banner(&mut self, now: Instant) {
        let banner_showing_undo = self.ops.transfer.is_none();
        if !self.ops.expire_undo_at(now) {
            return;
        }
        let had_banner_focus = banner_showing_undo
            && unsafe {
                let focused = GetFocus();
                focused == self.ops.banner_primary || focused == self.ops.banner_secondary
            };
        self.layout();
        if had_banner_focus {
            self.restore_list_focus();
        }
    }

    fn handle_trash_click(&mut self, id: usize) -> bool {
        match id {
            TRASH_OPEN => self.toggle_trash(!self.ops.trash_open),
            TRASH_BACK => self.toggle_trash(false),
            TRASH_EMPTY => {
                if self
                    .ops
                    .trash_empty_state
                    .can_trigger_empty(self.ops.trash_items.len())
                    && confirm_destructive(
                        self.root,
                        "Empty Trash",
                        "Permanently delete all items in Trash? This cannot be undone.",
                    )
                    && self
                        .ops
                        .trash_empty_state
                        .begin_empty(self.ops.trash_items.len())
                {
                    self.ops.undo = None;
                    text(self.status, "Emptying Trash…");
                    self.layout();
                    self.send_input(Input::EmptyTrash);
                }
            }
            TRASH_PREV => {
                if !self.ops.trash_empty_state.is_emptying() {
                    self.ops.trash_page = self.ops.trash_page.saturating_sub(1);
                    self.layout();
                }
            }
            TRASH_NEXT => {
                if !self.ops.trash_empty_state.is_emptying()
                    && (self.ops.trash_page + 1) * TRASH_PAGE < self.ops.trash_items.len()
                {
                    self.ops.trash_page += 1;
                    self.layout();
                }
            }
            TRASH_RESTORE..TRASH_DELETE => {
                let slot = id - TRASH_RESTORE;
                if !self.ops.trash_empty_state.is_emptying()
                    && let Some(item) = self
                        .ops
                        .trash_items
                        .get(self.ops.trash_page * TRASH_PAGE + slot)
                        .cloned()
                {
                    self.send_input(Input::RestoreTrash(vec![item.id]));
                }
            }
            TRASH_DELETE.. => {
                let slot = id - TRASH_DELETE;
                if !self.ops.trash_empty_state.is_emptying()
                    && let Some(item) = self
                        .ops
                        .trash_items
                        .get(self.ops.trash_page * TRASH_PAGE + slot)
                        .cloned()
                    && confirm_destructive(
                        self.root,
                        "Delete permanently",
                        &format!(
                            "Permanently delete \"{}\"? This cannot be undone.",
                            item.name
                        ),
                    )
                {
                    self.send_input(Input::DeleteTrashPermanent(item.id));
                }
            }
            _ => return false,
        }
        true
    }

    pub(super) fn ops_click(&mut self, id: usize) -> bool {
        if self.handle_trash_click(id) {
            return true;
        }
        match id {
            UNDO_BTN => {
                if self.ops.transfer.is_some() {
                    self.trigger_transfer_cancel();
                } else if self.ops.undo.is_some() {
                    self.trigger_undo();
                } else {
                    self.send_input(Input::Paste);
                }
            }
            UNDO_DISMISS => {
                if self.ops.undo.is_some() {
                    self.ops.undo = None;
                    self.layout();
                } else {
                    self.send_input(Input::ClearClipboard);
                }
            }
            CLIPBOARD_PASTE => self.send_input(Input::Paste),
            CLIPBOARD_CANCEL => self.send_input(Input::ClearClipboard),
            TRANSFER_CANCEL => self.trigger_transfer_cancel(),
            PROMPT_OK => self.submit_prompt(),
            PROMPT_CANCEL => self.cancel_prompt(),
            CONFLICT_OVERWRITE => self.resolve_conflict_click(ConflictPolicy::Overwrite),
            CONFLICT_SKIP => self.resolve_conflict_click(ConflictPolicy::Skip),
            CONFLICT_RENAME => self.resolve_conflict_click(ConflictPolicy::Rename),
            CONFLICT_CANCEL => self.cancel_conflict_panel(),
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use zeex_core::TrashItemId;
    use zeex_ui::UNDO_BANNER_TIMEOUT_MS;

    use super::{TrashEmptyUiState, UndoBanner, expire_undo_banner, show_undo_banner};

    fn trash_id(raw: &str) -> Result<TrashItemId, zeex_core::ZeexError> {
        TrashItemId::new(raw)
    }

    #[test]
    fn undo_banner_expires_at_five_second_boundary_and_clears_item_ids()
    -> Result<(), zeex_core::ZeexError> {
        let start = Instant::now();
        let mut slot: Option<UndoBanner> = None;
        show_undo_banner(
            &mut slot,
            "Moved \"a.txt\" to Trash".into(),
            vec![trash_id("item-1")?],
            start,
        );

        assert!(!expire_undo_banner(&mut slot, start));
        assert!(!expire_undo_banner(
            &mut slot,
            start + Duration::from_millis(UNDO_BANNER_TIMEOUT_MS - 1),
        ));
        assert!(slot.is_some());

        assert!(expire_undo_banner(
            &mut slot,
            start + Duration::from_millis(UNDO_BANNER_TIMEOUT_MS),
        ));
        assert!(slot.is_none());
        assert!(!expire_undo_banner(
            &mut slot,
            start + Duration::from_millis(UNDO_BANNER_TIMEOUT_MS + 1_000),
        ));
        Ok(())
    }

    #[test]
    fn consecutive_undo_banner_updates_reset_deadline_and_manual_clear_prevents_expiry()
    -> Result<(), zeex_core::ZeexError> {
        let start = Instant::now();
        let mut slot: Option<UndoBanner> = None;
        show_undo_banner(
            &mut slot,
            "Moved \"first.txt\" to Trash".into(),
            vec![trash_id("item-1")?],
            start,
        );

        let second_start = start + Duration::from_millis(3_000);
        show_undo_banner(
            &mut slot,
            "Moved 2 items to Trash".into(),
            vec![trash_id("item-2")?, trash_id("item-3")?],
            second_start,
        );

        assert!(!expire_undo_banner(
            &mut slot,
            start + Duration::from_millis(UNDO_BANNER_TIMEOUT_MS),
        ));
        assert!(!expire_undo_banner(
            &mut slot,
            second_start + Duration::from_millis(UNDO_BANNER_TIMEOUT_MS - 1),
        ));
        let active = slot
            .as_ref()
            .ok_or_else(|| zeex_core::ZeexError::Internal {
                detail: "expected active undo banner".into(),
            })?;
        assert_eq!(active.message, "Moved 2 items to Trash");
        assert_eq!(active.item_ids.len(), 2);

        let taken = slot.take();
        assert!(taken.is_some());
        assert!(!expire_undo_banner(
            &mut slot,
            second_start + Duration::from_millis(UNDO_BANNER_TIMEOUT_MS),
        ));

        show_undo_banner(&mut slot, "Empty".into(), Vec::new(), second_start);
        assert!(slot.is_none());
        Ok(())
    }

    #[test]
    fn trash_empty_ui_state_blocks_duplicates_preserves_reopen_and_recovers_on_error() {
        let mut state = TrashEmptyUiState::default();
        assert!(!state.is_emptying());
        assert!(!state.can_trigger_empty(0));
        assert!(!state.begin_empty(0));
        assert!(state.should_fetch_on_open());
        assert!(state.accepts_list_update());

        assert!(state.can_trigger_empty(12));
        assert!(state.begin_empty(12));
        assert!(state.is_emptying());
        assert!(!state.can_trigger_empty(12));
        assert!(!state.begin_empty(12));
        assert!(!state.should_fetch_on_open());
        assert!(!state.accepts_list_update());

        assert!(state.finish_empty());
        assert!(!state.is_emptying());
        assert!(state.should_fetch_on_open());
        assert!(state.accepts_list_update());
        assert!(state.can_trigger_empty(3));

        assert!(state.begin_empty(3));
        state.reset();
        assert!(!state.is_emptying());
        assert!(state.should_fetch_on_open());
    }
}
