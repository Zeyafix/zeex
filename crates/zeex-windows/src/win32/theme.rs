use super::drawing::{ButtonVisual, Drawing};
use super::{App, BACK, EXIT, PAIR, PAIR_QR, bounds, editors, navigation, operations, read};
use windows::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{
        DC_BRUSH, FillRect, GetStockObject, HBRUSH, HDC, SetBkColor, SetDCBrushColor, SetTextColor,
    },
    UI::{
        Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED},
        WindowsAndMessaging::{
            MINMAXINFO, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DRAWITEM,
            WM_ERASEBKGND, WM_GETMINMAXINFO,
        },
    },
};
use zeex_ui::{ActionIcon, DEFAULT_FONT_SCALE_PCT, Palette, ROW_STYLE};

pub(super) fn bgr(rgb: u32) -> COLORREF {
    let [_, r, g, b] = rgb.to_be_bytes();
    COLORREF(u32::from_le_bytes([r, g, b, 0]))
}

fn brush(dc: HDC, background: u32, foreground: u32) -> HBRUSH {
    unsafe {
        SetBkColor(dc, bgr(background));
        SetDCBrushColor(dc, bgr(background));
        SetTextColor(dc, bgr(foreground));
        HBRUSH(GetStockObject(DC_BRUSH).0)
    }
}

fn button_icon_spec(id: usize, raw_text: &str, dark: bool) -> (Option<ActionIcon>, bool) {
    match id {
        BACK => (Some(ActionIcon::ArrowUp), true),
        EXIT => (Some(ActionIcon::LogOut), true),
        editors::SETTINGS_OPEN => (Some(ActionIcon::Settings), true),
        operations::TRASH_OPEN => (Some(ActionIcon::Trash), true),
        editors::TEXT_BACK
        | editors::IMAGE_BACK
        | editors::SETTINGS_BACK
        | operations::TRASH_BACK => (Some(ActionIcon::ArrowLeft), true),
        editors::TEXT_UNDO => (Some(ActionIcon::Undo), true),
        editors::TEXT_REDO => (Some(ActionIcon::Redo), true),
        editors::TEXT_SAVE => (Some(ActionIcon::Save), true),
        editors::IMAGE_ROTATE_LEFT => (Some(ActionIcon::RotateCcw), true),
        editors::IMAGE_ROTATE_RIGHT => (Some(ActionIcon::RotateCw), true),
        editors::IMAGE_ZOOM_OUT => (Some(ActionIcon::ZoomOut), true),
        editors::IMAGE_ZOOM_RESET => (Some(ActionIcon::ZoomReset), true),
        editors::IMAGE_ZOOM_IN => (Some(ActionIcon::ZoomIn), true),
        navigation::EARLIER => (Some(ActionIcon::ChevronLeft), true),
        navigation::LATER => (Some(ActionIcon::ChevronRight), true),
        PAIR => {
            let icon = if raw_text == "Cancel" {
                ActionIcon::Clear
            } else {
                ActionIcon::KeyRound
            };
            (Some(icon), false)
        }
        PAIR_QR => (Some(ActionIcon::QrCode), false),
        editors::SETTINGS_THEME_TOGGLE => {
            let icon = if dark {
                ActionIcon::Sun
            } else {
                ActionIcon::Moon
            };
            (Some(icon), false)
        }
        editors::SETTINGS_DISCONNECT => (Some(ActionIcon::LogOut), false),
        navigation::NEW => (Some(ActionIcon::FolderPlus), false),
        navigation::RESTORE | operations::UNDO_BTN => (Some(ActionIcon::Undo), false),
        operations::TRASH_EMPTY => (Some(ActionIcon::Trash), false),
        _ if (navigation::CLOSE..operations::TRASH_OPEN).contains(&id)
            || (operations::TRASH_DELETE..operations::TRASH_DELETE + 10).contains(&id) =>
        {
            (Some(ActionIcon::Clear), true)
        }
        _ if (operations::TRASH_RESTORE..operations::TRASH_DELETE).contains(&id) => {
            (Some(ActionIcon::Undo), false)
        }
        _ if id == operations::UNDO_DISMISS && raw_text == "Dismiss" => {
            (Some(ActionIcon::Clear), true)
        }
        _ => (None, false),
    }
}

