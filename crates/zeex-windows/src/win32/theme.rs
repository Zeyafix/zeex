use super::{App, PAIR, PAIR_QR, bounds, editors, navigation, operations, read};
use windows::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{
        DC_BRUSH, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
        DrawFocusRect, DrawTextW, FillRect, GetStockObject, HBRUSH, HDC, SetBkColor,
        SetDCBrushColor, SetTextColor,
    },
    UI::{
        Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED},
        WindowsAndMessaging::{
            MINMAXINFO, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DRAWITEM,
            WM_ERASEBKGND, WM_GETMINMAXINFO,
        },
    },
};
use zeex_ui::Palette;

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

fn button(item: &DRAWITEMSTRUCT, theme: Palette, tabs: &navigation::TabBar) {
    let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
    let id = item.CtlID as usize;
    let crumb = (navigation::CRUMB..navigation::TILE).contains(&id);
    let tile = (navigation::TILE..operations::TRASH_OPEN).contains(&id);
    let trash_del = (operations::TRASH_DELETE..operations::TRASH_DELETE + 10).contains(&id);
    let trash_res = (operations::TRASH_RESTORE..operations::TRASH_DELETE).contains(&id);
    let danger_btn = id == operations::TRASH_EMPTY
        || id == operations::CONFLICT_OVERWRITE
        || id == editors::SETTINGS_DISCONNECT
        || trash_del;
    let primary_btn = id == PAIR
        || id == operations::PROMPT_OK
        || id == editors::TEXT_SAVE
        || id == editors::TEXT_CONFIRM_PRIMARY;
    let secondary_accent = id == PAIR_QR || id == editors::SETTINGS_THEME_TOGGLE;
    let (background, foreground) = if item.itemState.0 & ODS_SELECTED.0 != 0 {
        (theme.folder, theme.surface)
    } else if disabled {
        (theme.surface, theme.muted)
    } else if primary_btn {
        (theme.action, theme.surface)
    } else if secondary_accent {
        (theme.folder, theme.surface)
    } else if danger_btn {
        (theme.surface, theme.danger)
    } else if crumb && tabs.is_current(id) {
        (theme.surface, theme.folder)
    } else if tile && tabs.is_current(id) {
        (theme.selected, theme.ink)
    } else {
        (theme.surface, theme.action)
    };
    let mut rect = item.rcItem;
    let dc = item.hDC;
    let align = if crumb { DT_LEFT } else { DT_CENTER };
    let caption = match id {
        _ if crumb && id != navigation::CRUMB => format!("›   {}", read(item.hwndItem)),
        _ if (navigation::CLOSE..operations::TRASH_OPEN).contains(&id) || trash_del => {
            "×".to_owned()
        }
        _ if trash_res => "Restore".to_owned(),
        navigation::EARLIER => "‹".to_owned(),
        navigation::LATER => "›".to_owned(),
        _ => read(item.hwndItem),
    };
    let mut label = caption.encode_utf16().collect::<Vec<_>>();
    unsafe {
        FillRect(dc, &raw const rect, brush(dc, background, foreground));
        DrawTextW(
            dc,
            &mut label,
            &raw mut rect,
            align | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        if item.itemState.0 & ODS_FOCUS.0 != 0 {
            let _ = DrawFocusRect(dc, &raw const rect);
        }
    }
}

impl App {
    pub(super) fn chrome(&self, hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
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
            WM_DRAWITEM if l.0 != 0 => unsafe {
                button(&*(l.0 as *const DRAWITEMSTRUCT), palette, &self.tabs);
            },
            _ => return None,
        }
        Some(LRESULT(1))
    }
}
