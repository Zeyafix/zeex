use std::cell::RefCell;

use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    Graphics::Gdi::InvalidateRect,
    System::LibraryLoader::LoadLibraryW,
    UI::{
        Controls::{
            EM_GETFIRSTVISIBLELINE, EM_GETSEL, EM_LINESCROLL, EM_POSFROMCHAR, EM_SCROLLCARET,
            EM_SETREADONLY, EM_SETSEL,
            RichEdit::{
                CFE_EFFECTS, CFM_BACKCOLOR, CFM_COLOR, CFM_FACE, CFM_SIZE, CHARFORMAT2W,
                CHARFORMATW, CHARRANGE, EM_EXLIMITTEXT, EM_EXSETSEL, EM_GETSCROLLPOS,
                EM_HIDESELECTION, EM_SETBKGNDCOLOR, EM_SETCHARFORMAT, EM_SETEVENTMASK,
                EM_SETSCROLLPOS, ENM_CHANGE, MSFTEDIT_CLASS, SCF_ALL, SCF_DEFAULT, SCF_SELECTION,
            },
        },
        HiDpi::GetDpiForWindow,
        WindowsAndMessaging::{
            CallWindowProcW, ES_AUTOVSCROLL, ES_MULTILINE, ES_WANTRETURN, GWLP_WNDPROC,
            GetClientRect, GetScrollInfo, GetWindowTextLengthW, GetWindowTextW, KillTimer,
            SB_THUMBPOSITION, SB_THUMBTRACK, SB_VERT, SCROLLBAR_COMMAND, SCROLLINFO, SIF_PAGE,
            SIF_POS, SIF_RANGE, SIF_TRACKPOS, SPI_GETWHEELSCROLLLINES,
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetTimer, SetWindowLongPtrW,
            SystemParametersInfoW, WINDOW_STYLE, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN,
            WM_MOUSEWHEEL, WM_SETREDRAW, WM_SIZE, WM_TIMER, WM_VSCROLL, WNDPROC, WS_BORDER,
            WS_TABSTOP, WS_VSCROLL,
        },
    },
};
use windows::core::{Result, w};
use zeex_core::TextSearchMatch;
use zeex_ui::{
    DEFAULT_FONT_SCALE_PCT, Palette, SearchHighlightPalette, clamp_scroll_offset,
    step_inertial_scroll,
};

use super::super::list::read_reduced_motion;
use super::super::theme::bgr;
use super::super::{control, send, text};

const MAX_RICHEDIT_LIMIT: usize = 4 * 1024 * 1024;
const SCROLL_TIMER_ID: usize = 0x5A45;
const SCROLL_TIMER_INTERVAL_MS: u32 = 16;
const MK_CONTROL_FLAG: usize = 0x0008;
const WHEEL_DELTA_UNITS: f32 = 120.0;
const WHEEL_PAGESCROLL: u32 = u32::MAX;

struct RichEditScrollState {
    hwnd: isize,
    orig_proc: WNDPROC,
    target_y: Option<f32>,
    line_px: i32,
    reduced_motion: bool,
    timer_active: bool,
}

impl Default for RichEditScrollState {
    fn default() -> Self {
        Self {
            hwnd: 0,
            orig_proc: None,
            target_y: None,
            line_px: 18,
            reduced_motion: false,
            timer_active: false,
        }
    }
}

thread_local! {
    static RICHEDIT_SCROLL: RefCell<RichEditScrollState> = RefCell::new(RichEditScrollState::default());
}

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
    install_scroll_subclass(text_input);
    Ok(text_input)
}

fn install_scroll_subclass(hwnd: HWND) {
    let prev = unsafe {
        SetWindowLongPtrW(
            hwnd,
            GWLP_WNDPROC,
            (richedit_scroll_proc as *const () as usize).cast_signed(),
        )
    };
    let orig_proc: WNDPROC = if prev == 0 {
        None
    } else {
        unsafe { std::mem::transmute::<isize, WNDPROC>(prev) }
    };
    let reduced = read_reduced_motion();
    RICHEDIT_SCROLL.with(|cell| {
        let mut state = cell.borrow_mut();
        state.hwnd = hwnd.0 as isize;
        state.orig_proc = orig_proc;
        state.target_y = None;
        state.reduced_motion = reduced;
        state.timer_active = false;
    });
}

