use std::time::{Duration, Instant};

use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT},
    System::LibraryLoader::LoadLibraryW,
    UI::{
        Controls::{
            EM_SETREADONLY,
            RichEdit::{
                CFM_COLOR, CFM_FACE, CFM_SIZE, CHARFORMATW, EM_EXLIMITTEXT, EM_SETBKGNDCOLOR,
                EM_SETCHARFORMAT, EM_SETEVENTMASK, ENM_CHANGE, MSFTEDIT_CLASS, SCF_ALL,
                SCF_DEFAULT,
            },
        },
        Input::KeyboardAndMouse::{EnableWindow, ReleaseCapture, SetCapture, SetFocus},
        WindowsAndMessaging::{
            BS_OWNERDRAW, CS_DBLCLKS, DefWindowProcW, ES_AUTOVSCROLL, ES_MULTILINE, ES_WANTRETURN,
            GetWindowTextLengthW, GetWindowTextW, RegisterClassW, WINDOW_STYLE, WM_ERASEBKGND,
            WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
            WM_MOUSEWHEEL, WM_PAINT, WM_SETFOCUS, WNDCLASSW, WS_BORDER, WS_TABSTOP, WS_VSCROLL,
        },
    },
};
use windows::core::{Error, HSTRING, PCWSTR, Result, w};
use zeex_core::{RotationDirection, TextDocumentSaveMode, TextEditorSnapshot};
use zeex_ui::{
    DEFAULT_FONT_SCALE_PCT, FileViewerKind, Palette, ROW_STYLE, entry_name, file_viewer_kind,
};

use super::theme::bgr;
use super::{APP, App, Drawing, Input, bounds, control, invalidate, read, send, text};
use crate::connection::{
    ConnectedPolicy, ImageViewUpdate, TextOpenUpdate, TextWindowUpdate, TransportMode,
};

pub(super) const SETTINGS_OPEN: usize = 103;
pub(super) const TEXT_BACK: usize = 300;
pub(super) const TEXT_TITLE: usize = 301;
pub(super) const TEXT_DIRTY: usize = 302;
pub(super) const TEXT_UNDO: usize = 303;
pub(super) const TEXT_REDO: usize = 304;
pub(super) const TEXT_SAVE: usize = 305;
pub(super) const TEXT_BANNER: usize = 306;
pub(super) const TEXT_INPUT: usize = 307;
pub(super) const TEXT_ERROR_LABEL: usize = 308;
pub(super) const TEXT_ERROR_BACK: usize = 309;
pub(super) const TEXT_PREV_WINDOW: usize = 310;
pub(super) const TEXT_WINDOW_LABEL: usize = 311;
pub(super) const TEXT_NEXT_WINDOW: usize = 312;
pub(super) const TEXT_CONFIRM_PRIMARY: usize = 313;
pub(super) const TEXT_CONFIRM_SECONDARY: usize = 314;
pub(super) const TEXT_CONFIRM_CANCEL: usize = 315;

pub(super) const IMAGE_BACK: usize = 320;
pub(super) const IMAGE_TITLE: usize = 321;
pub(super) const IMAGE_ROTATE_LEFT: usize = 322;
pub(super) const IMAGE_ROTATE_RIGHT: usize = 323;
pub(super) const IMAGE_ZOOM_OUT: usize = 324;
pub(super) const IMAGE_ZOOM_RESET: usize = 325;
pub(super) const IMAGE_ZOOM_IN: usize = 326;
pub(super) const IMAGE_VIEW: usize = 327;
pub(super) const IMAGE_STATUS: usize = 328;
pub(super) const IMAGE_ERROR_LABEL: usize = 329;
pub(super) const IMAGE_ERROR_BACK: usize = 330;

pub(super) const SETTINGS_BACK: usize = 340;
pub(super) const SETTINGS_HEADING: usize = 341;
pub(super) const SETTINGS_THEME_LABEL: usize = 342;
pub(super) const SETTINGS_THEME_TOGGLE: usize = 343;
pub(super) const SETTINGS_DISPLAY_INFO: usize = 344;
pub(super) const SETTINGS_POLICY_HEADING: usize = 345;
pub(super) const SETTINGS_POLICY_SUMMARY: usize = 346;
pub(super) const SETTINGS_POLICY_NOTE: usize = 347;
pub(super) const SETTINGS_DISCONNECT: usize = 348;

const IMAGE_VIEW_CLASS: &str = "ZeExImageView";
const TEXT_SYNC_DEBOUNCE: Duration = Duration::from_millis(250);
const MAX_RICHEDIT_LIMIT: usize = 4 * 1024 * 1024;
const ZOOM_STEP_PCT: u32 = 50;
const MIN_ZOOM_PCT: u32 = 100;
const MAX_ZOOM_PCT: u32 = 400;
const STATIC_HEADER_STYLE: u32 = 0x0200 | 0x4000;

pub(super) fn init_richedit() {
    unsafe {
        let _ = LoadLibraryW(w!("Msftedit.dll"));
    }
}

pub(super) fn register_image_class(instance: HINSTANCE) -> Result<()> {
    let name = HSTRING::from(IMAGE_VIEW_CLASS);
    let class = WNDCLASSW {
        style: CS_DBLCLKS,
        lpfnWndProc: Some(image_procedure),
        hInstance: instance,
        lpszClassName: PCWSTR(name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        if RegisterClassW(&raw const class) == 0 {
            let err = Error::from_thread();
            if err.code().0 != -2_147_023_486_i32 {
                return Err(err);
            }
        }
    }
    Ok(())
}

fn signed_low(value: isize) -> i32 {
    let bits = u16::try_from(value & 0xffff).unwrap_or_default();
    i32::from(i16::from_ne_bytes(bits.to_ne_bytes()))
}

fn signed_high(value: isize) -> i32 {
    let bits = u16::try_from((value >> 16) & 0xffff).unwrap_or_default();
    i32::from(i16::from_ne_bytes(bits.to_ne_bytes()))
}

extern "system" fn image_procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    let handled = APP.with(|state| {
        let mut state = state.try_borrow_mut().ok()?;
        let app = state.as_mut()?;
        match msg {
            WM_PAINT => app.paint_image(hwnd),
            WM_SETFOCUS => {
                app.editors.image_focused = true;
                invalidate(hwnd);
            }
            WM_KILLFOCUS => {
                app.editors.image_focused = false;
                invalidate(hwnd);
            }
            WM_LBUTTONDBLCLK => {
                app.editors.image_zoom = MIN_ZOOM_PCT;
                app.editors.image_pan = (0.0, 0.0);
                app.update_image_header();
                invalidate(hwnd);
            }
            WM_LBUTTONDOWN => {
                unsafe {
                    let _ = SetFocus(Some(hwnd));
                    let _ = SetCapture(hwnd);
                }
                app.editors.image_drag_last = Some((signed_low(l.0), signed_high(l.0)));
            }
            WM_MOUSEMOVE => {
                if let Some((lx, ly)) = app.editors.image_drag_last {
                    let x = signed_low(l.0);
                    let y = signed_high(l.0);
                    app.editors.image_drag_last = Some((x, y));
                    let dpi_f = f32::from(app.dpi.max(1));
                    let dx = f32::from(i16::try_from(x - lx).unwrap_or(0)) * 96.0 / dpi_f;
                    let dy = f32::from(i16::try_from(y - ly).unwrap_or(0)) * 96.0 / dpi_f;
                    app.editors.image_pan.0 += dx;
                    app.editors.image_pan.1 += dy;
                    invalidate(hwnd);
                }
            }
            WM_LBUTTONUP => {
                if app.editors.image_drag_last.take().is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
            }
            WM_MOUSEWHEEL => {
                let delta = signed_high(w.0.cast_signed());
                if delta > 0 {
                    app.zoom_image(true);
                } else if delta < 0 {
                    app.zoom_image(false);
                }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    });
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, w, l) })
}