fn button_colors(
    id: usize,
    item_state: u32,
    theme: Palette,
    tabs: &navigation::TabBar,
    crumb: bool,
    tile: bool,
) -> (u32, u32, Option<u32>) {
    let disabled = item_state & ODS_DISABLED.0 != 0;
    let trash_del = (operations::TRASH_DELETE..operations::TRASH_DELETE + 10).contains(&id);
    let danger_btn = id == operations::TRASH_EMPTY
        || id == operations::CONFLICT_OVERWRITE
        || id == editors::SETTINGS_DISCONNECT
        || id == EXIT
        || trash_del;
    let primary_btn = id == PAIR
        || id == operations::PROMPT_OK
        || id == editors::TEXT_SAVE
        || id == editors::TEXT_CONFIRM_PRIMARY;
    let secondary_accent = id == PAIR_QR || id == editors::SETTINGS_THEME_TOGGLE;
    let neutral_icon = id == editors::SETTINGS_OPEN
        || id == editors::TEXT_BACK
        || id == editors::IMAGE_BACK
        || id == editors::SETTINGS_BACK
        || id == operations::TRASH_BACK
        || id == operations::TRASH_OPEN;

    if item_state & ODS_SELECTED.0 != 0 {
        (theme.folder, theme.surface, None)
    } else if disabled {
        (theme.surface, theme.muted, None)
    } else if primary_btn {
        (theme.action, theme.surface, None)
    } else if secondary_accent {
        (theme.folder, theme.surface, None)
    } else if danger_btn {
        (theme.surface, theme.danger, None)
    } else if crumb && tabs.is_current(id) {
        (theme.surface, theme.folder, None)
    } else if tile && tabs.is_current(id) {
        (theme.selected, theme.ink, Some(theme.divider))
    } else if tile {
        (theme.surface, theme.ink, Some(theme.divider))
    } else if neutral_icon {
        (theme.surface, theme.ink, None)
    } else {
        (theme.surface, theme.action, None)
    }
}

impl App {
    fn draw_button(&mut self, item: &DRAWITEMSTRUCT) {
        let id = item.CtlID as usize;
        let crumb = (navigation::CRUMB..navigation::TILE).contains(&id);
        let tile = (navigation::TILE..operations::TRASH_OPEN).contains(&id);
        let trash_res = (operations::TRASH_RESTORE..operations::TRASH_DELETE).contains(&id);
        let raw_text = read(item.hwndItem);
        let dark = self.palette == Palette::DARK;
        let (icon, icon_only) = button_icon_spec(id, &raw_text, dark);
        let (background, foreground, border) =
            button_colors(id, item.itemState.0, self.palette, &self.tabs, crumb, tile);
        let caption = if icon_only {
            None
        } else if crumb && id != navigation::CRUMB {
            Some(format!("›   {raw_text}"))
        } else if trash_res {
            Some("Restore".to_owned())
        } else {
            Some(raw_text)
        };
        let font_size = u16::try_from(
            u32::from(ROW_STYLE.text) * u32::from(self.font_scale_pct.max(DEFAULT_FONT_SCALE_PCT))
                / 100,
        )
        .unwrap_or(16)
        .clamp(12, 24);
        let visual = ButtonVisual {
            background,
            foreground,
            border,
            focus_color: (item.itemState.0 & ODS_FOCUS.0 != 0).then_some(self.palette.folder),
            icon,
            label: caption.as_deref(),
            align_left: crumb,
            font_size,
        };
        if self
            .drawing
            .render_button(item.hDC, &item.rcItem, self.dpi, self.palette, &visual)
            .is_err()
            && let Ok(rebuilt) = Drawing::new()
        {
            self.drawing = rebuilt;
            let _ =
                self.drawing
                    .render_button(item.hDC, &item.rcItem, self.dpi, self.palette, &visual);
        }
    }

    pub(super) fn chrome(&mut self, hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        let dc = HDC(w.0 as *mut _);
        let palette = self.palette;
        match msg {
            WM_GETMINMAXINFO if l.0 != 0 => unsafe {
                let limits = &mut *(l.0 as *mut MINMAXINFO);
                limits.ptMinTrackSize.x = self.scale(456);
                limits.ptMinTrackSize.y = self.scale(512);
            },
            WM_ERASEBKGND => unsafe {
                FillRect(dc, &bounds(hwnd), brush(dc, palette.surface, palette.ink));
            },
            WM_CTLCOLORSTATIC => {
                let color = if self.folder.is_some() {
                    palette.folder
                } else {
                    palette.ink
                };
                return Some(LRESULT(brush(dc, palette.surface, color).0 as isize));
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORBTN => {
                return Some(LRESULT(brush(dc, palette.surface, palette.ink).0 as isize));
            }
            WM_DRAWITEM if l.0 != 0 => {
                let item = unsafe { *(l.0 as *const DRAWITEMSTRUCT) };
                self.draw_button(&item);
            }
            _ => return None,
        }
        Some(LRESULT(1))
    }
}