fn scroll_metrics(hwnd: HWND) -> (i32, i32, i32, i32) {
    let mut info = SCROLLINFO {
        cbSize: u32::try_from(size_of::<SCROLLINFO>()).unwrap_or_default(),
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_TRACKPOS,
        ..Default::default()
    };
    let ok = unsafe { GetScrollInfo(hwnd, SB_VERT, &raw mut info).is_ok() };
    if !ok {
        return (0, 0, 0, 0);
    }
    let content = (info.nMax.saturating_sub(info.nMin).saturating_add(1)).max(0);
    let page = i32::try_from(info.nPage).unwrap_or(0).max(0);
    let max_y = content.saturating_sub(page).max(0);
    (content, page, max_y, info.nTrackPos)
}

pub(super) fn get_richedit_scroll_pos(hwnd: HWND) -> POINT {
    let mut pt = POINT::default();
    send(hwnd, EM_GETSCROLLPOS, 0, (&raw mut pt) as isize);
    pt
}

#[cfg(test)]
pub(in crate::win32) fn get_richedit_scroll_y(hwnd: HWND) -> i32 {
    get_richedit_scroll_pos(hwnd).y
}

#[cfg(test)]
pub(in crate::win32) fn get_richedit_max_scroll_y(hwnd: HWND) -> i32 {
    scroll_metrics(hwnd).2
}

pub(super) fn set_richedit_scroll_y(hwnd: HWND, target_y: i32) {
    let (_, _, max_y, _) = scroll_metrics(hwnd);
    let clamped = target_y.clamp(0, max_y);
    let mut pt = get_richedit_scroll_pos(hwnd);
    pt.y = clamped;
    send(hwnd, EM_SETSCROLLPOS, 0, (&raw const pt) as isize);
    let actual_y = get_richedit_scroll_pos(hwnd).y;
    if max_y > 0 && clamped > actual_y.saturating_add(32) {
        let len = unsafe { GetWindowTextLengthW(hwnd) };
        if len > 0 {
            let (sel_start, sel_end) = get_richedit_selection(hwnd);
            let probe_cp = usize::try_from(i64::from(clamped) * i64::from(len) / i64::from(max_y))
                .unwrap_or(0)
                .min(usize::try_from(len).unwrap_or(0));
            send(
                hwnd,
                EM_SETSEL,
                probe_cp,
                isize::try_from(probe_cp).unwrap_or(0),
            );
            send(hwnd, EM_SCROLLCARET, 0, 0);
            set_richedit_selection(hwnd, sel_start, sel_end);
            let (_, _, refreshed_max, _) = scroll_metrics(hwnd);
            pt.y = target_y.clamp(0, refreshed_max);
            send(hwnd, EM_SETSCROLLPOS, 0, (&raw const pt) as isize);
        }
    }
}

pub(super) fn clamp_richedit_scroll(hwnd: HWND) {
    let (content, page, max_y, _) = scroll_metrics(hwnd);
    let mut pt = get_richedit_scroll_pos(hwnd);
    let clamped = if max_y <= 0 {
        0
    } else {
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
        let c = clamp_scroll_offset(pt.y as f32, content as f32, page as f32).round() as i32;
        c.clamp(0, max_y)
    };
    if clamped != pt.y {
        pt.y = clamped;
        send(hwnd, EM_SETSCROLLPOS, 0, (&raw const pt) as isize);
    }
    RICHEDIT_SCROLL.with(|cell| {
        let mut state = cell.borrow_mut();
        if state.hwnd == hwnd.0 as isize
            && let Some(target) = state.target_y
        {
            #[allow(clippy::cast_precision_loss)]
            let clamped_target = clamp_scroll_offset(target, content as f32, page as f32);
            state.target_y = Some(clamped_target);
        }
    });
}

pub(super) fn cancel_richedit_inertia(hwnd: HWND) {
    let stop_timer = RICHEDIT_SCROLL.with(|cell| {
        let mut state = cell.borrow_mut();
        if state.hwnd != hwnd.0 as isize {
            return false;
        }
        state.target_y = None;
        let was_active = state.timer_active;
        state.timer_active = false;
        was_active
    });
    if stop_timer {
        unsafe {
            let _ = KillTimer(Some(hwnd), SCROLL_TIMER_ID);
        }
    }
}

