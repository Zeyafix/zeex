mod appearance;
mod image;
mod image_feedback;
mod open_with;
mod pc_access;
mod richedit;
mod settings;
mod tab_state;
mod text;
mod text_search;
mod thumbnail_cache;
mod updates;

use windows::Win32::{
    Foundation::{HWND, RECT},
    UI::{
        Input::KeyboardAndMouse::{
            SetFocus, VIRTUAL_KEY, VK_0, VK_ADD, VK_CONTROL, VK_END, VK_ESCAPE, VK_F, VK_F3,
            VK_HOME, VK_LEFT, VK_MENU, VK_NEXT, VK_NUMPAD0, VK_OEM_4, VK_OEM_6, VK_OEM_MINUS,
            VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_S, VK_SHIFT, VK_SUBTRACT, VK_Y, VK_Z,
        },
        WindowsAndMessaging::{DestroyWindow, MSG, WINDOW_STYLE, WM_KEYDOWN},
    },
};
use windows::core::{PCWSTR, Result};
use zeex_core::{ImageNavigationDirection, RotationDirection, TextDocumentSaveMode};
use zeex_ui::{
    DEFAULT_FONT_SCALE_PCT, FileViewerKind, NavigationAction, Palette, ROW_STYLE, file_viewer_kind,
};

use super::{App, Input, control, create_owner_button};

pub(super) use appearance::{
    APPEARANCE_BACK, APPEARANCE_DISPLAY_HEADING, APPEARANCE_HEADING, APPEARANCE_THEME_HEADING,
    SETTINGS_DISPLAY_INFO, SETTINGS_THEME_TOGGLE,
};
pub(super) use image::{
    IMAGE_BACK, IMAGE_NEXT, IMAGE_PREV, IMAGE_ROTATE_LEFT, IMAGE_ROTATE_RIGHT, IMAGE_ZOOM_IN,
    IMAGE_ZOOM_OUT, IMAGE_ZOOM_RESET, register_image_class,
};
#[cfg(test)]
pub(super) use image::{IMAGE_TITLE, IMAGE_VIEW};
pub(super) use open_with::{
    ASSOC_BACK, ASSOC_LABEL_BASE, ASSOC_PAGE, OPEN_WITH_CANCEL, OPEN_WITH_EXTERNAL_ALWAYS,
    OPEN_WITH_EXTERNAL_ONCE, OPEN_WITH_ZEEX_ALWAYS, OPEN_WITH_ZEEX_ONCE,
};
#[cfg(test)]
pub(super) use open_with::{ASSOC_CHANGE_BASE, ASSOC_RESET_BASE};
pub(super) use pc_access::{
    PC_ACCESS_BACK, PC_ACCESS_CONNECTION_HEADING, PC_ACCESS_HEADING, PC_ACCESS_POLICY_HEADING,
    SETTINGS_DISCONNECT, SETTINGS_POLICY_NOTE, SETTINGS_POLICY_SUMMARY,
};
pub(super) use richedit::init_richedit;
#[cfg(test)]
pub(super) use richedit::{
    get_richedit_char_back_color, get_richedit_max_scroll_y, get_richedit_scroll_y,
};
pub(super) use settings::{
    SETTINGS_APPEARANCE, SETTINGS_ASSOCIATIONS, SETTINGS_BACK, SETTINGS_HEADING, SETTINGS_OPEN,
    SETTINGS_THUMB_CACHE, SETTINGS_UPDATES,
};
pub(super) use text::{
    CloseTarget, TEXT_BACK, TEXT_CONFIRM_PRIMARY, TEXT_INPUT, TEXT_REDO, TEXT_SAVE, TEXT_UNDO,
};
#[cfg(test)]
pub(super) use text::{
    TEXT_CONFIRM_CANCEL, TEXT_CONFIRM_SECONDARY, TEXT_DIRTY, TEXT_ERROR_BACK, TEXT_ERROR_LABEL,
    TEXT_NEXT_WINDOW, TEXT_WINDOW_LABEL,
};
pub(super) use text_search::{
    TEXT_SEARCH, TEXT_SEARCH_CLEAR, TEXT_SEARCH_CLOSE, TEXT_SEARCH_COUNTER, TEXT_SEARCH_INPUT,
    TEXT_SEARCH_NEXT, TEXT_SEARCH_PREV,
};
pub(super) use thumbnail_cache::{
    THUMB_CACHE_BACK, THUMB_CACHE_CLEAR, THUMB_CACHE_HEADING, THUMB_CACHE_LIMIT_HEADING,
    THUMB_CACHE_NOTE, THUMB_CACHE_PRESET_BASE, THUMB_CACHE_PRESET_COUNT, THUMB_CACHE_STATUS,
    THUMB_CACHE_SUMMARY, THUMB_CACHE_TOGGLE,
};
pub(super) use updates::UPDATES_BACK;
#[cfg(test)]
pub(super) use updates::{
    UPDATES_CHANGELOG, UPDATES_CHECK, UPDATES_META, UPDATES_PRIMARY, UPDATES_SECONDARY,
    UPDATES_STATUS,
};

