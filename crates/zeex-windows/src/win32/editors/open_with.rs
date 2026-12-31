use std::path::Path;

use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::BS_OWNERDRAW};
use windows::core::{Result, w};
use zeex_ui::{
    FileOpenAssociation, FileOpenPreferences, SavedFileHandler, WINDOWS_DEFAULT_HANDLER_ID,
    WINDOWS_DEFAULT_HANDLER_LABEL, file_type_key,
};

use super::super::app_icons::{AppIconKey, extension_icon_key};
use super::super::theme::{OpenWithChromeIcons, sync_open_with_icons};
use super::super::{App, Input, control, invalidate, shell, text};
use super::{
    editor_button, editor_header_label, editor_label, focus_control, scale_dpi,
    scaled_control_height, scaled_line_height,
};
use crate::file_open_store::{load_file_open_prefs, save_file_open_prefs, stage_temp_open_path};

pub(in crate::win32) const OPEN_WITH_CANCEL: usize = 600;
const OPEN_WITH_HEADING: usize = 601;
const OPEN_WITH_NOTE: usize = 602;
pub(in crate::win32) const OPEN_WITH_ZEEX_ONCE: usize = 603;
pub(in crate::win32) const OPEN_WITH_ZEEX_ALWAYS: usize = 604;
pub(in crate::win32) const OPEN_WITH_EXTERNAL_ONCE: usize = 605;
pub(in crate::win32) const OPEN_WITH_EXTERNAL_ALWAYS: usize = 606;

pub(in crate::win32) const ASSOC_BACK: usize = 610;
const ASSOC_HEADING: usize = 611;
pub(in crate::win32) const ASSOC_RESET_ALL: usize = 612;
const ASSOC_EMPTY: usize = 613;
const ASSOC_PREV: usize = 614;
const ASSOC_NEXT: usize = 615;
pub(in crate::win32) const ASSOC_LABEL_BASE: usize = 620;
pub(in crate::win32) const ASSOC_CHANGE_BASE: usize = 630;
pub(in crate::win32) const ASSOC_RESET_BASE: usize = 640;
pub(in crate::win32) const ASSOC_PAGE: usize = 6;

struct PendingOpen {
    path: String,
    name: String,
    type_key: String,
}

pub(super) struct OpenWithState {
    prefs: FileOpenPreferences,
    pending: Option<PendingOpen>,
    managing: bool,
    page: usize,
    cancel: HWND,
    heading: HWND,
    note: HWND,
    zeex_once: HWND,
    zeex_always: HWND,
    external_once: HWND,
    external_always: HWND,
    assoc_back: HWND,
    assoc_heading: HWND,
    assoc_reset_all: HWND,
    assoc_empty: HWND,
    assoc_prev: HWND,
    assoc_next: HWND,
    assoc_rows: Vec<(HWND, HWND, HWND)>,
}