pub(super) fn scroll_richedit_page(hwnd: HWND, down: bool) {
    cancel_richedit_inertia(hwnd);
    let (_, page, max_y, _) = scroll_metrics(hwnd);
    let step = (page * 9 / 10).max(24);
    let current = get_richedit_scroll_pos(hwnd).y;
    let target = if down {
        current.saturating_add(step).min(max_y)
    } else {
        current.saturating_sub(step).max(0)
    };
    set_richedit_scroll_y(hwnd, target);
}

pub(super) fn scroll_richedit_to_edge(hwnd: HWND, bottom: bool) {
    cancel_richedit_inertia(hwnd);
    if bottom {
        send(hwnd, EM_SETSEL, usize::MAX, -1);
        send(hwnd, EM_SCROLLCARET, 0, 0);
    } else {
        send(hwnd, EM_SETSEL, 0, 0);
        send(hwnd, EM_SCROLLCARET, 0, 0);
        set_richedit_scroll_y(hwnd, 0);
    }
}

fn read_wheel_scroll_lines() -> u32 {
    let mut lines = 3_u32;
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETWHEELSCROLLLINES,
            0,
            Some((&raw mut lines).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS::default(),
        );
    }
    lines.max(1)
}

fn handle_richedit_wheel(hwnd: HWND, w: WPARAM) -> bool {
    if (w.0 & MK_CONTROL_FLAG) != 0 {
        cancel_richedit_inertia(hwnd);
        return false;
    }
    let raw_delta = u16::try_from((w.0 >> 16) & 0xffff)
        .unwrap_or_default()
        .cast_signed();
    if raw_delta == 0 {
        return true;
    }
    let (content, page, max_y, _) = scroll_metrics(hwnd);
    if max_y <= 0 {
        return true;
    }
    let wheel_lines = read_wheel_scroll_lines();
    let (line_px, reduced, base_target) = RICHEDIT_SCROLL.with(|cell| {
        let state = cell.borrow();
        (state.line_px.max(12), state.reduced_motion, state.target_y)
    });
    let current = get_richedit_scroll_pos(hwnd);
    #[allow(clippy::cast_precision_loss)]
    let notch_px = if wheel_lines == WHEEL_PAGESCROLL {
        (page.max(line_px)) as f32
    } else {
        (wheel_lines.min(20) as f32) * (line_px as f32)
    };
    let delta_px = -(f32::from(raw_delta) / WHEEL_DELTA_UNITS) * notch_px;
    #[allow(clippy::cast_precision_loss)]
    let start_y = base_target.unwrap_or(current.y as f32);
    #[allow(clippy::cast_precision_loss)]
    let next_target = clamp_scroll_offset(start_y + delta_px, content as f32, page as f32);
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let (stepped, remaining) = step_inertial_scroll(current.y as f32, next_target, reduced);
    #[allow(clippy::cast_possible_truncation)]
    set_richedit_scroll_y(hwnd, stepped.round() as i32);
    let need_timer = RICHEDIT_SCROLL.with(|cell| {
        let mut state = cell.borrow_mut();
        if remaining {
            state.target_y = Some(next_target);
            if !state.timer_active {
                state.timer_active = true;
                return Some(true);
            }
            None
        } else {
            state.target_y = None;
            let was_active = state.timer_active;
            state.timer_active = false;
            if was_active { Some(false) } else { None }
        }
    });
    if let Some(start) = need_timer {
        unsafe {
            if start {
                let _ = SetTimer(Some(hwnd), SCROLL_TIMER_ID, SCROLL_TIMER_INTERVAL_MS, None);
            } else {
                let _ = KillTimer(Some(hwnd), SCROLL_TIMER_ID);
            }
        }
    }
    true
}