fn read_full_text(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let cap = usize::try_from(len).unwrap_or(0).saturating_add(1);
    let mut buf = vec![0_u16; cap];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    let used = usize::try_from(copied).unwrap_or(0).min(buf.len());
    let raw = String::from_utf16_lossy(buf.get(..used).unwrap_or_default());
    raw.replace("\r\n", "\n").replace('\r', "\n")
}

fn apply_richedit_style(hwnd: HWND, palette: Palette, font_scale_pct: u16) {
    let surface = isize::try_from(bgr(palette.surface).0).unwrap_or_default();
    send(hwnd, EM_SETBKGNDCOLOR, 0, surface);
    let mut fmt = CHARFORMATW {
        cbSize: u32::try_from(size_of::<CHARFORMATW>()).unwrap_or_default(),
        dwMask: CFM_COLOR | CFM_FACE | CFM_SIZE,
        yHeight: i32::from(11_u16.saturating_mul(20))
            * i32::from(font_scale_pct.max(DEFAULT_FONT_SCALE_PCT))
            / 100,
        crTextColor: bgr(palette.ink),
        ..Default::default()
    };
    let face: Vec<u16> = "Consolas"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    for (slot, &unit) in fmt.szFaceName.iter_mut().zip(face.iter()) {
        *slot = unit;
    }
    let mask = usize::try_from(SCF_ALL | SCF_DEFAULT).unwrap_or(0);
    send(hwnd, EM_SETCHARFORMAT, mask, (&raw const fmt) as isize);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CloseTarget {
    BackToFiles,
    Disconnect,
    CloseWindow,
}

pub(super) enum TextConfirm {
    UnsavedExit {
        target: CloseTarget,
    },
    ExternalConflict {
        document_id: String,
        deleted: bool,
        close_after: bool,
    },
}

pub(super) enum TextMode {
    Loading,
    Editable {
        path: String,
        document_id: String,
        meta_subtitle: String,
        dirty: bool,
        can_undo: bool,
        can_redo: bool,
    },
    ReadOnly {
        path: String,
        window_label: String,
        history: Vec<u64>,
        current_offset: u64,
        next_offset: u64,
        has_more: bool,
    },
    Error,
}

pub(super) enum ImageMode {
    Loading,
    Loaded {
        path: String,
        meta_subtitle: String,
        width: u32,
        height: u32,
        rgba_bytes: Vec<u8>,
    },
    Error,
}

pub(super) struct EditorsPanel {
    pub text_mode: Option<TextMode>,
    pub text_confirm: Option<TextConfirm>,
    pub suppress_text_change: bool,
    pub pending_text_sync: Option<Instant>,
    pub text_back: HWND,
    pub text_title: HWND,
    pub text_dirty: HWND,
    pub text_undo: HWND,
    pub text_redo: HWND,
    pub text_save: HWND,
    pub text_banner: HWND,
    pub text_confirm_primary: HWND,
    pub text_confirm_secondary: HWND,
    pub text_confirm_cancel: HWND,
    pub text_input: HWND,
    pub text_error_label: HWND,
    pub text_error_back: HWND,
    pub text_prev_window: HWND,
    pub text_window_label: HWND,
    pub text_next_window: HWND,

    pub image_mode: Option<ImageMode>,
    pub image_zoom: u32,
    pub image_pan: (f32, f32),
    pub image_drag_last: Option<(i32, i32)>,
    pub image_focused: bool,
    pub image_back: HWND,
    pub image_title: HWND,
    pub image_rotate_left: HWND,
    pub image_rotate_right: HWND,
    pub image_zoom_out: HWND,
    pub image_zoom_reset: HWND,
    pub image_zoom_in: HWND,
    pub image_view: HWND,
    pub image_status: HWND,
    pub image_error_label: HWND,
    pub image_error_back: HWND,

    pub settings_open: bool,
    pub settings_back: HWND,
    pub settings_heading: HWND,
    pub settings_theme_label: HWND,
    pub settings_theme_toggle: HWND,
    pub settings_display_info: HWND,
    pub settings_policy_heading: HWND,
    pub settings_policy_summary: HWND,
    pub settings_policy_note: HWND,
    pub settings_disconnect: HWND,
}

fn create_richedit_input(root: HWND) -> Result<HWND> {
    let text_input = control(
        root,
        MSFTEDIT_CLASS,
        w!(""),
        TEXT_INPUT,
        WS_TABSTOP
            | WS_BORDER
            | WS_VSCROLL
            | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN).unsigned_abs()),
    )?;
    send(
        text_input,
        EM_EXLIMITTEXT,
        0,
        isize::try_from(MAX_RICHEDIT_LIMIT).unwrap_or(isize::MAX),
    );
    send(
        text_input,
        EM_SETEVENTMASK,
        0,
        isize::try_from(ENM_CHANGE).unwrap_or(1),
    );
    Ok(text_input)
}

impl EditorsPanel {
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
        let label = |id, name| control(root, w!("STATIC"), name, id, WINDOW_STYLE::default());
        let header_label = |id, name| {
            control(
                root,
                w!("STATIC"),
                name,
                id,
                WINDOW_STYLE(STATIC_HEADER_STYLE),
            )
        };
        let text_input = create_richedit_input(root)?;
        let image_class = HSTRING::from(IMAGE_VIEW_CLASS);
        let image_view = control(
            root,
            PCWSTR(image_class.as_ptr()),
            w!("Image preview"),
            IMAGE_VIEW,
            WS_TABSTOP,
        )?;

