mod image;
mod richedit;
mod settings;
mod text;

use windows::Win32::{
    Foundation::{HWND, RECT},
    UI::{
        Input::KeyboardAndMouse::SetFocus,
        WindowsAndMessaging::{DestroyWindow, WINDOW_STYLE},
    },
};
use windows::core::{PCWSTR, Result};
use zeex_ui::{DEFAULT_FONT_SCALE_PCT, FileViewerKind, Palette, ROW_STYLE, file_viewer_kind};

use super::{App, Input, control, create_owner_button};

pub(super) use image::{
    IMAGE_BACK, IMAGE_ROTATE_LEFT, IMAGE_ROTATE_RIGHT, IMAGE_ZOOM_IN, IMAGE_ZOOM_OUT,
    IMAGE_ZOOM_RESET, register_image_class,
};
#[cfg(test)]
pub(super) use image::{IMAGE_TITLE, IMAGE_VIEW};
pub(super) use richedit::init_richedit;
pub(super) use settings::{
    SETTINGS_BACK, SETTINGS_DISCONNECT, SETTINGS_OPEN, SETTINGS_THEME_TOGGLE,
};
#[cfg(test)]
pub(super) use settings::{SETTINGS_POLICY_NOTE, SETTINGS_POLICY_SUMMARY};
pub(super) use text::{
    CloseTarget, TEXT_BACK, TEXT_CONFIRM_PRIMARY, TEXT_INPUT, TEXT_REDO, TEXT_SAVE, TEXT_UNDO,
};
#[cfg(test)]
pub(super) use text::{
    TEXT_CONFIRM_CANCEL, TEXT_DIRTY, TEXT_ERROR_BACK, TEXT_ERROR_LABEL, TEXT_NEXT_WINDOW,
    TEXT_WINDOW_LABEL,
};

const STATIC_HEADER_STYLE: u32 = 0x0200 | 0x4000;

fn editor_button(root: HWND, id: usize, name: PCWSTR) -> Result<HWND> {
    create_owner_button(root, name, id)
}

fn editor_label(root: HWND, id: usize, name: PCWSTR) -> Result<HWND> {
    control(
        root,
        windows::core::w!("STATIC"),
        name,
        id,
        WINDOW_STYLE::default(),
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

pub(super) struct EditorsPanel {
    text: text::TextEditorState,
    image: image::ImageViewerState,
    settings: settings::SettingsState,
}

impl EditorsPanel {
    pub(super) fn new(root: HWND) -> Result<Self> {
        Ok(Self {
            text: text::TextEditorState::new(root)?,
            image: image::ImageViewerState::new(root)?,
            settings: settings::SettingsState::new(root)?,
        })
    }

    pub(super) fn overlay_active(&self) -> bool {
        self.text.is_active() || self.image.is_active() || self.settings.is_open()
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

    pub(super) fn has_unsaved_text(&self) -> bool {
        self.text.has_unsaved()
    }

    pub(super) fn dismiss_text_confirm(&mut self) -> bool {
        self.text.dismiss_confirm()
    }

    pub(super) fn reset_connected_views(&mut self) {
        self.text.reset();
        self.image.reset();
    }

    pub(super) fn apply_theme(&self, palette: Palette, font_scale_pct: u16) {
        self.text.apply_theme(palette, font_scale_pct);
    }

    pub(super) fn place(
        &self,
        rect: RECT,
        area: [i32; 4],
        dpi: u16,
        font_scale_pct: u16,
        connected: bool,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let settings_open = self.settings.is_open();
        self.text.place(rect, area, settings_open, place);
        self.image.place(rect, area, settings_open, place);
        self.settings
            .place(rect, area, dpi, font_scale_pct, connected, place);
    }
}

impl App {
    pub(super) fn open_file_if_supported(&mut self, path: &str, name: &str) -> bool {
        match file_viewer_kind(name) {
            Some(FileViewerKind::Text) => {
                self.open_text_editor(path);
                true
            }
            Some(FileViewerKind::Image) => {
                self.open_image_viewer(path);
                true
            }
            None => false,
        }
    }

    pub(super) fn open_text_editor(&mut self, path: &str) {
        self.close_active_text_remote();
        self.editors.image.reset();
        self.editors.settings.set_open(false);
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
        self.editors.image.begin_loading(path);
        self.tabs.open = false;
        self.ops.trash_open = false;
        self.list_focused = false;
        let (max_w, max_h) = self.image_preview_dimensions();
        self.send_input(Input::OpenImage {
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
            self.tabs.open = false;
            self.list_focused = false;
            self.refresh_settings_copy();
        }
        self.layout();
        if open {
            focus_control(self.editors.settings.toggle_handle());
        } else {
            self.restore_list_focus();
        }
    }

    pub(super) fn close_image_viewer(&mut self) {
        self.editors.image.reset();
        self.layout();
        self.restore_list_focus();
    }

    fn close_active_text_remote(&mut self) {
        if let Some(document_id) = self.editors.text.active_document_id() {
            self.send_input(Input::CloseText(document_id));
        }
    }

    fn close_text_editor_immediately(&mut self, target: CloseTarget) {
        self.close_active_text_remote();
        self.editors.text.reset();
        match target {
            CloseTarget::BackToFiles => {
                self.layout();
                self.restore_list_focus();
            }
            CloseTarget::Disconnect => {
                self.end("Disconnected. Pair again with a new code or QR challenge.");
            }
            CloseTarget::CloseWindow => unsafe {
                let _ = DestroyWindow(self.root);
            },
        }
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
            SETTINGS_THEME_TOGGLE => {
                self.toggle_palette();
                true
            }
            SETTINGS_DISCONNECT => {
                self.editors.settings.set_open(false);
                self.end("Disconnected. Pair again to reconnect.");
                true
            }
            _ => self.text_editor_click(id) || self.image_viewer_click(id),
        }
    }
}