fn step_richedit_timer(hwnd: HWND) {
    let params = RICHEDIT_SCROLL.with(|cell| {
        let state = cell.borrow();
        let target = state.target_y?;
        Some((target, state.reduced_motion))
    });
    let Some((target, reduced)) = params else {
        cancel_richedit_inertia(hwnd);
        return;
    };
    let (content, page, max_y, _) = scroll_metrics(hwnd);
    #[allow(clippy::cast_precision_loss)]
    let clamped_target = clamp_scroll_offset(target, content as f32, page as f32);
    let before = get_richedit_scroll_pos(hwnd).y;
    #[allow(clippy::cast_precision_loss)]
    let (next, remaining) = step_inertial_scroll(before as f32, clamped_target, reduced);
    #[allow(clippy::cast_possible_truncation)]
    let desired = (next.round() as i32).clamp(0, max_y);
    set_richedit_scroll_y(hwnd, desired);
    let after = get_richedit_scroll_pos(hwnd).y;
    if !remaining || (after == before && desired != before) {
        cancel_richedit_inertia(hwnd);
    }
}

fn handle_richedit_vscroll(hwnd: HWND, w: WPARAM) -> bool {
    cancel_richedit_inertia(hwnd);
    let code = SCROLLBAR_COMMAND(i32::try_from(w.0 & 0xffff).unwrap_or_default());
    if !matches!(code, SB_THUMBTRACK | SB_THUMBPOSITION) {
        return false;
    }
    let mut info = SCROLLINFO {
        cbSize: u32::try_from(size_of::<SCROLLINFO>()).unwrap_or_default(),
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_TRACKPOS,
        ..Default::default()
    };
    if unsafe { GetScrollInfo(hwnd, SB_VERT, &raw mut info).is_err() } {
        return false;
    }
    let hi_pos = i32::from(u16::try_from((w.0 >> 16) & 0xffff).unwrap_or_default());
    let target_y = if info.nTrackPos != info.nPos {
        info.nTrackPos
    } else if info.nPos <= i32::from(u16::MAX) && hi_pos != info.nPos {
        hi_pos
    } else {
        info.nTrackPos
    };
    set_richedit_scroll_y(hwnd, target_y);
    true
}

extern "system" fn richedit_scroll_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEWHEEL if handle_richedit_wheel(hwnd, w) => return LRESULT(0),
        WM_VSCROLL if handle_richedit_vscroll(hwnd, w) => return LRESULT(0),
        WM_TIMER if w.0 == SCROLL_TIMER_ID => {
            step_richedit_timer(hwnd);
            return LRESULT(0);
        }
        WM_KEYDOWN | WM_LBUTTONDOWN | WM_DESTROY => cancel_richedit_inertia(hwnd),
        _ => {}
    }
    let orig = RICHEDIT_SCROLL.with(|cell| cell.borrow().orig_proc);
    let res = unsafe { CallWindowProcW(orig, hwnd, msg, w, l) };
    if msg == WM_SIZE {
        clamp_richedit_scroll(hwnd);
    }
    res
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
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let scale = i32::from(font_scale_pct.max(DEFAULT_FONT_SCALE_PCT));
    let dpi_i32 = i32::try_from(dpi).unwrap_or(96);
    let line_px = ((16 * scale / 100) * dpi_i32 / 96).max(12);
    let reduced = read_reduced_motion();
    RICHEDIT_SCROLL.with(|cell| {
        let mut state = cell.borrow_mut();
        if state.hwnd == hwnd.0 as isize {
            state.line_px = line_px;
            state.reduced_motion = reduced;
        }
    });
    let surface = isize::try_from(bgr(palette.surface).0).unwrap_or_default();
    send(hwnd, EM_SETBKGNDCOLOR, 0, surface);
    let mut fmt = CHARFORMATW {
        cbSize: u32::try_from(size_of::<CHARFORMATW>()).unwrap_or_default(),
        dwMask: CFM_COLOR | CFM_FACE | CFM_SIZE,
        yHeight: i32::from(11_u16.saturating_mul(20)) * scale / 100,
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
    let clear_bg = color_format2(palette.ink, palette.surface);
    send(hwnd, EM_SETCHARFORMAT, mask, (&raw const clear_bg) as isize);
    clamp_richedit_scroll(hwnd);
}

const MAX_RICHEDIT_PAINTED_MATCHES: usize = 300;