impl OpenWithState {
    pub(super) fn new(root: HWND) -> Result<Self> {
        let mut assoc_rows = Vec::with_capacity(ASSOC_PAGE);
        for i in 0..ASSOC_PAGE {
            assoc_rows.push((
                control(
                    root,
                    w!("BUTTON"),
                    w!(""),
                    ASSOC_LABEL_BASE + i,
                    windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                        BS_OWNERDRAW.unsigned_abs(),
                    ),
                )?,
                editor_button(root, ASSOC_CHANGE_BASE + i, w!("Change"))?,
                editor_button(root, ASSOC_RESET_BASE + i, w!("Reset"))?,
            ));
        }
        Ok(Self {
            prefs: load_file_open_prefs(),
            pending: None,
            managing: false,
            page: 0,
            cancel: editor_button(root, OPEN_WITH_CANCEL, w!("Back"))?,
            heading: editor_header_label(root, OPEN_WITH_HEADING, w!("Open file"))?,
            note: editor_label(
                root,
                OPEN_WITH_NOTE,
                w!(
                    "Choose how to open this file type. Opening in an external Windows app uses a temporary local copy; edits made there are not automatically synced back to the phone."
                ),
            )?,
            zeex_once: editor_button(
                root,
                OPEN_WITH_ZEEX_ONCE,
                w!("Open in ZeEx Text Editor (just once)"),
            )?,
            zeex_always: editor_button(
                root,
                OPEN_WITH_ZEEX_ALWAYS,
                w!("Always use ZeEx Text Editor"),
            )?,
            external_once: editor_button(
                root,
                OPEN_WITH_EXTERNAL_ONCE,
                w!("Open in Windows app… (just once)"),
            )?,
            external_always: editor_button(
                root,
                OPEN_WITH_EXTERNAL_ALWAYS,
                w!("Always use Windows default app"),
            )?,
            assoc_back: editor_button(root, ASSOC_BACK, w!("Back"))?,
            assoc_heading: editor_header_label(root, ASSOC_HEADING, w!("Files & associations"))?,
            assoc_reset_all: editor_button(root, ASSOC_RESET_ALL, w!("Reset all"))?,
            assoc_empty: editor_label(
                root,
                ASSOC_EMPTY,
                w!(
                    "No remembered file-open defaults yet. Open an unsupported file type and choose Always to save a default."
                ),
            )?,
            assoc_prev: editor_button(root, ASSOC_PREV, w!("Previous"))?,
            assoc_next: editor_button(root, ASSOC_NEXT, w!("Next"))?,
            assoc_rows,
        })
    }

    pub(super) const fn is_chooser_open(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) const fn is_managing(&self) -> bool {
        self.managing
    }

    pub(super) const fn is_open(&self) -> bool {
        self.pending.is_some() || self.managing
    }

    pub(super) fn associations_count(&self) -> usize {
        self.prefs.len()
    }

    pub(super) fn saved_handler_for(&self, file_name: &str) -> Option<SavedFileHandler> {
        self.prefs.get_for_file(file_name).cloned()
    }

    pub(super) fn pending_name(&self) -> Option<&str> {
        self.pending.as_ref().map(|item| item.name.as_str())
    }

    pub(super) fn visible_associations(&self) -> Vec<FileOpenAssociation> {
        let items = self.prefs.list();
        let start = self.page * ASSOC_PAGE;
        items.into_iter().skip(start).take(ASSOC_PAGE).collect()
    }

    pub(super) fn invalidate_icon_controls(&self) {
        for hwnd in [
            self.zeex_once,
            self.zeex_always,
            self.external_once,
            self.external_always,
        ] {
            invalidate(hwnd);
        }
        for &(label_hwnd, _, _) in &self.assoc_rows {
            invalidate(label_hwnd);
        }
    }

    pub(super) fn update_external_button_labels(&self, friendly_app: Option<&str>) {
        let Some(pending) = &self.pending else {
            return;
        };
        let type_key = &pending.type_key;
        if let Some(app_name) = friendly_app {
            text(
                self.external_once,
                &format!("Open in {app_name}… (just once)"),
            );
            text(
                self.external_always,
                &format!("Always open {type_key} in {app_name}"),
            );
        } else {
            text(self.external_once, "Open in Windows app… (just once)");
            text(
                self.external_always,
                &format!("Always open {type_key} in Windows default app"),
            );
        }
    }

    pub(super) fn reset_connected(&mut self) {
        self.pending = None;
    }

    pub(super) fn close_chooser(&mut self) -> bool {
        self.pending.take().is_some()
    }

    pub(super) fn close_manager(&mut self) -> bool {
        let was = self.managing;
        self.managing = false;
        was
    }

    pub(super) fn open_chooser(&mut self, path: &str, name: &str) -> HWND {
        let type_key = file_type_key(name);
        text(self.heading, &format!("Open \"{name}\" ({type_key})"));
        text(
            self.zeex_always,
            &format!("Always open {type_key} in ZeEx Text Editor"),
        );
        text(
            self.external_always,
            &format!("Always open {type_key} in Windows default app"),
        );
        self.managing = false;
        self.pending = Some(PendingOpen {
            path: path.to_owned(),
            name: name.to_owned(),
            type_key,
        });
        self.zeex_once
    }

    pub(super) fn open_manager(&mut self) -> HWND {
        self.pending = None;
        self.managing = true;
        self.page = 0;
        self.sync_manager_copy();
        self.assoc_back
    }

    fn sync_manager_copy(&mut self) {
        let items = self.prefs.list();
        let max_page = items.len().saturating_sub(1) / ASSOC_PAGE;
        self.page = self.page.min(max_page);
        let heading = if items.is_empty() {
            "Files & associations".to_owned()
        } else {
            format!("Files & associations ({})", items.len())
        };
        text(self.assoc_heading, &heading);
        for (slot, &(label_hwnd, change_hwnd, reset_hwnd)) in self.assoc_rows.iter().enumerate() {
            let idx = self.page * ASSOC_PAGE + slot;
            if let Some(item) = items.get(idx) {
                let handler_name = item.handler.display_label();
                text(label_hwnd, &format!("{}  ·  {handler_name}", item.type_key));
                let switch_label = match item.handler {
                    SavedFileHandler::ZeexTextEditor => "Use Windows app",
                    SavedFileHandler::ExternalApp { .. } => "Use ZeEx editor",
                };
                text(change_hwnd, switch_label);
                text(reset_hwnd, &format!("Reset {}", item.type_key));
            } else {
                text(label_hwnd, "");
                text(change_hwnd, "");
                text(reset_hwnd, "");
            }
        }
    }

    pub(super) fn place(
        &self,
        area: [i32; 4],
        dpi: u16,
        font_scale_pct: u16,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        self.place_chooser(area, dpi, font_scale_pct, place);
        self.place_manager(area, dpi, font_scale_pct, place);
    }

    fn place_chooser(
        &self,
        area: [i32; 4],
        dpi: u16,
        font_scale_pct: u16,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, _h, _button] = area;
        let visible = self.pending.is_some();
        let btn_h = scaled_control_height(dpi, font_scale_pct);
        let line_h = scaled_line_height(dpi, font_scale_pct);
        let icon_btn = (btn_h + scale_dpi(4, dpi)).max(scale_dpi(36, dpi));
        let form = width.min(scale_dpi(560, dpi)).max(240.min(width));
        let left = pad + (width - form) / 2;

        place(self.cancel, pad, pad, icon_btn, btn_h, visible);
        place(
            self.heading,
            pad + icon_btn + pad,
            pad,
            (width - icon_btn - pad).max(60),
            btn_h,
            visible,
        );
        let note_y = pad + btn_h + pad;
        let note_h = (line_h * 3 + scale_dpi(8, dpi)).max(btn_h * 2);
        place(self.note, left, note_y, form, note_h, visible);

        let mut y = note_y + note_h + pad;
        for hwnd in [
            self.zeex_once,
            self.zeex_always,
            self.external_once,
            self.external_always,
        ] {
            place(hwnd, left, y, form, btn_h, visible);
            y += btn_h + pad / 2;
        }
    }

    fn place_manager(
        &self,
        area: [i32; 4],
        dpi: u16,
        font_scale_pct: u16,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, _h, button] = area;
        let visible = self.managing;
        let items = self.prefs.list();
        let btn_h = scaled_control_height(dpi, font_scale_pct);
        let line_h = scaled_line_height(dpi, font_scale_pct);
        let icon_btn = (btn_h + scale_dpi(4, dpi)).max(scale_dpi(36, dpi));
        let reset_all_w = button.max(scale_dpi(110, dpi));

        place(self.assoc_back, pad, pad, icon_btn, btn_h, visible);
        place(
            self.assoc_heading,
            pad + icon_btn + pad,
            pad,
            (width - icon_btn - reset_all_w - pad * 2).max(60),
            btn_h,
            visible,
        );
        place(
            self.assoc_reset_all,
            pad + width - reset_all_w,
            pad,
            reset_all_w,
            btn_h,
            visible && !items.is_empty(),
        );

        let content_top = pad + btn_h + pad;
        place(
            self.assoc_empty,
            pad,
            content_top,
            width,
            (line_h * 3).max(btn_h * 2),
            visible && items.is_empty(),
        );

        let action_w = scale_dpi(148, dpi).min((width - pad * 3) / 3).max(88);
        let reset_w = scale_dpi(116, dpi).min((width - pad * 3) / 4).max(76);
        let label_w = (width - action_w - reset_w - pad * 2).max(80);
        for (slot, &(label_hwnd, change_hwnd, reset_hwnd)) in self.assoc_rows.iter().enumerate() {
            let idx = self.page * ASSOC_PAGE + slot;
            let row_visible = visible && idx < items.len();
            let y = content_top + i32::try_from(slot).unwrap_or(0) * (btn_h + pad / 2);
            place(label_hwnd, pad, y, label_w, btn_h, row_visible);
            place(
                change_hwnd,
                pad + label_w + pad,
                y,
                action_w,
                btn_h,
                row_visible,
            );
            place(
                reset_hwnd,
                pad + label_w + pad + action_w + pad,
                y,
                reset_w,
                btn_h,
                row_visible,
            );
        }

        let pager_y =
            content_top + i32::try_from(ASSOC_PAGE).unwrap_or(6) * (btn_h + pad / 2) + pad / 2;
        let show_prev = visible && self.page > 0;
        let show_next = visible && (self.page + 1) * ASSOC_PAGE < items.len();
        place(self.assoc_prev, pad, pager_y, button, btn_h, show_prev);
        place(
            self.assoc_next,
            pad + button + pad,
            pager_y,
            button,
            btn_h,
            show_next,
        );
    }
}