        Ok(Self {
            text_mode: None,
            text_confirm: None,
            suppress_text_change: false,
            pending_text_sync: None,
            text_back: button(TEXT_BACK, w!("Back to files"))?,
            text_title: header_label(TEXT_TITLE, w!(""))?,
            text_dirty: header_label(TEXT_DIRTY, w!("Unsaved"))?,
            text_undo: button(TEXT_UNDO, w!("Undo"))?,
            text_redo: button(TEXT_REDO, w!("Redo"))?,
            text_save: button(TEXT_SAVE, w!("Save file"))?,
            text_banner: label(TEXT_BANNER, w!(""))?,
            text_confirm_primary: button(TEXT_CONFIRM_PRIMARY, w!("Save file"))?,
            text_confirm_secondary: button(TEXT_CONFIRM_SECONDARY, w!("Discard"))?,
            text_confirm_cancel: button(TEXT_CONFIRM_CANCEL, w!("Cancel"))?,
            text_input,
            text_error_label: label(TEXT_ERROR_LABEL, w!(""))?,
            text_error_back: button(TEXT_ERROR_BACK, w!("Back to files"))?,
            text_prev_window: button(TEXT_PREV_WINDOW, w!("Previous"))?,
            text_window_label: label(TEXT_WINDOW_LABEL, w!(""))?,
            text_next_window: button(TEXT_NEXT_WINDOW, w!("Next"))?,

            image_mode: None,
            image_zoom: MIN_ZOOM_PCT,
            image_pan: (0.0, 0.0),
            image_drag_last: None,
            image_focused: false,
            image_back: button(IMAGE_BACK, w!("Back to files"))?,
            image_title: header_label(IMAGE_TITLE, w!(""))?,
            image_rotate_left: button(IMAGE_ROTATE_LEFT, w!("Rotate left 90°"))?,
            image_rotate_right: button(IMAGE_ROTATE_RIGHT, w!("Rotate right 90°"))?,
            image_zoom_out: button(IMAGE_ZOOM_OUT, w!("Zoom out"))?,
            image_zoom_reset: button(IMAGE_ZOOM_RESET, w!("Reset zoom"))?,
            image_zoom_in: button(IMAGE_ZOOM_IN, w!("Zoom in"))?,
            image_view,
            image_status: label(IMAGE_STATUS, w!(""))?,
            image_error_label: label(IMAGE_ERROR_LABEL, w!(""))?,
            image_error_back: button(IMAGE_ERROR_BACK, w!("Back to files"))?,

            settings_open: false,
            settings_back: button(SETTINGS_BACK, w!("Back"))?,
            settings_heading: header_label(SETTINGS_HEADING, w!("Settings"))?,
            settings_theme_label: label(SETTINGS_THEME_LABEL, w!("Appearance · Light theme"))?,
            settings_theme_toggle: button(SETTINGS_THEME_TOGGLE, w!("Switch to Dark theme"))?,
            settings_display_info: label(SETTINGS_DISPLAY_INFO, w!(""))?,
            settings_policy_heading: label(
                SETTINGS_POLICY_HEADING,
                w!("PC access policy (read-only)"),
            )?,
            settings_policy_summary: label(SETTINGS_POLICY_SUMMARY, w!("Not connected"))?,
            settings_policy_note: label(
                SETTINGS_POLICY_NOTE,
                w!(
                    "Transport security (TLS or Trusted HTTP), automatic TLS reset rules, and revoking other PC sessions are managed exclusively on the phone."
                ),
            )?,
            settings_disconnect: button(SETTINGS_DISCONNECT, w!("Disconnect session"))?,
        })
    }

    pub(super) fn overlay_active(&self) -> bool {
        self.text_mode.is_some() || self.image_mode.is_some() || self.settings_open
    }

    pub(super) fn has_unsaved_text(&self) -> bool {
        matches!(self.text_mode, Some(TextMode::Editable { dirty: true, .. }))
            || self.pending_text_sync.is_some()
    }

    pub(super) fn reset_connected_views(&mut self) {
        self.text_mode = None;
        self.text_confirm = None;
        self.pending_text_sync = None;
        self.image_mode = None;
        self.image_zoom = MIN_ZOOM_PCT;
        self.image_pan = (0.0, 0.0);
        self.image_drag_last = None;
    }

    pub(super) fn apply_theme(&self, palette: Palette, font_scale_pct: u16) {
        apply_richedit_style(self.text_input, palette, font_scale_pct);
        self.invalidate_all();
    }

    pub(super) fn invalidate_all(&self) {
        for hwnd in [
            self.text_back,
            self.text_title,
            self.text_dirty,
            self.text_undo,
            self.text_redo,
            self.text_save,
            self.text_banner,
            self.text_confirm_primary,
            self.text_confirm_secondary,
            self.text_confirm_cancel,
            self.text_input,
            self.text_error_label,
            self.text_error_back,
            self.text_prev_window,
            self.text_window_label,
            self.text_next_window,
            self.image_back,
            self.image_title,
            self.image_rotate_left,
            self.image_rotate_right,
            self.image_zoom_out,
            self.image_zoom_reset,
            self.image_zoom_in,
            self.image_view,
            self.image_status,
            self.image_error_label,
            self.image_error_back,
            self.settings_back,
            self.settings_heading,
            self.settings_theme_label,
            self.settings_theme_toggle,
            self.settings_display_info,
            self.settings_policy_heading,
            self.settings_policy_summary,
            self.settings_policy_note,
            self.settings_disconnect,
        ] {
            invalidate(hwnd);
        }
    }

    pub(super) fn place(
        &self,
        rect: windows::Win32::Foundation::RECT,
        area: [i32; 4],
        dpi: u16,
        font_scale_pct: u16,
        connected: bool,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h, button] = area;
        self.place_text_editor(rect, [pad, width, h, button], place);
        self.place_image_viewer(rect, pad, width, h, button, place);
        self.place_settings(rect, area, dpi, font_scale_pct, connected, place);
    }

    fn place_text_header(
        &self,
        area: [i32; 4],
        visible: bool,
        is_editable: bool,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h, _button] = area;
        let is_dirty = self.has_unsaved_text();
        let icon_btn = (h + 4).max(36);
        let gap = pad / 2;
        place(self.text_back, pad, pad, icon_btn, h, visible);
        let actions_total = if is_editable {
            icon_btn * 3 + gap * 2
        } else {
            0
        };
        let dirty_w = if visible && is_editable && is_dirty {
            72
        } else {
            0
        };
        let title_x = pad + icon_btn + pad;
        let title_w = (width - icon_btn - pad - actions_total - dirty_w - pad).max(60);
        place(self.text_title, title_x, pad, title_w, h, visible);
        place(
            self.text_dirty,
            title_x + title_w + gap,
            pad,
            dirty_w,
            h,
            visible && is_editable && is_dirty,
        );

        let right_edge = pad + width;
        place(
            self.text_save,
            right_edge - icon_btn,
            pad,
            icon_btn,
            h,
            visible && is_editable,
        );
        place(
            self.text_redo,
            right_edge - icon_btn * 2 - gap,
            pad,
            icon_btn,
            h,
            visible && is_editable,
        );
        place(
            self.text_undo,
            right_edge - icon_btn * 3 - gap * 2,
            pad,
            icon_btn,
            h,
            visible && is_editable,
        );
    }

    fn place_text_editor(
        &self,
        rect: windows::Win32::Foundation::RECT,
        area: [i32; 4],
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h, button] = area;
        let visible = self.text_mode.is_some() && !self.settings_open;
        let is_editable = matches!(self.text_mode, Some(TextMode::Editable { .. }));
        let is_readonly = matches!(self.text_mode, Some(TextMode::ReadOnly { .. }));
        let is_error = matches!(self.text_mode, Some(TextMode::Error));
        let has_confirm = visible && self.text_confirm.is_some();

        self.place_text_header(area, visible, is_editable, place);

        let mut content_top = pad + h + pad;
        if has_confirm {
            let btn_w = button.min((width - 2 * pad) / 4).max(88);
            place(self.text_banner, pad, content_top, width, h * 2, true);
            let btn_y = content_top + h * 2 + pad / 2;
            let show_secondary = !matches!(
                self.text_confirm,
                Some(TextConfirm::ExternalConflict { deleted: true, .. })
            );
            place(self.text_confirm_primary, pad, btn_y, btn_w, h, true);
            place(
                self.text_confirm_secondary,
                pad + btn_w + pad,
                btn_y,
                btn_w,
                h,
                show_secondary,
            );
            let cancel_x = if show_secondary {
                pad + (btn_w + pad) * 2
            } else {
                pad + btn_w + pad
            };
            place(self.text_confirm_cancel, cancel_x, btn_y, btn_w, h, true);
            content_top = btn_y + h + pad;
        } else if visible && is_readonly {
            place(self.text_banner, pad, content_top, width, h, true);
            place(self.text_confirm_primary, 0, 0, 1, 1, false);
            place(self.text_confirm_secondary, 0, 0, 1, 1, false);
            place(self.text_confirm_cancel, 0, 0, 1, 1, false);
            content_top += h + pad / 2;
        } else {
            place(self.text_banner, 0, 0, 1, 1, false);
            place(self.text_confirm_primary, 0, 0, 1, 1, false);
            place(self.text_confirm_secondary, 0, 0, 1, 1, false);
            place(self.text_confirm_cancel, 0, 0, 1, 1, false);
        }

        let pager_h = if visible && is_readonly { h + pad } else { 0 };
        let input_h = (rect.bottom - content_top - pad - pager_h).max(60);
        place(
            self.text_input,
            pad,
            content_top,
            width,
            input_h,
            visible && (is_editable || is_readonly),
        );

        let err_form = width.min(560);
        let err_left = pad + (width - err_form) / 2;
        place(
            self.text_error_label,
            err_left,
            content_top + pad * 2,
            err_form,
            h * 3,
            visible && is_error,
        );
        place(
            self.text_error_back,
            err_left,
            content_top + pad * 3 + h * 3,
            button,
            h,
            visible && is_error,
        );

        let pager_y = rect.bottom - pad - h;
        place(
            self.text_prev_window,
            pad,
            pager_y,
            button,
            h,
            visible && is_readonly,
        );
        place(
            self.text_window_label,
            pad + button + pad,
            pager_y,
            (width - button * 2 - pad * 2).max(40),
            h,
            visible && is_readonly,
        );
        place(
            self.text_next_window,
            pad + width - button,
            pager_y,
            button,
            h,
            visible && is_readonly,
        );
    }

    fn place_image_viewer(
        &self,
        rect: windows::Win32::Foundation::RECT,
        pad: i32,
        width: i32,
        h: i32,
        button: i32,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let visible = self.image_mode.is_some() && !self.settings_open;
        let is_loaded = matches!(self.image_mode, Some(ImageMode::Loaded { .. }));
        let is_error = matches!(self.image_mode, Some(ImageMode::Error));
        let icon_btn = (h + 4).max(36);
        let gap = pad / 2;
        let show_controls = visible && is_loaded;
        let actions_w = if show_controls {
            icon_btn * 5 + gap * 4 + pad
        } else {
            0
        };

        place(self.image_back, pad, pad, icon_btn, h, visible);
        place(
            self.image_title,
            pad + icon_btn + pad,
            pad,
            (width - icon_btn - pad - actions_w).max(60),
            h,
            visible,
        );

        let right_edge = pad + width;
        place(
            self.image_zoom_in,
            right_edge - icon_btn,
            pad,
            icon_btn,
            h,
            show_controls,
        );
        place(
            self.image_zoom_reset,
            right_edge - icon_btn * 2 - gap,
            pad,
            icon_btn,
            h,
            show_controls,
        );
        place(
            self.image_zoom_out,
            right_edge - icon_btn * 3 - gap * 2,
            pad,
            icon_btn,
            h,
            show_controls,
        );
        place(
            self.image_rotate_right,
            right_edge - icon_btn * 4 - gap * 3,
            pad,
            icon_btn,
            h,
            show_controls,
        );
        place(
            self.image_rotate_left,
            right_edge - icon_btn * 5 - gap * 4,
            pad,
            icon_btn,
            h,
            show_controls,
        );

        let stage_top = pad + h + pad;
        let status_y = rect.bottom - pad - h;
        let stage_h = (status_y - stage_top - pad / 2).max(60);
        place(
            self.image_view,
            pad,
            stage_top,
            width,
            stage_h,
            show_controls,
        );
        place(
            self.image_status,
            pad,
            status_y,
            width,
            h,
            visible && !is_error,
        );

        let err_form = width.min(560);
        let err_left = pad + (width - err_form) / 2;
        place(
            self.image_error_label,
            err_left,
            stage_top + pad * 2,
            err_form,
            h * 3,
            visible && is_error,
        );
        place(
            self.image_error_back,
            err_left,
            stage_top + pad * 3 + h * 3,
            button,
            h,
            visible && is_error,
        );
    }

    fn place_settings(
        &self,
        rect: windows::Win32::Foundation::RECT,
        area: [i32; 4],
        dpi: u16,
        font_scale_pct: u16,
        connected: bool,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let visible = self.settings_open;
        let [pad, width, _h, button] = area;
        let summary_text = read(self.settings_policy_summary);
        let note_text = read(self.settings_policy_note);
        let layout = compute_settings_layout(&SettingsLayoutInput {
            client_height: rect.bottom,
            width,
            pad,
            button,
            dpi,
            font_scale_pct,
            summary_text: &summary_text,
            note_text: &note_text,
        });

        place(
            self.settings_back,
            layout.back[0],
            layout.back[1],
            layout.back[2],
            layout.back[3],
            visible,
        );
        place(
            self.settings_heading,
            layout.heading[0],
            layout.heading[1],
            layout.heading[2],
            layout.heading[3],
            visible,
        );
        place(
            self.settings_theme_label,
            layout.theme_label[0],
            layout.theme_label[1],
            layout.theme_label[2],
            layout.theme_label[3],
            visible,
        );
        place(
            self.settings_theme_toggle,
            layout.theme_toggle[0],
            layout.theme_toggle[1],
            layout.theme_toggle[2],
            layout.theme_toggle[3],
            visible,
        );
        place(
            self.settings_display_info,
            layout.display_info[0],
            layout.display_info[1],
            layout.display_info[2],
            layout.display_info[3],
            visible,
        );
        place(
            self.settings_policy_heading,
            layout.policy_heading[0],
            layout.policy_heading[1],
            layout.policy_heading[2],
            layout.policy_heading[3],
            visible,
        );
        place(
            self.settings_policy_summary,
            layout.policy_summary[0],
            layout.policy_summary[1],
            layout.policy_summary[2],
            layout.policy_summary[3],
            visible,
        );
        place(
            self.settings_policy_note,
            layout.policy_note[0],
            layout.policy_note[1],
            layout.policy_note[2],
            layout.policy_note[3],
            visible,
        );
        place(
            self.settings_disconnect,
            layout.disconnect[0],
            layout.disconnect[1],
            layout.disconnect[2],
            layout.disconnect[3],
            visible && connected,
        );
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
        self.editors.image_mode = None;
        self.editors.settings_open = false;
        self.editors.text_confirm = None;
        self.editors.pending_text_sync = None;
        self.tabs.open = false;
        self.ops.trash_open = false;
        self.list_focused = false;
        let name = entry_name(path);
        text(self.editors.text_title, &format!("{name} · Loading…"));
        self.editors.text_mode = Some(TextMode::Loading);
        self.send_input(Input::OpenText(path.to_owned()));
        self.layout();
        self.background();
    }

    pub(super) fn open_image_viewer(&mut self, path: &str) {
        self.close_active_text_remote();
        self.editors.text_mode = None;
        self.editors.text_confirm = None;
        self.editors.settings_open = false;
        self.tabs.open = false;
        self.ops.trash_open = false;
        self.list_focused = false;
        self.editors.image_zoom = MIN_ZOOM_PCT;
        self.editors.image_pan = (0.0, 0.0);
        let name = entry_name(path);
        text(self.editors.image_title, name);
        text(self.editors.image_status, "Loading image preview…");
        self.editors.image_mode = Some(ImageMode::Loading);
        let (max_w, max_h) = self.image_preview_dimensions();
        self.send_input(Input::OpenImage {
            path: path.to_owned(),
            max_width: max_w,
            max_height: max_h,
        });
        self.layout();
        self.background();
    }

    pub(super) fn toggle_settings(&mut self, open: bool) {
        if open && self.editors.text_mode.is_some() && self.editors.has_unsaved_text() {
            self.request_close_text_editor(CloseTarget::BackToFiles);
            return;
        }
        self.editors.settings_open = open;
        if open {
            self.tabs.open = false;
            self.list_focused = false;
            self.refresh_settings_copy();
        }
        self.layout();
        self.background();
        if open {
            unsafe {
                let _ = SetFocus(Some(self.editors.settings_theme_toggle));
            }
        } else {
            self.restore_list_focus();
        }
    }

    pub(super) fn refresh_settings_copy(&self) {
        let is_dark = self.palette == Palette::DARK;
        text(
            self.editors.settings_theme_label,
            if is_dark {
                "Appearance · Dark theme"
            } else {
                "Appearance · Light theme"
            },
        );
        text(
            self.editors.settings_theme_toggle,
            if is_dark {
                "Switch to Light theme"
            } else {
                "Switch to Dark theme"
            },
        );
        let dpi_pct = u32::from(self.dpi.max(96)).saturating_mul(100) / 96;
        let motion = if self.reduced_motion {
            "Reduced motion on"
        } else {
            "Animations on"
        };
        text(
            self.editors.settings_display_info,
            &format!(
                "Display · {dpi_pct}% DPI · {}% text scale · {motion}",
                self.font_scale_pct
            ),
        );
        let summary = format_policy_summary(self.connected_policy.as_ref());
        text(self.editors.settings_policy_summary, &summary);
    }

    pub(super) fn toggle_palette(&mut self) {
        self.palette = if self.palette == Palette::LIGHT {
            Palette::DARK
        } else {
            Palette::LIGHT
        };
        self.editors.apply_theme(self.palette, self.font_scale_pct);
        self.refresh_settings_copy();
        self.layout();
        self.background();
        invalidate(self.qr_view);
        invalidate(self.editors.image_view);
    }

    fn image_preview_dimensions(&self) -> (u32, u32) {
        let rect = bounds(self.root);
        let w = u32::try_from((rect.right - rect.left).max(640)).unwrap_or(1024);
        let h = u32::try_from((rect.bottom - rect.top).max(480)).unwrap_or(768);
        (w, h)
    }

    fn close_active_text_remote(&mut self) {
        if let Some(TextMode::Editable { document_id, .. }) = &self.editors.text_mode {
            self.send_input(Input::CloseText(document_id.clone()));
        }
    }

    fn set_richedit_text(&mut self, value: &str, read_only: bool) {
        self.editors.suppress_text_change = true;
        send(
            self.editors.text_input,
            EM_SETREADONLY,
            usize::from(read_only),
            0,
        );
        text(self.editors.text_input, &value.replace('\n', "\r\n"));
        apply_richedit_style(self.editors.text_input, self.palette, self.font_scale_pct);
        self.editors.suppress_text_change = false;
    }

    fn sync_text_buttons(&self) {
        if let Some(TextMode::Editable {
            dirty,
            can_undo,
            can_redo,
            ..
        }) = &self.editors.text_mode
        {
            let pending = self.editors.pending_text_sync.is_some();
            let eff_dirty = *dirty || pending;
            let eff_undo = *can_undo || pending;
            let eff_redo = *can_redo && !pending;
            unsafe {
                let _ = EnableWindow(self.editors.text_save, eff_dirty);
                let _ = EnableWindow(self.editors.text_undo, eff_undo);
                let _ = EnableWindow(self.editors.text_redo, eff_redo);
            }
            invalidate(self.editors.text_save);
            invalidate(self.editors.text_undo);
            invalidate(self.editors.text_redo);
        }
    }

    pub(super) fn on_text_input_changed(&mut self) {
        if self.editors.suppress_text_change {
            return;
        }
        if matches!(self.editors.text_mode, Some(TextMode::Editable { .. })) {
            let was_dirty = self.editors.has_unsaved_text();
            self.editors.pending_text_sync = Some(Instant::now());
            self.sync_text_buttons();
            if !was_dirty {
                self.layout();
                self.background();
            }
        }
    }

    pub(super) fn flush_pending_text_sync(&mut self, force: bool) {
        let Some(at) = self.editors.pending_text_sync else {
            return;
        };
        if !force && at.elapsed() < TEXT_SYNC_DEBOUNCE {
            return;
        }
        if let Some(TextMode::Editable { document_id, .. }) = &self.editors.text_mode {
            let content = read_full_text(self.editors.text_input);
            let doc_id = document_id.clone();
            self.editors.pending_text_sync = None;
            self.send_input(Input::UpdateText {
                document_id: doc_id,
                content,
            });
        }
    }

    pub(super) fn handle_text_opened(&mut self, opened: TextOpenUpdate) {
        match opened {
            TextOpenUpdate::Editable {
                document_id,
                snapshot,
                meta,
            } => {
                text(
                    self.editors.text_title,
                    &format!("{}  ·  {}", meta.file_name, meta.subtitle),
                );
                self.editors.pending_text_sync = None;
                self.editors.text_confirm = None;
                let content = snapshot.content.clone();
                self.editors.text_mode = Some(TextMode::Editable {
                    path: snapshot.relative_path,
                    document_id,
                    meta_subtitle: meta.subtitle,
                    dirty: snapshot.is_dirty,
                    can_undo: snapshot.can_undo,
                    can_redo: snapshot.can_redo,
                });
                self.set_richedit_text(&content, false);
                self.sync_text_buttons();
                self.layout();
                self.background();
                unsafe {
                    let _ = SetFocus(Some(self.editors.text_input));
                }
            }
            TextOpenUpdate::ReadOnly {
                document,
                window,
                meta,
            } => {
                text(
                    self.editors.text_title,
                    &format!("{}  ·  {}", meta.file_name, meta.subtitle),
                );
                let banner = meta.read_only_banner.unwrap_or_default();
                let window_label = meta.window_label.unwrap_or_default();
                text(self.editors.text_banner, &banner);
                text(self.editors.text_window_label, &window_label);
                self.editors.text_confirm = None;
                let has_more = window.has_more;
                let content = window.content.clone();
                self.editors.text_mode = Some(TextMode::ReadOnly {
                    path: document.relative_path,
                    window_label,
                    history: Vec::new(),
                    current_offset: window.byte_offset,
                    next_offset: window.next_byte_offset,
                    has_more,
                });
                self.set_richedit_text(&content, true);
                unsafe {
                    let _ = EnableWindow(self.editors.text_prev_window, false);
                    let _ = EnableWindow(self.editors.text_next_window, has_more);
                }
                self.layout();
                self.background();
                unsafe {
                    let _ = SetFocus(Some(self.editors.text_input));
                }
            }
        }
    }

    pub(super) fn handle_text_window(&mut self, update: &TextWindowUpdate) {
        if let Some(TextMode::ReadOnly {
            window_label,
            history,
            current_offset,
            next_offset,
            has_more,
            ..
        }) = &mut self.editors.text_mode
        {
            *current_offset = update.window.byte_offset;
            *next_offset = update.window.next_byte_offset;
            *has_more = update.window.has_more;
            window_label.clone_from(&update.window_label);
            let can_prev = !history.is_empty();
            let can_next = *has_more;
            text(self.editors.text_window_label, &update.window_label);
            self.set_richedit_text(&update.window.content, true);
            unsafe {
                let _ = EnableWindow(self.editors.text_prev_window, can_prev);
                let _ = EnableWindow(self.editors.text_next_window, can_next);
            }
            self.layout();
            self.background();
        }
    }

    pub(super) fn handle_text_updated(
        &mut self,
        snapshot: &TextEditorSnapshot,
        replace_text: bool,
    ) {
        if let Some(TextMode::Editable {
            dirty,
            can_undo,
            can_redo,
            meta_subtitle,
            ..
        }) = &mut self.editors.text_mode
        {
            *dirty = snapshot.is_dirty;
            *can_undo = snapshot.can_undo;
            *can_redo = snapshot.can_redo;
            text(
                self.editors.text_title,
                &format!(
                    "{}  ·  {}",
                    entry_name(&snapshot.relative_path),
                    meta_subtitle
                ),
            );
            if replace_text && self.editors.pending_text_sync.is_none() {
                self.set_richedit_text(&snapshot.content, false);
            }
            self.sync_text_buttons();
            self.layout();
            self.background();
        }
    }

    pub(super) fn handle_text_saved(&mut self, snapshot: &TextEditorSnapshot, close_after: bool) {
        let confirm = self.editors.text_confirm.take();
        self.handle_text_updated(snapshot, false);
        text(self.status, "File saved.");
        if close_after {
            let target = confirm.map_or(CloseTarget::BackToFiles, |item| match item {
                TextConfirm::UnsavedExit { target } => target,
                TextConfirm::ExternalConflict { .. } => CloseTarget::BackToFiles,
            });
            self.close_text_editor_immediately(target);
        }
    }

    pub(super) fn handle_text_conflict(
        &mut self,
        document_id: String,
        deleted: bool,
        close_after: bool,
    ) {
        let file_name = match &self.editors.text_mode {
            Some(TextMode::Editable { path, .. }) => entry_name(path).to_owned(),
            _ => "file".to_owned(),
        };
        let message = if deleted {
            format!(
                "\"{file_name}\" was deleted outside the editor. Save your text as a new file or cancel?"
            )
        } else {
            format!(
                "\"{file_name}\" was modified outside the editor. Overwrite the file on disk or reload the latest version?"
            )
        };
        text(self.editors.text_banner, &message);
        text(self.editors.text_confirm_primary, "Overwrite file");
        text(self.editors.text_confirm_secondary, "Reload from disk");
        self.editors.text_confirm = Some(TextConfirm::ExternalConflict {
            document_id,
            deleted,
            close_after,
        });
        self.layout();
        self.background();
        unsafe {
            let _ = SetFocus(Some(self.editors.text_confirm_primary));
        }
    }

    pub(super) fn handle_text_error(&mut self, file_name: &str, message: &str) {
        text(
            self.editors.text_title,
            &format!("Cannot open \"{file_name}\""),
        );
        text(self.editors.text_error_label, message);
        self.editors.text_confirm = None;
        self.editors.pending_text_sync = None;
        self.editors.text_mode = Some(TextMode::Error);
        self.layout();
        self.background();
        unsafe {
            let _ = SetFocus(Some(self.editors.text_error_back));
        }
    }

    pub(super) fn request_close_text_editor(&mut self, target: CloseTarget) {
        if self.editors.has_unsaved_text() {
            let file_name = match &self.editors.text_mode {
                Some(TextMode::Editable { path, .. }) => entry_name(path).to_owned(),
                _ => "file".to_owned(),
            };
            text(
                self.editors.text_banner,
                &format!("Save changes to \"{file_name}\" before closing?"),
            );
            text(self.editors.text_confirm_primary, "Save file");
            text(self.editors.text_confirm_secondary, "Discard");
            self.editors.text_confirm = Some(TextConfirm::UnsavedExit { target });
            self.layout();
            self.background();
            unsafe {
                let _ = SetFocus(Some(self.editors.text_confirm_primary));
            }
        } else {
            self.close_text_editor_immediately(target);
        }
    }

    fn close_text_editor_immediately(&mut self, target: CloseTarget) {
        self.close_active_text_remote();
        self.editors.text_mode = None;
        self.editors.text_confirm = None;
        self.editors.pending_text_sync = None;
        match target {
            CloseTarget::BackToFiles => {
                self.layout();
                self.background();
                self.restore_list_focus();
            }
            CloseTarget::Disconnect => {
                self.end("Disconnected. Pair again with a new code or QR challenge.");
            }
            CloseTarget::CloseWindow => unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.root);
            },
        }
    }

    pub(super) fn trigger_text_save(&mut self, mode: TextDocumentSaveMode, close_after: bool) {
        self.flush_pending_text_sync(true);
        if let Some(TextMode::Editable { document_id, .. }) = &self.editors.text_mode {
            let doc_id = document_id.clone();
            self.send_input(Input::SaveText {
                document_id: doc_id,
                mode,
                close_after,
            });
        }
    }

    pub(super) fn trigger_text_undo(&mut self) {
        self.flush_pending_text_sync(true);
        if let Some(TextMode::Editable { document_id, .. }) = &self.editors.text_mode {
            let doc_id = document_id.clone();
            self.send_input(Input::UndoText(doc_id));
        }
    }

    pub(super) fn trigger_text_redo(&mut self) {
        self.flush_pending_text_sync(true);
        if let Some(TextMode::Editable { document_id, .. }) = &self.editors.text_mode {
            let doc_id = document_id.clone();
            self.send_input(Input::RedoText(doc_id));
        }
    }

    pub(super) fn handle_image_loaded(&mut self, update: ImageViewUpdate) {
        let notice = update.notice;
        self.editors.image_mode = Some(ImageMode::Loaded {
            path: update.path,
            meta_subtitle: update.meta.subtitle,
            width: update.width,
            height: update.height,
            rgba_bytes: update.rgba_bytes,
        });
        self.update_image_header();
        text(
            self.editors.image_status,
            notice
                .as_deref()
                .unwrap_or("Ready · Use arrows or buttons to rotate and zoom"),
        );
        self.layout();
        self.background();
        invalidate(self.editors.image_view);
        unsafe {
            let _ = SetFocus(Some(self.editors.image_view));
        }
    }

    pub(super) fn handle_image_error(&mut self, file_name: &str, message: &str) {
        text(
            self.editors.image_title,
            &format!("Cannot open \"{file_name}\""),
        );
        text(self.editors.image_error_label, message);
        self.editors.image_mode = Some(ImageMode::Error);
        self.layout();
        self.background();
        unsafe {
            let _ = SetFocus(Some(self.editors.image_error_back));
        }
    }

    pub(super) fn update_image_header(&self) {
        if let Some(ImageMode::Loaded {
            path,
            meta_subtitle,
            ..
        }) = &self.editors.image_mode
        {
            let name = entry_name(path);
            text(
                self.editors.image_title,
                &format!(
                    "{name}  ·  {meta_subtitle}  ·  {}%",
                    self.editors.image_zoom
                ),
            );
            text(
                self.editors.image_view,
                &format!("Image preview of {name}, zoom {}%", self.editors.image_zoom),
            );
        }
    }

    pub(super) fn zoom_image(&mut self, zoom_in: bool) {
        let next = if zoom_in {
            self.editors
                .image_zoom
                .saturating_add(ZOOM_STEP_PCT)
                .min(MAX_ZOOM_PCT)
        } else {
            self.editors
                .image_zoom
                .saturating_sub(ZOOM_STEP_PCT)
                .max(MIN_ZOOM_PCT)
        };
        self.editors.image_zoom = next;
        if next == MIN_ZOOM_PCT {
            self.editors.image_pan = (0.0, 0.0);
        }
        self.update_image_header();
        invalidate(self.editors.image_view);
    }

    pub(super) fn rotate_active_image(&mut self, direction: RotationDirection) {
        let path = match &self.editors.image_mode {
            Some(ImageMode::Loaded { path, .. }) => path.clone(),
            _ => return,
        };
        text(self.editors.image_status, "Rotating and saving…");
        let (max_w, max_h) = self.image_preview_dimensions();
        self.send_input(Input::RotateImage {
            path,
            direction,
            max_width: max_w,
            max_height: max_h,
        });
    }

    pub(super) fn close_image_viewer(&mut self) {
        self.editors.image_mode = None;
        self.editors.image_zoom = MIN_ZOOM_PCT;
        self.editors.image_pan = (0.0, 0.0);
        self.editors.image_drag_last = None;
        self.layout();
        self.background();
        self.restore_list_focus();
    }

    pub(super) fn paint_image(&mut self, hwnd: HWND) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(hwnd, &raw mut ps) };
        let rect = bounds(hwnd);
        if let Some(ImageMode::Loaded {
            width,
            height,
            rgba_bytes,
            ..
        }) = &self.editors.image_mode
            && self
                .drawing
                .render_image(
                    hdc,
                    &rect,
                    self.dpi,
                    self.palette,
                    *width,
                    *height,
                    rgba_bytes,
                    self.editors.image_zoom,
                    self.editors.image_pan,
                    self.editors.image_focused,
                )
                .is_err()
            && let Ok(rebuilt) = Drawing::new()
        {
            self.drawing = rebuilt;
            let _ = self.drawing.render_image(
                hdc,
                &rect,
                self.dpi,
                self.palette,
                *width,
                *height,
                rgba_bytes,
                self.editors.image_zoom,
                self.editors.image_pan,
                self.editors.image_focused,
            );
        }
        unsafe {
            let _ = EndPaint(hwnd, &raw const ps);
        }
    }

    pub(super) fn editors_click(&mut self, id: usize) -> bool {
        match id {
            SETTINGS_OPEN => self.toggle_settings(!self.editors.settings_open),
            SETTINGS_BACK => self.toggle_settings(false),
            SETTINGS_THEME_TOGGLE => self.toggle_palette(),
            SETTINGS_DISCONNECT => {
                self.editors.settings_open = false;
                self.end("Disconnected. Pair again with a new code or QR challenge.");
            }
            TEXT_BACK | TEXT_ERROR_BACK => {
                self.request_close_text_editor(CloseTarget::BackToFiles);
            }
            TEXT_UNDO => self.trigger_text_undo(),
            TEXT_REDO => self.trigger_text_redo(),
            TEXT_SAVE => self.trigger_text_save(TextDocumentSaveMode::StrictRevision, false),
            TEXT_PREV_WINDOW => self.step_text_window(false),
            TEXT_NEXT_WINDOW => self.step_text_window(true),
            TEXT_CONFIRM_PRIMARY => self.confirm_text_primary(),
            TEXT_CONFIRM_SECONDARY => self.confirm_text_secondary(),
            TEXT_CONFIRM_CANCEL => {
                self.editors.text_confirm = None;
                self.layout();
                self.background();
                unsafe {
                    let _ = SetFocus(Some(self.editors.text_input));
                }
            }
            IMAGE_BACK | IMAGE_ERROR_BACK => self.close_image_viewer(),
            IMAGE_ROTATE_LEFT => self.rotate_active_image(RotationDirection::Left90),
            IMAGE_ROTATE_RIGHT => self.rotate_active_image(RotationDirection::Right90),
            IMAGE_ZOOM_OUT => self.zoom_image(false),
            IMAGE_ZOOM_IN => self.zoom_image(true),
            IMAGE_ZOOM_RESET => {
                self.editors.image_zoom = MIN_ZOOM_PCT;
                self.editors.image_pan = (0.0, 0.0);
                self.update_image_header();
                invalidate(self.editors.image_view);
            }
            _ => return false,
        }
        true
    }

    fn step_text_window(&mut self, next: bool) {
        let request = if let Some(TextMode::ReadOnly {
            path,
            history,
            current_offset,
            next_offset,
            has_more,
            ..
        }) = &mut self.editors.text_mode
        {
            if next {
                if *has_more {
                    history.push(*current_offset);
                    Some((path.clone(), *next_offset))
                } else {
                    None
                }
            } else {
                history.pop().map(|prev| (path.clone(), prev))
            }
        } else {
            None
        };
        if let Some((path, offset_bytes)) = request {
            self.send_input(Input::ReadTextWindow { path, offset_bytes });
        }
    }

    fn confirm_text_primary(&mut self) {
        match self.editors.text_confirm.take() {
            Some(TextConfirm::UnsavedExit { target }) => {
                self.editors.text_confirm = Some(TextConfirm::UnsavedExit { target });
                self.trigger_text_save(TextDocumentSaveMode::StrictRevision, true);
            }
            Some(TextConfirm::ExternalConflict {
                document_id,
                close_after,
                ..
            }) => {
                self.send_input(Input::SaveText {
                    document_id,
                    mode: TextDocumentSaveMode::ForceOverwrite,
                    close_after,
                });
            }
            None => {}
        }
    }

    fn confirm_text_secondary(&mut self) {
        match self.editors.text_confirm.take() {
            Some(TextConfirm::UnsavedExit { target }) => {
                self.close_text_editor_immediately(target);
            }
            Some(TextConfirm::ExternalConflict { .. }) => {
                if let Some(TextMode::Editable { path, .. }) = &self.editors.text_mode {
                    let target_path = path.clone();
                    self.open_text_editor(&target_path);
                }
            }
            None => {}
        }
    }
}