fn color_format2(fg_rgb: u32, bg_rgb: u32) -> CHARFORMAT2W {
    let mut fmt = CHARFORMAT2W::default();
    fmt.Base.cbSize = u32::try_from(size_of::<CHARFORMAT2W>()).unwrap_or_default();
    fmt.Base.dwMask = CFM_COLOR | CFM_BACKCOLOR;
    fmt.Base.dwEffects = CFE_EFFECTS(0);
    fmt.Base.crTextColor = bgr(fg_rgb);
    fmt.crBackColor = bgr(bg_rgb);
    fmt
}

fn select_richedit_charrange(hwnd: HWND, start: u32, end: u32) {
    let range = CHARRANGE {
        cpMin: i32::try_from(start).unwrap_or(i32::MAX),
        cpMax: i32::try_from(end).unwrap_or(i32::MAX),
    };
    send(hwnd, EM_EXSETSEL, 0, (&raw const range) as isize);
}

fn scroll_richedit_match_into_view(hwnd: HWND, matched: TextSearchMatch) {
    cancel_richedit_inertia(hwnd);
    select_richedit_charrange(hwnd, matched.utf16_start, matched.utf16_start);
    send(hwnd, EM_SCROLLCARET, 0, 0);
    let mut pt = POINT::default();
    send(
        hwnd,
        EM_POSFROMCHAR,
        (&raw mut pt) as usize,
        isize::try_from(matched.utf16_start).unwrap_or(0),
    );
    let mut client = windows::Win32::Foundation::RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &raw mut client) };
    let view_h = (client.bottom - client.top).max(1);
    let margin = (view_h / 5).max(24);
    if pt.y < margin || pt.y > view_h.saturating_sub(margin) {
        let current_y = get_richedit_scroll_pos(hwnd).y;
        let desired_y = current_y.saturating_add(pt.y.saturating_sub(view_h / 2));
        set_richedit_scroll_y(hwnd, desired_y);
    }
}