const STATIC_NOPREFIX_STYLE: u32 = 0x0080;
const STATIC_HEADER_STYLE: u32 = 0x0200 | 0x4000 | STATIC_NOPREFIX_STYLE;

fn editor_button(root: HWND, id: usize, name: PCWSTR) -> Result<HWND> {
    create_owner_button(root, name, id)
}

fn editor_label(root: HWND, id: usize, name: PCWSTR) -> Result<HWND> {
    control(
        root,
        windows::core::w!("STATIC"),
        name,
        id,
        WINDOW_STYLE(STATIC_NOPREFIX_STYLE),
    )
}

fn editor_header_label(root: HWND, id: usize, name: PCWSTR) -> Result<HWND> {
    control(
        root,
        windows::core::w!("STATIC"),
        name,
        id,
        WINDOW_STYLE(STATIC_HEADER_STYLE),
    )
}

fn focus_control(hwnd: HWND) {
    unsafe {
        let _ = SetFocus(Some(hwnd));
    }
}

fn scale_dpi(value: i32, dpi: u16) -> i32 {
    value * i32::from(dpi.max(96)) / 96
}

pub(super) fn scaled_line_height(dpi: u16, font_scale_pct: u16) -> i32 {
    let text_dip =
        i32::from(ROW_STYLE.text) * i32::from(font_scale_pct.max(DEFAULT_FONT_SCALE_PCT)) / 100;
    let line_dip = (text_dip * 11 + 7) / 8;
    scale_dpi(line_dip, dpi)
}

pub(super) fn scaled_control_height(dpi: u16, font_scale_pct: u16) -> i32 {
    scale_dpi(36, dpi).max(scaled_line_height(dpi, font_scale_pct) + scale_dpi(10, dpi))
}

pub(super) fn wrapped_line_count(
    text: &str,
    max_width_px: i32,
    dpi: u16,
    font_scale_pct: u16,
) -> i32 {
    let text_dip = i32::from(ROW_STYLE.text) * i32::from(font_scale_pct.clamp(50, 300)) / 100;
    let avg_char_dip = ((text_dip * 11 + 15) / 20).max(4);
    let avg_char_px = scale_dpi(avg_char_dip, dpi).max(1);
    let chars_per_line = (max_width_px / avg_char_px).max(12);
    let mut total = 0_i32;
    for raw in text.split('\n') {
        let chars = i32::try_from(raw.trim_end_matches('\r').chars().count())
            .unwrap_or(1)
            .max(1);
        total += (chars + chars_per_line - 1) / chars_per_line;
    }
    total.max(1)
}

pub(super) struct EditorsPanel {
    text: text::TextEditorState,
    image: image::ImageViewerState,
    settings: settings::SettingsState,
    appearance: appearance::AppearanceState,
    pc_access: pc_access::PcAccessState,
    thumbnail_cache: thumbnail_cache::ThumbnailCacheState,
    updates: updates::UpdatesState,
    open_with: open_with::OpenWithState,
    tab_state: tab_state::PerTabEditorState,
}