fn format_policy_summary(policy: Option<&ConnectedPolicy>) -> String {
    let Some(policy) = policy else {
        return "Status: Not connected\r\nPair with your phone over HTTPS (pinned SHA-256) or Trusted HTTP to view live session details.".to_owned();
    };
    let transport = match policy.transport {
        TransportMode::Https => "HTTPS (pinned SHA-256 certificate)",
        TransportMode::TrustedHttp => "Trusted HTTP (unencrypted — enabled on phone)",
        TransportMode::Invalid => "Unknown",
    };
    let mut lines = vec![
        format!("Status: Connected · Session {}", policy.session_id),
        format!("Phone address: {}", policy.url),
        format!("Transport: {transport}"),
    ];
    if let Some(fingerprint) = &policy.fingerprint {
        lines.push("Pinned TLS SHA-256:".to_owned());
        if fingerprint.len() > 48
            && let (Some(first), Some(second)) = (fingerprint.get(..48), fingerprint.get(48..))
        {
            lines.push(first.to_owned());
            lines.push(second.to_owned());
        } else {
            lines.push(fingerprint.clone());
        }
    }
    lines.join("\r\n")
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

fn wrapped_line_count(text: &str, max_width_px: i32, dpi: u16, font_scale_pct: u16) -> i32 {
    let text_dip =
        i32::from(ROW_STYLE.text) * i32::from(font_scale_pct.max(DEFAULT_FONT_SCALE_PCT)) / 100;
    let avg_char_dip = (text_dip * 11 + 15) / 20;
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

struct SettingsLayoutInput<'a> {
    client_height: i32,
    width: i32,
    pad: i32,
    button: i32,
    dpi: u16,
    font_scale_pct: u16,
    summary_text: &'a str,
    note_text: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
struct SettingsLayout {
    back: [i32; 4],
    heading: [i32; 4],
    theme_label: [i32; 4],
    theme_toggle: [i32; 4],
    display_info: [i32; 4],
    policy_heading: [i32; 4],
    policy_summary: [i32; 4],
    policy_note: [i32; 4],
    disconnect: [i32; 4],
    disconnect_in_header: bool,
}

fn compute_settings_layout(input: &SettingsLayoutInput<'_>) -> SettingsLayout {
    let scale = i32::from(input.font_scale_pct.max(DEFAULT_FONT_SCALE_PCT));
    let line_h = scaled_line_height(input.dpi, input.font_scale_pct);
    let btn_h = scaled_control_height(input.dpi, input.font_scale_pct);
    let label_h = if scale > 100 { line_h } else { btn_h };
    let compact = scale > 100;
    let top_y = if compact {
        (input.pad * 5) / 8
    } else {
        input.pad
    };
    let section_gap = if compact {
        (input.pad * 3) / 8
    } else {
        input.pad * 2
    };
    let item_gap = if compact { input.pad / 4 } else { input.pad };
    let tight_gap = if compact { scale_dpi(2, input.dpi) } else { 0 };
    let scaled_form = scale_dpi(640, input.dpi) * scale / 100;
    let form = input
        .width
        .min(scaled_form)
        .max(scale_dpi(260, input.dpi).min(input.width));
    let left = input.pad + (input.width - form) / 2;
    let icon_btn = (btn_h + scale_dpi(4, input.dpi)).max(scale_dpi(36, input.dpi));
    let toggle_w = ((input.button * 2 + scale_dpi(24, input.dpi)) * scale / 100)
        .min(form)
        .max(scale_dpi(200, input.dpi).min(form));

    let summary_lines =
        wrapped_line_count(input.summary_text, form, input.dpi, input.font_scale_pct);
    let note_lines = wrapped_line_count(input.note_text, form, input.dpi, input.font_scale_pct);
    let block_pad = scale_dpi(4, input.dpi);
    let summary_h = if compact {
        summary_lines * line_h + block_pad
    } else {
        (summary_lines * line_h + block_pad).max(btn_h * 5)
    };
    let note_h = if compact {
        note_lines * line_h + block_pad
    } else {
        (note_lines * line_h + block_pad).max(btn_h * 2)
    };

    let mut y = top_y + btn_h + section_gap;
    let theme_label = [left, y, form, label_h];
    y += label_h + tight_gap;
    let theme_toggle = [left, y, toggle_w, btn_h];
    y += btn_h + item_gap;
    let display_info = [left, y, form, label_h];
    y += label_h + section_gap;
    let policy_heading = [left, y, form, label_h];
    y += label_h + tight_gap;
    let policy_summary = [left, y, form, summary_h];
    y += summary_h + item_gap;
    let policy_note = [left, y, form, note_h];
    let disconnect_y = y + note_h + item_gap;

    let disconnect_in_header = disconnect_y + btn_h > input.client_height - (input.pad / 4);
    let header_disconnect_w = toggle_w.min((input.width - icon_btn - input.pad * 3).max(80));
    let heading_w = if disconnect_in_header {
        (input.width - icon_btn - input.pad * 2 - header_disconnect_w).max(60)
    } else {
        (input.width - icon_btn - input.pad).max(60)
    };
    let disconnect = if disconnect_in_header {
        [
            input.pad + input.width - header_disconnect_w,
            top_y,
            header_disconnect_w,
            btn_h,
        ]
    } else {
        [left, disconnect_y, toggle_w, btn_h]
    };

    SettingsLayout {
        back: [input.pad, top_y, icon_btn, btn_h],
        heading: [input.pad + icon_btn + input.pad, top_y, heading_w, btn_h],
        theme_label,
        theme_toggle,
        display_info,
        policy_heading,
        policy_summary,
        policy_note,
        disconnect,
        disconnect_in_header,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected_policy_summary() -> String {
        format_policy_summary(Some(&ConnectedPolicy {
            url: "https://192.168.1.73:8443".to_owned(),
            transport: TransportMode::Https,
            fingerprint: Some(
                "91:AA:99:BD:54:AC:88:E8:48:CC:A6:2A:A9:0A:96:2F:6E:A9:E2:6F:F4:E7:CC:D4:14:7E:13:B9:2A:2B:3F:EF"
                    .to_owned(),
            ),
            session_id: "pc-91fa511bcd0440dd00e17232ada77ac7".to_owned(),
        }))
    }

    fn policy_note_text() -> &'static str {
        "Transport security (TLS or Trusted HTTP), automatic TLS reset rules, and revoking other PC sessions are managed exclusively on the phone."
    }

    fn assert_vertical_stack_non_overlapping(rects: &[[i32; 4]]) {
        for pair in rects.windows(2) {
            if let [upper, lower] = pair {
                assert!(
                    upper[1] + upper[3] <= lower[1],
                    "overlapping rects: upper={upper:?} lower={lower:?}"
                );
            }
        }
    }

    #[test]
    fn settings_layout_fits_connected_tls_summary_and_note_at_100_150_and_200_scale() {
        let summary = connected_policy_summary();
        let note = policy_note_text();

        for (client_w, client_h, dpi, font_scale_pct, expect_header_disconnect) in [
            (824, 611, 96_u16, 100_u16, false),
            (824, 611, 96_u16, 150_u16, false),
            (1236, 916, 144_u16, 100_u16, false),
            (824, 611, 96_u16, 200_u16, true),
        ] {
            let pad = scale_dpi(i32::from(ROW_STYLE.gutter), dpi);
            let width = client_w - pad * 2;
            let button = scale_dpi(124, dpi)
                .min((width - pad) / 5)
                .max(scale_dpi(76, dpi));
            let layout = compute_settings_layout(&SettingsLayoutInput {
                client_height: client_h,
                width,
                pad,
                button,
                dpi,
                font_scale_pct,
                summary_text: &summary,
                note_text: note,
            });
            let line_h = scaled_line_height(dpi, font_scale_pct);
            let summary_lines =
                wrapped_line_count(&summary, layout.policy_summary[2], dpi, font_scale_pct);
            let note_lines = wrapped_line_count(note, layout.policy_note[2], dpi, font_scale_pct);

            assert!(layout.policy_summary[3] >= summary_lines * line_h);
            assert!(layout.policy_note[3] >= note_lines * line_h);
            assert_eq!(layout.disconnect_in_header, expect_header_disconnect);
            assert!(layout.disconnect[1] + layout.disconnect[3] <= client_h);

            if layout.disconnect_in_header {
                assert!(layout.heading[0] + layout.heading[2] <= layout.disconnect[0]);
                assert_vertical_stack_non_overlapping(&[
                    layout.heading,
                    layout.theme_label,
                    layout.theme_toggle,
                    layout.display_info,
                    layout.policy_heading,
                    layout.policy_summary,
                    layout.policy_note,
                ]);
            } else {
                assert_vertical_stack_non_overlapping(&[
                    layout.heading,
                    layout.theme_label,
                    layout.theme_toggle,
                    layout.display_info,
                    layout.policy_heading,
                    layout.policy_summary,
                    layout.policy_note,
                    layout.disconnect,
                ]);
            }
        }
    }
}