pub(super) fn clear_richedit_search_highlights(hwnd: HWND, palette: Palette) {
    let saved_scroll = get_richedit_scroll_pos(hwnd);
    let (sel_start, sel_end) = get_richedit_selection(hwnd);
    send(hwnd, WM_SETREDRAW, 0, 0);
    send(hwnd, EM_HIDESELECTION, 1, 0);
    let clear_fmt = color_format2(palette.ink, palette.surface);
    let mask = usize::try_from(SCF_ALL | SCF_DEFAULT).unwrap_or(0);
    send(
        hwnd,
        EM_SETCHARFORMAT,
        mask,
        (&raw const clear_fmt) as isize,
    );
    select_richedit_charrange(hwnd, sel_start, sel_end);
    send(hwnd, EM_HIDESELECTION, 0, 0);
    set_richedit_scroll_y(hwnd, saved_scroll.y);
    send(hwnd, WM_SETREDRAW, 1, 0);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

pub(super) fn apply_richedit_search_highlights(
    hwnd: HWND,
    matches: &[TextSearchMatch],
    active_index: Option<usize>,
    palette: Palette,
    scroll_to_active: bool,
) {
    let saved_scroll = get_richedit_scroll_pos(hwnd);
    let (sel_start, sel_end) = get_richedit_selection(hwnd);
    let colors = SearchHighlightPalette::for_palette(palette);
    let clear_fmt = color_format2(palette.ink, palette.surface);
    let passive_fmt = color_format2(colors.match_fg, colors.match_bg);
    let active_fmt = color_format2(colors.active_match_fg, colors.active_match_bg);

    send(hwnd, WM_SETREDRAW, 0, 0);
    send(hwnd, EM_HIDESELECTION, 1, 0);
    let all_mask = usize::try_from(SCF_ALL | SCF_DEFAULT).unwrap_or(0);
    send(
        hwnd,
        EM_SETCHARFORMAT,
        all_mask,
        (&raw const clear_fmt) as isize,
    );

    let sel_mask = usize::try_from(SCF_SELECTION).unwrap_or(1);
    let (window_start, window_end) = if matches.len() <= MAX_RICHEDIT_PAINTED_MATCHES {
        (0, matches.len())
    } else {
        let center = active_index.unwrap_or(0);
        let half = MAX_RICHEDIT_PAINTED_MATCHES / 2;
        let start = center
            .saturating_sub(half)
            .min(matches.len().saturating_sub(MAX_RICHEDIT_PAINTED_MATCHES));
        (start, start.saturating_add(MAX_RICHEDIT_PAINTED_MATCHES))
    };

    for (idx, matched) in matches
        .iter()
        .enumerate()
        .skip(window_start)
        .take(window_end.saturating_sub(window_start))
    {
        if Some(idx) == active_index {
            continue;
        }
        select_richedit_charrange(hwnd, matched.utf16_start, matched.utf16_end);
        send(
            hwnd,
            EM_SETCHARFORMAT,
            sel_mask,
            (&raw const passive_fmt) as isize,
        );
    }

    if let Some(active) = active_index.and_then(|idx| matches.get(idx).copied()) {
        select_richedit_charrange(hwnd, active.utf16_start, active.utf16_end);
        send(
            hwnd,
            EM_SETCHARFORMAT,
            sel_mask,
            (&raw const active_fmt) as isize,
        );
        if scroll_to_active {
            send(hwnd, EM_HIDESELECTION, 0, 0);
            scroll_richedit_match_into_view(hwnd, active);
        } else {
            select_richedit_charrange(hwnd, sel_start, sel_end);
            send(hwnd, EM_HIDESELECTION, 0, 0);
            set_richedit_scroll_y(hwnd, saved_scroll.y);
        }
    } else {
        select_richedit_charrange(hwnd, sel_start, sel_end);
        send(hwnd, EM_HIDESELECTION, 0, 0);
        set_richedit_scroll_y(hwnd, saved_scroll.y);
    }

    send(hwnd, WM_SETREDRAW, 1, 0);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

#[cfg(test)]
pub(in crate::win32) fn get_richedit_char_back_color(hwnd: HWND, utf16_pos: u32) -> u32 {
    use windows::Win32::UI::Controls::RichEdit::EM_GETCHARFORMAT;
    let saved = get_richedit_selection(hwnd);
    select_richedit_charrange(hwnd, utf16_pos, utf16_pos.saturating_add(1));
    let mut fmt = CHARFORMAT2W::default();
    fmt.Base.cbSize = u32::try_from(size_of::<CHARFORMAT2W>()).unwrap_or_default();
    let sel_mask = usize::try_from(SCF_SELECTION).unwrap_or(1);
    send(hwnd, EM_GETCHARFORMAT, sel_mask, (&raw mut fmt) as isize);
    select_richedit_charrange(hwnd, saved.0, saved.1);
    fmt.crBackColor.0
}

pub(super) fn set_richedit_content(
    hwnd: HWND,
    value: &str,
    read_only: bool,
    palette: Palette,
    font_scale_pct: u16,
) {
    cancel_richedit_inertia(hwnd);
    send(hwnd, EM_SETREADONLY, usize::from(read_only), 0);
    text(hwnd, &value.replace('\n', "\r\n"));
    apply_richedit_style(hwnd, palette, font_scale_pct);
    set_richedit_scroll_y(hwnd, 0);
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

pub(super) fn read_visible_text_preview(hwnd: HWND) -> String {
    let first_line = usize::try_from(get_richedit_first_visible_line(hwnd).max(0)).unwrap_or(0);
    let full = read_full_text(hwnd);
    let mut out = String::new();
    for (idx, line) in full.lines().skip(first_line).take(48).enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(line);
        if out.len() >= 3072 {
            break;
        }
    }
    out
}

pub(super) fn get_richedit_first_visible_line(hwnd: HWND) -> i32 {
    i32::try_from(send(hwnd, EM_GETFIRSTVISIBLELINE, 0, 0)).unwrap_or(0)
}

pub(super) fn scroll_richedit_to_line(hwnd: HWND, target_line: i32) {
    cancel_richedit_inertia(hwnd);
    let current = get_richedit_first_visible_line(hwnd);
    let delta = target_line.saturating_sub(current);
    if delta != 0 {
        send(hwnd, EM_LINESCROLL, 0, isize::try_from(delta).unwrap_or(0));
    }
}