impl EditorsPanel {
    pub(super) fn new(root: HWND) -> Result<Self> {
        Ok(Self {
            text: text::TextEditorState::new(root)?,
            image: image::ImageViewerState::new(root)?,
            settings: settings::SettingsState::new(root)?,
            appearance: appearance::AppearanceState::new(root)?,
            pc_access: pc_access::PcAccessState::new(root)?,
            thumbnail_cache: thumbnail_cache::ThumbnailCacheState::new(root)?,
            updates: updates::UpdatesState::new(root)?,
            open_with: open_with::OpenWithState::new(root)?,
            tab_state: tab_state::PerTabEditorState::load(),
        })
    }

    pub(super) const fn saved_dark_theme(&self) -> Option<bool> {
        self.tab_state.saved_dark_theme()
    }

    pub(super) fn set_dark_theme(&mut self, dark: bool) {
        self.tab_state.set_dark_theme(dark);
    }

    pub(super) fn overlay_active(&self) -> bool {
        self.text.is_active()
            || self.image.is_active()
            || self.settings.is_open()
            || self.appearance.is_open()
            || self.pc_access.is_open()
            || self.thumbnail_cache.is_open()
            || self.updates.is_open()
            || self.open_with.is_open()
    }

    pub(super) const fn appearance_open(&self) -> bool {
        self.appearance.is_open()
    }

    pub(super) const fn thumbnail_cache_open(&self) -> bool {
        self.thumbnail_cache.is_open()
    }

    pub(super) const fn updates_open(&self) -> bool {
        self.updates.is_open()
    }

    pub(super) const fn open_with_open(&self) -> bool {
        self.open_with.is_open()
    }

    pub(super) fn saved_handler_for(&self, file_name: &str) -> Option<zeex_ui::SavedFileHandler> {
        self.open_with.saved_handler_for(file_name)
    }

    pub(super) fn text_active(&self) -> bool {
        self.text.is_active()
    }

    pub(super) fn image_active(&self) -> bool {
        self.image.is_active()
    }

    pub(super) const fn settings_open(&self) -> bool {
        self.settings.is_open()
    }

    pub(super) const fn pc_access_open(&self) -> bool {
        self.pc_access.is_open()
    }

    pub(super) fn has_unsaved_text(&self) -> bool {
        self.text.has_unsaved()
    }

    pub(super) fn dismiss_text_confirm(&mut self) -> bool {
        self.text.dismiss_confirm()
    }

    pub(super) const fn text_search_open(&self) -> bool {
        self.text.search_open()
    }

    pub(super) fn text_search_no_match(&self) -> bool {
        self.text.search_no_match()
    }

    pub(super) const fn text_search_input_handle(&self) -> HWND {
        self.text.search_input_handle()
    }

    pub(super) fn reset_connected_views(&mut self) {
        self.text.reset();
        self.image.reset();
        self.pc_access.set_open(false);
        self.thumbnail_cache.reset_connected();
        self.open_with.reset_connected();
        self.tab_state.clear_connected_session_state();
    }

    pub(super) fn text_input_handle(&self) -> HWND {
        self.text.input_handle()
    }

    pub(super) fn visible_text_preview(&self) -> String {
        self.text.visible_text_preview()
    }

    pub(super) const fn image_view_handle(&self) -> HWND {
        self.image.view_handle()
    }

    pub(super) fn paint_image_to_dc(
        &self,
        hdc: windows::Win32::Graphics::Gdi::HDC,
        rect: RECT,
        dpi: u16,
        palette: Palette,
        reduced_motion: bool,
    ) {
        self.image
            .paint_to_dc(hdc, rect, dpi, palette, reduced_motion);
    }

    pub(super) fn cancel_text_scroll(&self) {
        self.text.cancel_scroll();
    }

    pub(super) fn scroll_text_page(&self, down: bool) {
        self.text.scroll_page(down);
    }

    pub(super) fn scroll_text_edge(&self, bottom: bool) {
        self.text.scroll_edge(bottom);
    }

    pub(super) fn active_focus_handle(&self) -> Option<HWND> {
        if self.text.is_active() {
            Some(self.text.input_handle())
        } else if self.image.is_active() {
            Some(self.image.view_handle())
        } else {
            None
        }
    }