impl App {
    pub(super) fn open_unknown_file(&mut self, path: &str, name: &str) {
        match self.editors.open_with.saved_handler_for(name) {
            Some(SavedFileHandler::ZeexTextEditor) => self.open_text_editor(path),
            Some(SavedFileHandler::ExternalApp { .. }) => {
                self.start_external_file_open(path, name, false);
            }
            None => {
                self.editors.settings.set_open(false);
                self.tabs.open = false;
                self.volumes.open = false;
                self.ops.trash_open = false;
                self.clipboard.open = false;
                self.list_focused = false;
                let focus = self.editors.open_with.open_chooser(path, name);
                self.sync_open_with_icons();
                self.layout();
                focus_control(focus);
            }
        }
    }

    pub(super) fn open_associations_manager(&mut self) {
        let focus = self.editors.open_with.open_manager();
        self.sync_open_with_icons();
        self.layout();
        focus_control(focus);
    }

    pub(in crate::win32) fn sync_open_with_icons(&mut self) {
        self.handler_icons.request(AppIconKey::ZeexApp);
        let zeex = self.handler_icons.get(&AppIconKey::ZeexApp).cloned();
        let ext_key = self
            .editors
            .open_with
            .pending_name()
            .and_then(extension_icon_key);
        let (external, friendly) = if let Some(key) = ext_key {
            self.handler_icons.request(key.clone());
            (
                self.handler_icons.get(&key).cloned(),
                self.handler_icons.friendly_name(&key).map(str::to_owned),
            )
        } else {
            (None, None)
        };
        self.editors
            .open_with
            .update_external_button_labels(friendly.as_deref());

        let visible_assoc = self.editors.open_with.visible_associations();
        let mut assoc = Vec::with_capacity(ASSOC_PAGE);
        for item in visible_assoc {
            let icon = match item.handler {
                SavedFileHandler::ZeexTextEditor => zeex.clone(),
                SavedFileHandler::ExternalApp { .. } => {
                    if item.type_key.starts_with('.') {
                        let key = AppIconKey::ShellExtension(item.type_key.clone());
                        self.handler_icons.request(key.clone());
                        self.handler_icons.get(&key).cloned()
                    } else {
                        None
                    }
                }
            };
            assoc.push(icon);
        }
        sync_open_with_icons(OpenWithChromeIcons {
            zeex,
            external,
            assoc,
        });
        self.editors.open_with.invalidate_icon_controls();
    }

