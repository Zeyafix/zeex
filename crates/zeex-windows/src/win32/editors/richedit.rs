use windows::Win32::{
    Foundation::HWND,
    System::LibraryLoader::LoadLibraryW,
    UI::{
        Controls::{
            EM_GETFIRSTVISIBLELINE, EM_GETSEL, EM_LINESCROLL, EM_SETREADONLY, EM_SETSEL,
            RichEdit::{
                CFM_COLOR, CFM_FACE, CFM_SIZE, CHARFORMATW, EM_EXLIMITTEXT, EM_SETBKGNDCOLOR,
                EM_SETCHARFORMAT, EM_SETEVENTMASK, ENM_CHANGE, MSFTEDIT_CLASS, SCF_ALL,
                SCF_DEFAULT,
            },
        },
        WindowsAndMessaging::{
            ES_AUTOVSCROLL, ES_MULTILINE, ES_WANTRETURN, GetWindowTextLengthW, GetWindowTextW,
            WINDOW_STYLE, WS_BORDER, WS_TABSTOP, WS_VSCROLL,
        },
    },
};
use windows::core::{Result, w};
use zeex_ui::{DEFAULT_FONT_SCALE_PCT, Palette};

use super::super::theme::bgr;
use super::super::{control, send, text};

const MAX_RICHEDIT_LIMIT: usize = 4 * 1024 * 1024;

pub(in crate::win32) fn init_richedit() {
    unsafe {
        let _ = LoadLibraryW(w!("Msftedit.dll"));
    }
}

pub(super) fn create_richedit_input(root: HWND, id: usize) -> Result<HWND> {
    let text_input = control(
        root,
        MSFTEDIT_CLASS,
        w!(""),
        id,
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

pub(super) fn read_full_text(hwnd: HWND) -> String {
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

pub(super) fn apply_richedit_style(hwnd: HWND, palette: Palette, font_scale_pct: u16) {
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

pub(super) fn set_richedit_content(
    hwnd: HWND,
    value: &str,
    read_only: bool,
    palette: Palette,
    font_scale_pct: u16,
) {
    send(hwnd, EM_SETREADONLY, usize::from(read_only), 0);
    text(hwnd, &value.replace('\n', "\r\n"));
    apply_richedit_style(hwnd, palette, font_scale_pct);
}

pub(super) fn get_richedit_selection(hwnd: HWND) -> (u32, u32) {
    let mut start = 0_u32;
    let mut end = 0_u32;
    send(
        hwnd,
        EM_GETSEL,
        (&raw mut start) as usize,
        (&raw mut end) as isize,
    );
    (start, end)
}

pub(super) fn set_richedit_selection(hwnd: HWND, start: u32, end: u32) {
    send(
        hwnd,
        EM_SETSEL,
        usize::try_from(start).unwrap_or(0),
        isize::try_from(end).unwrap_or(0),
    );
}

pub(super) fn get_richedit_first_visible_line(hwnd: HWND) -> i32 {
    i32::try_from(send(hwnd, EM_GETFIRSTVISIBLELINE, 0, 0)).unwrap_or(0)
}

pub(super) fn scroll_richedit_to_line(hwnd: HWND, target_line: i32) {
    let current = get_richedit_first_visible_line(hwnd);
    let delta = target_line.saturating_sub(current);
    if delta != 0 {
        send(hwnd, EM_LINESCROLL, 0, isize::try_from(delta).unwrap_or(0));
    }
}