    pub(super) fn apply_theme(&mut self, palette: Palette, font_scale_pct: u16) {
        self.text.apply_theme(palette, font_scale_pct);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn place(
        &self,
        rect: RECT,
        area: [i32; 4],
        dpi: u16,
        font_scale_pct: u16,
        connected: bool,
        tabs_open: bool,
        left_inset: i32,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let obscured = self.settings.is_open()
            || self.appearance.is_open()
            || self.pc_access.is_open()
            || self.thumbnail_cache.is_open()
            || self.updates.is_open()
            || self.open_with.is_open()
            || tabs_open;
        self.text.place(rect, area, obscured, left_inset, place);
        self.image.place(rect, area, obscured, left_inset, place);
        self.settings.place(
            rect,
            area,
            dpi,
            font_scale_pct,
            self.appearance.is_open()
                || self.pc_access.is_open()
                || self.thumbnail_cache.is_open()
                || self.updates.is_open()
                || self.open_with.is_managing()
                || self.open_with.is_chooser_open(),
            place,
        );
        self.appearance
            .place(rect, area, dpi, font_scale_pct, place);
        self.pc_access.place(
            rect,
            area,
            dpi,
            font_scale_pct,
            connected,
            self.appearance.is_open()
                || self.thumbnail_cache.is_open()
                || self.updates.is_open()
                || self.open_with.is_managing()
                || self.open_with.is_chooser_open(),
            place,
        );
        self.thumbnail_cache
            .place(rect, area, dpi, font_scale_pct, place);
        self.updates.place(rect, area, dpi, font_scale_pct, place);
        self.open_with.place(area, dpi, font_scale_pct, place);
    }
}

impl App {
    pub(super) fn open_file_or_chooser(&mut self, path: &str, name: &str) -> bool {
        match file_viewer_kind(name) {
            Some(FileViewerKind::Text) => {
                self.open_text_editor(path);
                true
            }
            Some(FileViewerKind::Image) => {
                self.open_image_viewer(path);
                true
            }
            None => {
                self.open_unknown_file(path, name);
                true
            }
        }
    }

    pub(super) fn open_text_editor(&mut self, path: &str) {
        self.close_active_text_remote();
        self.editors.image.reset();
        self.editors.settings.set_open(false);
        let _ = self.editors.appearance.close();
        self.editors.pc_access.set_open(false);
        self.editors.text.begin_loading(path);
        self.tabs.open = false;
        self.ops.trash_open = false;
        self.list_focused = false;
        self.send_input(Input::OpenText(path.to_owned()));
        self.layout();
    }

    pub(super) fn open_image_viewer(&mut self, path: &str) {
        self.close_active_text_remote();
        self.editors.text.reset();
        self.editors.settings.set_open(false);
        let _ = self.editors.appearance.close();
        self.editors.pc_access.set_open(false);
        let request_id = self.editors.image.begin_loading(path);
        self.tabs.open = false;
        self.ops.trash_open = false;
        self.list_focused = false;
        let (max_w, max_h) = self.image_preview_dimensions();
        self.send_input(Input::OpenImage {
            request_id,
            path: path.to_owned(),
            max_width: max_w,
            max_height: max_h,
            reduced_motion: self.reduced_motion,
        });
        self.layout();
    }

    pub(super) fn toggle_settings(&mut self, open: bool) {
        if open && self.editors.text.is_active() && self.editors.has_unsaved_text() {
            self.request_close_text_editor(CloseTarget::BackToFiles);
            return;
        }
        self.editors.settings.set_open(open);
        if open {
            self.editors.pc_access.set_open(false);
            let _ = self.editors.appearance.close();
            let _ = self.editors.thumbnail_cache.close();
            let _ = self.editors.open_with.close_manager();
            let _ = self.editors.updates.close();
            self.tabs.open = false;
            self.list_focused = false;
            self.refresh_settings_copy();
            self.request_thumbnail_cache_status();
        } else {
            let _ = self.editors.appearance.close();
            let _ = self.editors.thumbnail_cache.close();
            let _ = self.editors.open_with.close_manager();
            let _ = self.editors.updates.close();
        }
        self.layout();
        if open {
            focus_control(self.editors.settings.appearance_handle());
        } else {
            self.restore_list_focus();
        }
    }