    fn persist_and_refresh_associations(&mut self, sync_manager: bool) {
        save_file_open_prefs(&self.editors.open_with.prefs);
        if sync_manager {
            self.editors.open_with.sync_manager_copy();
        }
        self.refresh_settings_copy();
        self.sync_open_with_icons();
        invalidate(self.list);
    }

    pub(in crate::win32) fn dismiss_open_with(&mut self) -> bool {
        if self.editors.open_with.close_manager() {
            self.refresh_settings_copy();
            self.layout();
            focus_control(self.editors.settings.associations_handle());
            return true;
        }
        if self.editors.open_with.close_chooser() {
            self.layout();
            self.restore_list_focus();
            return true;
        }
        false
    }

    fn start_external_file_open(&mut self, remote_path: &str, file_name: &str, choose_app: bool) {
        let dest = stage_temp_open_path(file_name);
        text(
            self.status,
            &format!("Preparing temporary copy of {file_name} for external app…"),
        );
        self.send_input(Input::StageExternalOpen {
            remote_path: remote_path.to_owned(),
            local_destination: dest,
            choose_app,
        });
    }

    pub(in crate::win32) fn handle_external_open_ready(
        &mut self,
        local_path: &Path,
        file_name: &str,
        choose_app: bool,
    ) {
        self.ops.transfer_text = None;
        let launched = shell::open_external_file(self.root, local_path, choose_app);
        let notice = if launched {
            format!(
                "Opened a temporary copy of {file_name} in an external Windows app. Edits made there are not automatically synced back to the phone."
            )
        } else {
            format!("Could not launch an external Windows app for {file_name}.")
        };
        text(self.status, &notice);
        self.layout();
    }

    pub(super) fn open_with_click(&mut self, id: usize) -> bool {
        match id {
            OPEN_WITH_CANCEL | ASSOC_BACK => {
                let _ = self.dismiss_open_with();
                true
            }
            OPEN_WITH_ZEEX_ONCE | OPEN_WITH_ZEEX_ALWAYS => {
                let Some(pending) = self.editors.open_with.pending.take() else {
                    return true;
                };
                if id == OPEN_WITH_ZEEX_ALWAYS {
                    self.editors
                        .open_with
                        .prefs
                        .set(&pending.type_key, SavedFileHandler::ZeexTextEditor);
                    self.persist_and_refresh_associations(false);
                }
                self.open_text_editor(&pending.path);
                true
            }
            OPEN_WITH_EXTERNAL_ONCE | OPEN_WITH_EXTERNAL_ALWAYS => {
                let Some(pending) = self.editors.open_with.pending.take() else {
                    return true;
                };
                let choose_app = id == OPEN_WITH_EXTERNAL_ONCE;
                if id == OPEN_WITH_EXTERNAL_ALWAYS {
                    let friendly = extension_icon_key(&pending.name)
                        .and_then(|key| self.handler_icons.friendly_name(&key).map(str::to_owned))
                        .unwrap_or_else(|| WINDOWS_DEFAULT_HANDLER_LABEL.to_owned());
                    self.editors.open_with.prefs.set(
                        &pending.type_key,
                        SavedFileHandler::ExternalApp {
                            handler_id: WINDOWS_DEFAULT_HANDLER_ID.to_owned(),
                            display_name: friendly,
                        },
                    );
                    self.persist_and_refresh_associations(false);
                }
                self.layout();
                self.restore_list_focus();
                self.start_external_file_open(&pending.path, &pending.name, choose_app);
                true
            }
            ASSOC_RESET_ALL => {
                self.editors.open_with.prefs.clear();
                self.persist_and_refresh_associations(true);
                self.layout();
                true
            }
            ASSOC_PREV | ASSOC_NEXT => {
                self.editors.open_with.page = if id == ASSOC_PREV {
                    self.editors.open_with.page.saturating_sub(1)
                } else {
                    self.editors.open_with.page + 1
                };
                self.editors.open_with.sync_manager_copy();
                self.sync_open_with_icons();
                self.layout();
                true
            }
            id if (ASSOC_CHANGE_BASE..ASSOC_CHANGE_BASE + ASSOC_PAGE).contains(&id) => {
                let slot = id - ASSOC_CHANGE_BASE;
                let items = self.editors.open_with.prefs.list();
                if let Some(item) = items.get(self.editors.open_with.page * ASSOC_PAGE + slot) {
                    let next = match item.handler {
                        SavedFileHandler::ZeexTextEditor => SavedFileHandler::ExternalApp {
                            handler_id: WINDOWS_DEFAULT_HANDLER_ID.to_owned(),
                            display_name: WINDOWS_DEFAULT_HANDLER_LABEL.to_owned(),
                        },
                        SavedFileHandler::ExternalApp { .. } => SavedFileHandler::ZeexTextEditor,
                    };
                    self.editors.open_with.prefs.set(&item.type_key, next);
                    self.persist_and_refresh_associations(true);
                    self.layout();
                }
                true
            }
            id if (ASSOC_RESET_BASE..ASSOC_RESET_BASE + ASSOC_PAGE).contains(&id) => {
                let slot = id - ASSOC_RESET_BASE;
                let items = self.editors.open_with.prefs.list();
                if let Some(item) = items.get(self.editors.open_with.page * ASSOC_PAGE + slot) {
                    let _ = self.editors.open_with.prefs.remove(&item.type_key);
                    self.persist_and_refresh_associations(true);
                    self.layout();
                }
                true
            }
            _ => false,
        }
    }
}