    pub(super) fn toggle_pc_access(&mut self, open: bool) {
        if open && self.editors.text.is_active() && self.editors.has_unsaved_text() {
            self.request_close_text_editor(CloseTarget::BackToFiles);
            return;
        }
        self.editors.pc_access.set_open(open);
        if open {
            self.editors.settings.set_open(false);
            let _ = self.editors.appearance.close();
            let _ = self.editors.thumbnail_cache.close();
            let _ = self.editors.open_with.close_manager();
            let _ = self.editors.updates.close();
            self.tabs.open = false;
            self.list_focused = false;
            self.refresh_pc_access_copy();
        }
        self.layout();
        if open {
            let connected = self.folder.is_some();
            focus_control(self.editors.pc_access.focus_handle(connected));
        } else {
            self.restore_list_focus();
        }
    }

    pub(super) fn close_image_viewer(&mut self) {
        if let Some(tab_id) = self.active_tab_id() {
            self.editors.tab_state.forget_image(&tab_id);
        }
        self.editors.image.reset();
        self.send_input(Input::Navigate(
            NavigationAction::ReturnToFolder,
            self.first_visible,
        ));
        self.layout();
        self.restore_list_focus();
    }

    fn close_active_text_remote(&mut self) {
        if let Some(document_id) = self.editors.text.active_document_id() {
            self.send_input(Input::CloseText(document_id));
        }
    }

    fn close_text_editor_immediately(&mut self, target: CloseTarget) {
        let closed_doc = self.editors.text.active_document_id();
        self.editors.text.reset();
        match target {
            CloseTarget::BackToFiles => {
                if let Some(tab_id) = self.active_tab_id() {
                    self.editors.tab_state.forget_text(&tab_id);
                }
                if let Some(document_id) = closed_doc {
                    self.send_input(Input::CloseText(document_id));
                }
                self.send_input(Input::Navigate(
                    NavigationAction::ReturnToFolder,
                    self.first_visible,
                ));
                self.layout();
                self.restore_list_focus();
            }
            CloseTarget::CloseTab(tab_id) => {
                self.editors.tab_state.forget_tab(&tab_id);
                self.send_input(Input::Navigate(
                    NavigationAction::Close { id: tab_id },
                    self.first_visible,
                ));
                self.layout();
            }
            CloseTarget::Disconnect => {
                if let Some(document_id) = closed_doc {
                    self.send_input(Input::CloseText(document_id));
                }
                self.end("Disconnected. Pair again with a new code or QR challenge.");
            }
            CloseTarget::CloseWindow => {
                if let Some(document_id) = closed_doc {
                    self.send_input(Input::CloseText(document_id));
                }
                unsafe {
                    let _ = DestroyWindow(self.root);
                }
            }
        }
    }

    pub(super) fn settings_overlay_shortcut(
        &mut self,
        msg: &MSG,
        key: VIRTUAL_KEY,
    ) -> Option<bool> {
        if msg.message != WM_KEYDOWN {
            return None;
        }
        if self.editors.appearance_open() {
            if key == VK_ESCAPE {
                let _ = self.close_appearance_panel();
                return Some(true);
            }
            return Some(false);
        }
        if self.editors.thumbnail_cache_open() {
            if key == VK_ESCAPE {
                let _ = self.close_thumbnail_cache_panel();
                return Some(true);
            }
            return Some(false);
        }
        if self.editors.updates_open() {
            if key == VK_ESCAPE {
                let _ = self.close_updates_panel();
                return Some(true);
            }
            return Some(false);
        }
        if self.editors.open_with_open() {
            if key == VK_ESCAPE {
                let _ = self.dismiss_open_with();
                return Some(true);
            }
            return Some(false);
        }
        if self.editors.pc_access_open() {
            if key == VK_ESCAPE {
                self.toggle_pc_access(false);
                return Some(true);
            }
            return Some(false);
        }
        if self.editors.settings_open() {
            if key == VK_ESCAPE {
                self.toggle_settings(false);
                return Some(true);
            }
            return Some(false);
        }
        None
    }

    pub(super) fn text_editor_shortcut(
        &mut self,
        msg: &MSG,
        key: VIRTUAL_KEY,
        down: impl Fn(VIRTUAL_KEY) -> bool,
    ) -> bool {
        if msg.message != WM_KEYDOWN {
            return false;
        }
        if key == VK_ESCAPE {
            if self.editors.dismiss_text_confirm() {
                self.layout();
            } else if !self.close_text_search() {
                self.request_close_text_editor(CloseTarget::BackToFiles);
            }
            return true;
        }
        let in_search_input = msg.hwnd == self.editors.text_search_input_handle();
        if key == VK_RETURN && in_search_input && !down(VK_CONTROL) && !down(VK_MENU) {
            self.step_text_search(!down(VK_SHIFT));
            return true;
        }
        if key == VK_F3 && self.editors.text_search_open() && !down(VK_CONTROL) && !down(VK_MENU) {
            self.step_text_search(!down(VK_SHIFT));
            return true;
        }
        let delivered_to_input = msg.hwnd == self.editors.text_input_handle();
        if !down(VK_CONTROL)
            && !down(VK_SHIFT)
            && !down(VK_MENU)
            && matches!(key, VK_PRIOR | VK_NEXT)
        {
            self.editors.cancel_text_scroll();
            if !delivered_to_input {
                self.editors.scroll_text_page(key == VK_NEXT);
                return true;
            }
            return false;
        }
        if !down(VK_CONTROL) {
            return false;
        }
        match key {
            VK_F if !down(VK_SHIFT) && !down(VK_MENU) => {
                self.open_text_search();
                true
            }
            VK_HOME | VK_END if !down(VK_SHIFT) && !down(VK_MENU) && !in_search_input => {
                self.editors.cancel_text_scroll();
                if !delivered_to_input {
                    self.editors.scroll_text_edge(key == VK_END);
                    return true;
                }
                false
            }
            VK_S => {
                self.trigger_text_save(TextDocumentSaveMode::StrictRevision, false);
                true
            }
            VK_Z if !in_search_input && down(VK_SHIFT) => {
                self.trigger_text_redo();
                true
            }
            VK_Z if !in_search_input => {
                self.trigger_text_undo();
                true
            }
            VK_Y if !in_search_input => {
                self.trigger_text_redo();
                true
            }
            _ => false,
        }
    }

    pub(super) fn image_viewer_shortcut(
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
            VK_LEFT | VK_PRIOR => self.step_active_image(ImageNavigationDirection::Previous),
            VK_RIGHT | VK_NEXT => self.step_active_image(ImageNavigationDirection::Next),
            VK_OEM_PLUS | VK_ADD => self.zoom_image(true),
            VK_OEM_MINUS | VK_SUBTRACT => self.zoom_image(false),
            VK_0 | VK_NUMPAD0 => self.reset_image_zoom(),
            _ => return false,
        }
        true
    }

    pub(super) fn editors_click(&mut self, id: usize) -> bool {
        match id {
            SETTINGS_OPEN => {
                self.toggle_settings(!self.editors.settings_open());
                true
            }
            SETTINGS_BACK => {
                self.toggle_settings(false);
                true
            }
            PC_ACCESS_BACK => {
                self.toggle_pc_access(false);
                true
            }
            SETTINGS_APPEARANCE => {
                self.open_appearance_panel();
                true
            }
            SETTINGS_ASSOCIATIONS => {
                self.open_associations_manager();
                true
            }
            SETTINGS_THUMB_CACHE => {
                self.open_thumbnail_cache_panel();
                true
            }
            SETTINGS_UPDATES => {
                self.open_updates_panel();
                true
            }
            SETTINGS_DISCONNECT => {
                self.editors.pc_access.set_open(false);
                self.end("Disconnected. Pair again to reconnect.");
                true
            }
            _ => {
                self.appearance_click(id)
                    || self.thumbnail_cache_click(id)
                    || self.updates_click(id)
                    || self.open_with_click(id)
                    || self.text_editor_click(id)
                    || self.image_viewer_click(id)
            }
        }
    }
}
