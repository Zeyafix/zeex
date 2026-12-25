mod drawing;
mod editors;
mod list;
mod navigation;
mod operations;
mod shell;
mod theme;
mod uia;
#[cfg(test)]
mod uia_test;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::Gdi::{
        BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET,
        DeleteObject, EndPaint, GetMonitorInfoW, HBRUSH, HFONT, InvalidateRect,
        MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
    },
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        LibraryLoader::GetModuleHandleW,
    },
    UI::{
        Controls::EM_SETLIMITTEXT,
        HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
            SetProcessDpiAwarenessContext,
        },
        Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus},
        Shell::{DragAcceptFiles, HDROP},
        WindowsAndMessaging::{
            BS_OWNERDRAW, BeginDeferWindowPos, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW,
            DeferWindowPos, DispatchMessageW, EN_CHANGE, ES_AUTOHSCROLL, ES_PASSWORD,
            EndDeferWindowPos, GetClientRect, GetMessageW, GetWindowTextLengthW, GetWindowTextW,
            HMENU, IDC_ARROW, IsDialogMessageW, IsWindowVisible, LoadCursorW, MSG, PostQuitMessage,
            RegisterClassW, SIZE_MINIMIZED, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, SWP_HIDEWINDOW,
            SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
            SendMessageW, SetTimer, SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage,
            WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DPICHANGED,
            WM_DROPFILES, WM_ERASEBKGND, WM_PAINT, WM_SETFONT, WM_SETTINGCHANGE, WM_SIZE, WM_TIMER,
            WNDCLASSW, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_TABSTOP,
            WS_VSCROLL,
        },
    },
};
use windows::core::{Error, HSTRING, PCWSTR, Result, w};
use zeex_core::SessionAction;
use zeex_ui::{
    DEFAULT_FONT_SCALE_PCT, FocusTarget, FolderToolbar, FolderWindow, Palette, ROW_STYLE,
};

use crate::connection::{
    ConnectedPolicy, Connection, FolderUpdate, Input, Pairing, QrDisplay, TransportMode, Update,
};
use crate::qr::QrCode;
use list::{LIST_CLASS, read_font_scale_pct, read_reduced_motion, register_list_class};
use uia::UiaBridge;

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

const LIST: usize = 100;
pub(super) const PAIR: usize = 101;
const BACK: usize = 102;
const EXIT: usize = 104;
pub(super) const PAIR_QR: usize = 105;
const ADDRESS_INPUT: usize = 106;
const FINGERPRINT_INPUT: usize = 107;
const CODE_INPUT: usize = 108;
const TRANSPORT_LABEL: usize = 109;
const QR_VIEW: usize = 117;
const STATUS_LABEL: usize = 118;
const QR_VIEW_CLASS: &str = "ZeExQrView";

fn send(hwnd: HWND, msg: u32, w: usize, l: isize) -> isize {
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(w)), Some(LPARAM(l))).0 }
}

fn text(hwnd: HWND, value: &str) {
    unsafe {
        if value.len() < 500 {
            let current_len = GetWindowTextLengthW(hwnd);
            if current_len >= 0
                && usize::try_from(current_len).ok() == Some(value.encode_utf16().count())
                && read(hwnd) == value
            {
                return;
            }
        }
        let _ = SetWindowTextW(hwnd, &HSTRING::from(value));
        if IsWindowVisible(hwnd).as_bool() {
            invalidate(hwnd);
        }
    }
}

pub(super) fn set_enabled(hwnd: HWND, enabled: bool) {
    unsafe {
        if IsWindowEnabled(hwnd).as_bool() != enabled {
            let _ = EnableWindow(hwnd, enabled);
            if IsWindowVisible(hwnd).as_bool() {
                invalidate(hwnd);
            }
        }
    }
}

fn read(hwnd: HWND) -> String {
    let mut value = [0; 512];
    let len = unsafe { GetWindowTextW(hwnd, &mut value) };
    String::from_utf16_lossy(
        value
            .get(..usize::try_from(len).unwrap_or_default())
            .unwrap_or_default(),
    )
}

fn show(hwnd: HWND, visible: bool) {
    unsafe {
        let _ = ShowWindow(hwnd, if visible { SW_SHOW } else { SW_HIDE });
    }
}

fn bounds(hwnd: HWND) -> RECT {
    let mut area = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &raw mut area);
    }
    area
}

fn invalidate(hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn control(
    parent: HWND,
    class: PCWSTR,
    name: PCWSTR,
    id: usize,
    style: WINDOW_STYLE,
) -> Result<HWND> {
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            name,
            WS_CHILD | style,
            0,
            0,
            0,
            0,
            Some(parent),
            Some(HMENU(id as *mut _)),
            None,
            None,
        )
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn register_qr_class(instance: HINSTANCE) -> Result<()> {
    let name = HSTRING::from(QR_VIEW_CLASS);
    let class = WNDCLASSW {
        lpfnWndProc: Some(qr_procedure),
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

extern "system" fn qr_procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if msg == WM_PAINT {
        let painted = APP.with(|state| {
            let state = state.try_borrow().ok()?;
            let app = state.as_ref()?;
            app.paint_qr(hwnd);
            Some(())
        });
        if painted.is_none() {
            theme::paint_surface_fallback(hwnd);
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ControlPlacement {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    visible: bool,
    font: isize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlacementAction {
    Noop,
    Hide,
    Update {
        set_font: bool,
        move_resize: bool,
        show: bool,
        redraw_for_font: bool,
    },
}

struct PlacementRequest {
    hwnd: HWND,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    visible: bool,
}

struct WindowUpdate {
    hwnd: HWND,
    desired: ControlPlacement,
    move_resize: bool,
    show: bool,
}

struct PlannedLayout {
    hides: Vec<HWND>,
    updates: Vec<WindowUpdate>,
    redraw_only: Vec<HWND>,
}

fn diff_placement(
    previous: Option<ControlPlacement>,
    desired: ControlPlacement,
) -> PlacementAction {
    if !desired.visible {
        if previous.is_some_and(|prev| prev.visible) {
            return PlacementAction::Hide;
        }
        return PlacementAction::Noop;
    }
    let set_font = previous.is_none_or(|prev| prev.font != desired.font);
    let move_resize = previous.is_none_or(|prev| {
        prev.x != desired.x || prev.y != desired.y || prev.w != desired.w || prev.h != desired.h
    });
    let show = previous.is_none_or(|prev| !prev.visible);
    if !set_font && !move_resize && !show {
        PlacementAction::Noop
    } else {
        PlacementAction::Update {
            set_font,
            move_resize,
            show,
            redraw_for_font: set_font && !move_resize && !show,
        }
    }
}

fn should_layout_for_size(size_type: usize, rect: RECT) -> bool {
    size_type != usize::try_from(SIZE_MINIMIZED).unwrap_or(1)
        && rect.right > rect.left
        && rect.bottom > rect.top
}

struct Field {
    label: HWND,
    input: HWND,
}

impl Field {
    fn new(parent: HWND, id: usize, label: PCWSTR, secret: bool) -> Result<Self> {
        let style = ES_AUTOHSCROLL | if secret { ES_PASSWORD } else { 0 };
        let label = control(parent, w!("STATIC"), label, 0, WINDOW_STYLE::default())?;
        let input = control(
            parent,
            w!("EDIT"),
            w!(""),
            id,
            WS_TABSTOP | WS_BORDER | WINDOW_STYLE(style.unsigned_abs()),
        )?;
        send(input, EM_SETLIMITTEXT, 500, 0);
        Ok(Self { label, input })
    }
}

struct QrState {
    code: QrCode,
    expires_at_unix_secs: u64,
    transport: TransportMode,
    last_remaining: u64,
}

struct App {
    root: HWND,
    address: Field,
    transport: HWND,
    fingerprint: Field,
    code: Field,
    pair: HWND,
    pair_qr: HWND,
    qr_view: HWND,
    back: HWND,
    settings_btn: HWND,
    disconnect: HWND,
    status: HWND,
    list: HWND,
    tabs: navigation::TabBar,
    ops: operations::OpsPanel,
    editors: editors::EditorsPanel,
    placements: BTreeMap<isize, ControlPlacement>,
    palette: Palette,
    dpi: u16,
    font_scale_pct: u16,
    reduced_motion: bool,
    font: HFONT,
    connection: Option<Connection>,
    connected_policy: Option<ConnectedPolicy>,
    qr: Option<QrState>,
    folder: Option<FolderWindow>,
    toolbar: Option<FolderToolbar>,
    selection_anchor: Option<u32>,
    first_visible: u32,
    focus: Option<FocusTarget>,
    list_focused: bool,
    requested: bool,
    transition: Option<(Instant, Vec<String>)>,
    uia: UiaBridge,
}

impl App {
    fn new(root: HWND) -> Result<Self> {
        let button = |title, id| {
            control(
                root,
                w!("BUTTON"),
                title,
                id,
                WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW.unsigned_abs()),
            )
        };
        let list_class = HSTRING::from(LIST_CLASS);
        let list = control(
            root,
            PCWSTR(list_class.as_ptr()),
            w!("Files"),
            LIST,
            WS_TABSTOP | WS_VSCROLL,
        )?;
        let qr_class = HSTRING::from(QR_VIEW_CLASS);
        let qr_view = control(
            root,
            PCWSTR(qr_class.as_ptr()),
            w!("QR pairing code. Scan this code on your phone to confirm pairing."),
            QR_VIEW,
            WINDOW_STYLE::default(),
        )?;
        let uia = UiaBridge::new(list, 96);
        let app = Self {
            root,
            address: Field::new(
                root,
                ADDRESS_INPUT,
                w!("Phone address (https://host:port or http://host:port)"),
                false,
            )?,
            transport: control(
                root,
                w!("STATIC"),
                w!("Transport: enter https://host:port or http://host:port"),
                TRANSPORT_LABEL,
                WINDOW_STYLE::default(),
            )?,
            fingerprint: Field::new(
                root,
                FINGERPRINT_INPUT,
                w!("Certificate fingerprint (SHA-256)"),
                false,
            )?,
            code: Field::new(root, CODE_INPUT, w!("One-time code"), true)?,
            pair: button(w!("Connect"), PAIR)?,
            pair_qr: button(w!("Show QR code"), PAIR_QR)?,
            qr_view,
            back: button(w!("Up"), BACK)?,
            settings_btn: button(w!("Settings"), editors::SETTINGS_OPEN)?,
            disconnect: button(w!("Disconnect"), EXIT)?,
            status: control(
                root,
                w!("STATIC"),
                w!(
                    "Enter the address from PC access on your phone, then use a one-time code or QR challenge."
                ),
                STATUS_LABEL,
                WINDOW_STYLE::default(),
            )?,
            list,
            tabs: navigation::TabBar::new(root)?,
            ops: operations::OpsPanel::new(root)?,
            editors: editors::EditorsPanel::new(root)?,
            placements: BTreeMap::new(),
            palette: Palette::LIGHT,
            dpi: 96,
            font_scale_pct: read_font_scale_pct(),
            reduced_motion: read_reduced_motion(),
            font: HFONT::default(),
            connection: None,
            connected_policy: None,
            qr: None,
            folder: None,
            toolbar: None,
            selection_anchor: None,
            first_visible: 0,
            focus: None,
            list_focused: false,
            requested: false,
            transition: None,
            uia,
        };
        Ok(app)
    }

    fn scale(&self, n: i32) -> i32 {
        n * i32::from(self.dpi) / 96
    }

    pub(super) fn sync_chrome(&self) -> theme::ChromeDelta {
        theme::sync_chrome(theme::ChromeState {
            palette: self.palette,
            dpi: self.dpi,
            font_scale_pct: self.font_scale_pct,
            connected: self.folder.is_some(),
            current_crumb: self.tabs.current_crumb_id(),
            current_tile: self.tabs.current_tile_slot(),
        })
    }

    pub(super) fn repaint_all_visible(&self) {
        invalidate(self.root);
        for (&raw, placement) in &self.placements {
            if placement.visible {
                let hwnd = HWND(raw as *mut _);
                let erase = hwnd == self.address.input
                    || hwnd == self.fingerprint.input
                    || hwnd == self.code.input
                    || self.ops.needs_theme_erase(hwnd);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, erase);
                }
            }
        }
    }

    fn sync_transport_mode(&self) {
        let mode = TransportMode::detect(&read(self.address.input));
        text(self.transport, mode.label());
        let need_fingerprint = mode != TransportMode::TrustedHttp;
        set_enabled(self.fingerprint.input, need_fingerprint);
    }

    fn paint_qr(&self, hwnd: HWND) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(hwnd, &raw mut ps) };
        let rect = bounds(hwnd);
        if let Some(qr) = self.qr.as_ref() {
            let dpi = self.dpi;
            let palette = self.palette;
            theme::with_renderer(|drawing| drawing.render_qr(hdc, &rect, dpi, palette, &qr.code));
        }
        unsafe {
            let _ = EndPaint(hwnd, &raw const ps);
        }
    }

    fn resize(&mut self) {
        unsafe {
            self.dpi = u16::try_from(GetDpiForWindow(self.root))
                .unwrap_or(96)
                .max(1);
            let font_size = i32::from(ROW_STYLE.text)
                * i32::from(self.font_scale_pct.max(DEFAULT_FONT_SCALE_PCT))
                / 100;
            let font = CreateFontW(
                -self.scale(font_size),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                w!("Segoe UI"),
            );
            let previous = std::mem::replace(&mut self.font, font);
            let font_raw = self.font.0 as isize;
            let _ = self.sync_chrome();
            self.editors.apply_theme(self.palette, self.font_scale_pct);
            self.refresh_settings_copy();
            self.layout();
            for (&raw, placement) in &mut self.placements {
                if !placement.visible && placement.font != font_raw {
                    send(HWND(raw as *mut _), WM_SETFONT, self.font.0 as usize, 0);
                    placement.font = font_raw;
                }
            }
            if !previous.is_invalid() {
                let _ = DeleteObject(previous.into());
            }
            self.sync_scrollbar();
            self.sync_uia();
            self.repaint_all_visible();
        }
    }

    fn apply_layout(&mut self, requests: Vec<PlacementRequest>) {
        let ordered = deduplicate_placements(requests);
        let planned = self.plan_placement_changes(ordered);
        apply_window_positions(&planned.hides, &planned.updates);
        for hwnd in planned.redraw_only {
            invalidate(hwnd);
        }
    }

    fn plan_placement_changes(&mut self, ordered: Vec<PlacementRequest>) -> PlannedLayout {
        let font_raw = self.font.0 as isize;
        let mut hides = Vec::new();
        let mut updates = Vec::new();
        let mut redraw_only = Vec::new();

        for req in ordered {
            let key = req.hwnd.0 as isize;
            let previous = self.placements.get(&key).copied();
            let desired = ControlPlacement {
                x: req.x,
                y: req.y,
                w: req.w.max(1),
                h: req.h.max(1),
                visible: req.visible,
                font: font_raw,
            };
            match diff_placement(previous, desired) {
                PlacementAction::Noop => {}
                PlacementAction::Hide => {
                    if let Some(entry) = self.placements.get_mut(&key) {
                        entry.visible = false;
                    }
                    hides.push(req.hwnd);
                }
                PlacementAction::Update {
                    set_font,
                    move_resize,
                    show: should_show,
                    redraw_for_font,
                } => {
                    if set_font {
                        send(req.hwnd, WM_SETFONT, self.font.0 as usize, 0);
                    }
                    self.placements.insert(key, desired);
                    if move_resize || should_show {
                        updates.push(WindowUpdate {
                            hwnd: req.hwnd,
                            desired,
                            move_resize,
                            show: should_show,
                        });
                    } else if redraw_for_font {
                        redraw_only.push(req.hwnd);
                    }
                }
            }
        }
        PlannedLayout {
            hides,
            updates,
            redraw_only,
        }
    }

    fn layout_pairing(
        &self,
        rect: RECT,
        pad: i32,
        width: i32,
        h: i32,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let showing_qr = self.qr.is_some();
        let showing_form = !showing_qr;
        let form = width.min(self.scale(580));
        let left = (rect.right - form) / 2;
        let mut y = h + pad * 2;
        place(self.address.label, left, y, form, h, showing_form);
        place(
            self.address.input,
            left,
            y + h - pad / 2,
            form,
            h,
            showing_form,
        );
        y += h * 2;
        if showing_form {
            place(self.transport, left, y, form, h, true);
        }
        y += h + pad / 2;
        place(self.fingerprint.label, left, y, form, h, showing_form);
        place(
            self.fingerprint.input,
            left,
            y + h - pad / 2,
            form,
            h,
            showing_form,
        );
        y += h * 2 + pad / 2;
        place(self.code.label, left, y, form, h, showing_form);
        place(
            self.code.input,
            left,
            y + h - pad / 2,
            form,
            h,
            showing_form,
        );
        y += h * 2 + pad;

        let pair_btn = self.scale(172).min((form - pad) / 2).max(self.scale(116));
        if showing_qr {
            let qr_top = h + pad * 2;
            place(self.transport, left, qr_top, form, h, true);
            let reserved = qr_top + h * 4 + pad * 4;
            let qr_side = (rect.bottom - reserved)
                .min(form)
                .min(self.scale(280))
                .max(self.scale(160));
            let qr_y = qr_top + h + pad;
            let qr_x = left + (form - qr_side) / 2;
            place(self.qr_view, qr_x, qr_y, qr_side, qr_side, true);
            let btn_y = qr_y + qr_side + pad;
            place(self.pair, left, btn_y, pair_btn, h, true);
            place(
                self.pair_qr,
                left + pair_btn + pad,
                btn_y,
                pair_btn,
                h,
                true,
            );
            place(self.status, left, btn_y + h + pad, form, h * 2, true);
        } else {
            place(self.qr_view, 0, 0, 1, 1, false);
            place(self.pair, left, y, pair_btn, h, true);
            place(self.pair_qr, left + pair_btn + pad, y, pair_btn, h, true);
            place(self.status, left, y + h + pad, form, h * 2, true);
        }
    }

    fn hide_pairing_controls(&self, place: &impl Fn(HWND, i32, i32, i32, i32, bool)) {
        for hidden in [
            self.address.label,
            self.address.input,
            self.transport,
            self.fingerprint.label,
            self.fingerprint.input,
            self.code.label,
            self.code.input,
            self.pair,
            self.pair_qr,
            self.qr_view,
        ] {
            place(hidden, 0, 0, 1, 1, false);
        }
    }

    fn collect_editor_overlay(
        &self,
        rect: RECT,
        area: [i32; 4],
        connected: bool,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h, button] = area;
        for hidden in [
            self.settings_btn,
            self.disconnect,
            self.back,
            self.status,
            self.list,
        ] {
            place(hidden, 0, 0, 1, 1, false);
        }
        self.hide_pairing_controls(place);
        self.tabs.place(area, |item, _, _, _, _, _| {
            place(item, 0, 0, 1, 1, false);
        });
        self.ops.place(
            false,
            false,
            None,
            [pad, width, h, button, h + 2 * pad],
            place,
        );
        self.editors
            .place(rect, area, self.dpi, self.font_scale_pct, connected, place);
    }

    fn collect_main_layout(
        &self,
        rect: RECT,
        area: [i32; 4],
        connected: bool,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h, button] = area;
        let icon_btn = self.scale(40).max(h);
        let gap = pad / 2;
        self.editors
            .place(rect, area, self.dpi, self.font_scale_pct, connected, place);

        if connected {
            place(
                self.disconnect,
                rect.right - pad - icon_btn,
                pad,
                icon_btn,
                h,
                true,
            );
            place(
                self.settings_btn,
                rect.right - pad - icon_btn * 2 - gap,
                pad,
                icon_btn,
                h,
                true,
            );
            self.hide_pairing_controls(place);
        } else {
            place(
                self.settings_btn,
                rect.right - pad - icon_btn,
                pad,
                icon_btn,
                h,
                true,
            );
            place(self.disconnect, 0, 0, 1, 1, false);
            self.layout_pairing(rect, pad, width, h, place);
        }

        let overlay = self.ops.overlay_active();
        let top = h + 2 * pad;
        self.tabs.place([pad, width, h, button], place);
        place(
            self.back,
            pad + button + gap,
            pad,
            icon_btn,
            h,
            connected && !self.tabs.open && !overlay,
        );
        self.ops.place(
            connected,
            self.tabs.open,
            self.toolbar.as_ref(),
            [pad, width, h, button, top],
            place,
        );
        let has_banner = connected
            && !self.tabs.open
            && !overlay
            && self.ops.banner_visible(self.toolbar.as_ref());
        let status_y = if has_banner { top + 2 * h } else { top + h };
        let list_y = status_y + h;
        if connected {
            place(
                self.status,
                pad,
                status_y,
                width,
                h,
                !self.tabs.open && !overlay,
            );
        }
        place(
            self.list,
            0,
            list_y,
            rect.right,
            rect.bottom - list_y,
            connected && !self.tabs.open && !overlay,
        );
    }

    fn layout(&mut self) {
        let delta = self.sync_chrome();
        let rect = bounds(self.root);
        let pad = self.scale(i32::from(ROW_STYLE.gutter));
        let width = rect.right - pad * 2;
        let button = self.scale(124).min((width - pad) / 5).max(self.scale(76));
        let h = editors::scaled_control_height(self.dpi, self.font_scale_pct);
        let connected = self.folder.is_some();
        let area = [pad, width, h, button];
        let queue = RefCell::new(Vec::with_capacity(96));
        let place = |hwnd, x, y, w, height, visible| {
            queue.borrow_mut().push(PlacementRequest {
                hwnd,
                x,
                y,
                w,
                h: height,
                visible,
            });
        };

        if self.editors.overlay_active() {
            self.collect_editor_overlay(rect, area, connected, &place);
        } else {
            self.collect_main_layout(rect, area, connected, &place);
        }

        self.apply_layout(queue.into_inner());
        if delta.tab_highlight_changed {
            self.tabs.invalidate_highlights();
        }
        if delta.connected_changed {
            invalidate(self.status);
        }
        self.sync_scrollbar();
        self.sync_uia();
    }

    fn submit(&self, action: SessionAction) {
        if let Some(c) = &self.connection
            && c.input.try_send(Input::Action(action)).is_err()
        {
            text(self.status, "Waiting for the phone. Try again.");
        }
    }

    fn connect_with(&mut self, pair: Pairing) {
        let is_qr = matches!(pair.method, crate::connection::PairingMethod::Qr);
        match Connection::start(pair) {
            Ok(c) => {
                self.uia.set_sender(Some(c.input.clone()));
                self.connection = Some(c);
                text(
                    self.status,
                    if is_qr {
                        "Requesting QR pairing challenge from phone…"
                    } else {
                        "Connecting to phone…"
                    },
                );
                text(self.pair, "Cancel");
                text(
                    self.pair_qr,
                    if is_qr { "New QR code" } else { "Show QR code" },
                );
                invalidate(self.pair);
                invalidate(self.pair_qr);
            }
            Err(_) => text(self.status, "Cannot start connection. Try again."),
        }
    }

    fn show_qr(&mut self, display: &QrDisplay) {
        let Some(code) = QrCode::encode(display.payload.as_bytes()) else {
            self.end("Cannot render QR pairing payload from phone.");
            return;
        };
        let remaining = display.expires_at_unix_secs.saturating_sub(now_unix_secs());
        text(self.transport, display.transport.label());
        text(
            self.status,
            &format!("Scan this QR code on your phone to confirm pairing · {remaining}s left"),
        );
        text(self.pair, "Cancel");
        text(self.pair_qr, "New QR code");
        self.qr = Some(QrState {
            code,
            expires_at_unix_secs: display.expires_at_unix_secs,
            transport: display.transport,
            last_remaining: remaining,
        });
        self.layout();
        invalidate(self.qr_view);
    }

    fn end(&mut self, reason: &str) {
        self.uia.set_sender(None);
        if let Some(connection) = self.connection.take() {
            connection.close();
        }
        self.qr = None;
        self.connected_policy = None;
        self.tabs.reset();
        self.ops.reset();
        self.editors.reset_connected_views();
        self.refresh_settings_copy();
        self.folder = None;
        self.toolbar = None;
        self.selection_anchor = None;
        self.first_visible = 0;
        self.focus = None;
        self.list_focused = false;
        self.transition = None;
        self.requested = false;
        self.sync_scrollbar();
        self.sync_uia();
        self.uia.raise_structure_changed();
        let _ = self.sync_chrome();
        text(self.status, reason);
        text(self.pair, "Connect");
        text(self.pair_qr, "Show QR code");
        self.sync_transport_mode();
        self.layout();
        unsafe {
            let _ = SetFocus(Some(self.code.input));
        }
    }

    fn start_qr_pairing(&mut self) {
        if let Some(connection) = self.connection.take() {
            self.uia.set_sender(None);
            connection.close();
        }
        self.qr = None;
        let pair = Pairing::with_qr(read(self.address.input), read(self.fingerprint.input));
        self.connect_with(pair);
    }

    fn click(&mut self, id: usize) {
        match id {
            PAIR if self.connection.is_none() => {
                let pair = Pairing::with_code(
                    read(self.address.input),
                    read(self.fingerprint.input),
                    read(self.code.input),
                );
                text(self.code.input, "");
                self.connect_with(pair);
            }
            PAIR_QR => self.start_qr_pairing(),
            PAIR | EXIT => {
                if self.editors.has_unsaved_text() {
                    self.request_close_text_editor(editors::CloseTarget::Disconnect);
                } else {
                    self.end("Disconnected. Pair again with a new code or QR challenge.");
                }
            }
            BACK => self.submit(FolderWindow::back()),
            _ => {
                if !self.editors_click(id) && !self.ops_click(id) {
                    self.tab_click(id);
                }
            }
        }
    }

    fn update_qr_countdown(&mut self) {
        if let Some(qr) = self.qr.as_mut() {
            let remaining = qr.expires_at_unix_secs.saturating_sub(now_unix_secs());
            if remaining != qr.last_remaining {
                qr.last_remaining = remaining;
                let message = if remaining == 0 {
                    "QR pairing challenge expired. Request a new QR code.".to_owned()
                } else {
                    format!(
                        "{} · Scan on your phone to confirm pairing ({remaining}s left)",
                        qr.transport.label()
                    )
                };
                text(self.status, &message);
            }
        }
    }

    fn tick(&mut self) {
        while let Some(update) = self
            .connection
            .as_ref()
            .and_then(|c| c.updates.try_recv().ok())
        {
            match update {
                Update::QrChallenge(display) => self.show_qr(&display),
                Update::Connected(policy) => {
                    self.connected_policy = Some(policy);
                    self.refresh_settings_copy();
                }
                Update::Folder(folder) => {
                    self.qr = None;
                    self.display(*folder);
                }
                Update::Trash(items) => self.show_trash(items),
                Update::Conflict(view) => self.show_conflict(view),
                Update::UndoAvailable { message, item_ids } => {
                    self.ops.undo = Some(operations::UndoBanner { message, item_ids });
                    self.layout();
                }
                Update::TransferProgress {
                    label,
                    done_bytes,
                    total_bytes,
                } => self.show_transfer_progress(&label, done_bytes, total_bytes),
                Update::TransferFinished(message) => self.finish_transfer(&message),
                Update::TextOpened(opened) => self.handle_text_opened(*opened),
                Update::TextWindow(window) => self.handle_text_window(&window),
                Update::TextSynced(snapshot) => self.handle_text_updated(&snapshot, false),
                Update::TextRestored(snapshot) => self.handle_text_updated(&snapshot, true),
                Update::TextSaved {
                    snapshot,
                    close_after,
                } => self.handle_text_saved(&snapshot, close_after),
                Update::TextConflict {
                    document_id,
                    deleted,
                    close_after,
                } => self.handle_text_conflict(document_id, deleted, close_after),
                Update::TextError { file_name, message } => {
                    self.handle_text_error(&file_name, &message);
                }
                Update::ImageLoaded(view) => self.handle_image_loaded(*view),
                Update::ImageError { file_name, message } => {
                    self.handle_image_error(&file_name, &message);
                }
                Update::Notice(message) => text(self.status, &message),
                Update::Rejected => text(self.status, "Action failed. Refreshing folder…"),
                Update::Ended(reason) => self.end(&reason),
            }
        }
        self.flush_pending_text_sync(false);
        self.update_qr_countdown();
        self.animate_tabs();
        self.refresh();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.uia.set_sender(None);
        if let Some(c) = self.connection.take() {
            c.close();
        }
        unsafe {
            let _ = DeleteObject(self.font.into());
        }
    }
}

extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_DESTROY {
        unsafe {
            PostQuitMessage(0);
        }
        return LRESULT(0);
    }
    if let Some(handled) = theme::handle_chrome_message(hwnd, msg, w, l) {
        return handled;
    }
    let result = APP.with(|state| {
        let mut state = state.try_borrow_mut().ok()?;
        let app = state.as_mut()?;
        match msg {
            WM_CLOSE if app.editors.has_unsaved_text() => {
                app.request_close_text_editor(editors::CloseTarget::CloseWindow);
            }
            WM_DPICHANGED if l.0 != 0 => unsafe {
                let r = *(l.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER,
                );
                app.resize();
            },
            WM_SETTINGCHANGE => {
                app.refresh_accessibility_settings();
                app.resize();
            }
            WM_SIZE => {
                let rect = bounds(hwnd);
                if should_layout_for_size(w.0, rect) {
                    app.layout();
                    invalidate(hwnd);
                }
            }
            WM_TIMER => app.tick(),
            WM_DROPFILES
                if app.folder.is_some()
                    && !app.tabs.open
                    && !app.ops.overlay_active()
                    && !app.editors.overlay_active() =>
            {
                let paths = shell::read_dropped_paths(HDROP(w.0 as *mut _));
                if !paths.is_empty() {
                    app.send_input(Input::UploadPaths(paths));
                }
            }
            WM_COMMAND => {
                let id = w.0 & 0xffff;
                let notify = (w.0 >> 16) & 0xffff;
                if notify == 0 {
                    app.click(id);
                } else if notify == usize::try_from(EN_CHANGE).unwrap_or(0x0300) {
                    if id == ADDRESS_INPUT {
                        app.sync_transport_mode();
                    } else if id == editors::TEXT_INPUT {
                        app.on_text_input_changed();
                    } else {
                        return None;
                    }
                } else {
                    return None;
                }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    });
    result.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, w, l) })
}

struct ThreadStateGuard;

impl Drop for ThreadStateGuard {
    fn drop(&mut self) {
        APP.with(RefCell::take);
        theme::clear_thread_resources();
        unsafe {
            CoUninitialize();
        }
    }
}

#[cfg(test)]
struct TestWindowHandle {
    root: isize,
    list: isize,
    uia: UiaBridge,
}

fn deduplicate_placements(requests: Vec<PlacementRequest>) -> Vec<PlacementRequest> {
    let mut ordered = Vec::with_capacity(requests.len());
    let mut positions = BTreeMap::new();
    for req in requests {
        let key = req.hwnd.0 as isize;
        if let Some(&slot) = positions.get(&key) {
            if let Some(existing) = ordered.get_mut(slot) {
                *existing = req;
            }
        } else {
            positions.insert(key, ordered.len());
            ordered.push(req);
        }
    }
    ordered
}

fn apply_window_positions(hides: &[HWND], updates: &[WindowUpdate]) {
    let total_swp = hides.len() + updates.len();
    if total_swp == 0 {
        return;
    }
    unsafe {
        let mut hdwp = BeginDeferWindowPos(i32::try_from(total_swp).unwrap_or(64)).ok();
        for &hwnd in hides {
            let flags = SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
            if let Some(handle) = hdwp {
                hdwp = DeferWindowPos(handle, hwnd, None, 0, 0, 0, 0, flags).ok();
            }
            if hdwp.is_none() {
                let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, flags);
            }
        }
        for update in updates {
            let mut flags = SWP_NOZORDER | SWP_NOACTIVATE;
            if update.move_resize {
                flags |= SWP_NOCOPYBITS;
            } else {
                flags |= SWP_NOMOVE | SWP_NOSIZE;
            }
            if update.show {
                flags |= SWP_SHOWWINDOW;
            }
            if let Some(handle) = hdwp {
                hdwp = DeferWindowPos(
                    handle,
                    update.hwnd,
                    None,
                    update.desired.x,
                    update.desired.y,
                    update.desired.w,
                    update.desired.h,
                    flags,
                )
                .ok();
            }
            if hdwp.is_none() {
                let _ = SetWindowPos(
                    update.hwnd,
                    None,
                    update.desired.x,
                    update.desired.y,
                    update.desired.w,
                    update.desired.h,
                    flags,
                );
            }
        }
        if let Some(handle) = hdwp {
            let _ = EndDeferWindowPos(handle);
        }
    }
}

fn register_root_class(instance: HINSTANCE) -> Result<()> {
    let class = WNDCLASSW {
        lpfnWndProc: Some(procedure),
        hInstance: instance,
        lpszClassName: w!("ZeExFolder"),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        hbrBackground: HBRUSH::default(),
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

fn run_window(
    initial_pair: Option<Pairing>,
    #[cfg(test)] ready: Option<std::sync::mpsc::Sender<TestWindowHandle>>,
    activate: bool,
) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _guard = ThreadStateGuard;
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = theme::sync_chrome(theme::ChromeState {
            font_scale_pct: read_font_scale_pct(),
            ..theme::ChromeState::INITIAL
        });
        theme::init_renderer()?;
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        editors::init_richedit();
        register_list_class(instance)?;
        register_qr_class(instance)?;
        editors::register_image_class(instance)?;
        register_root_class(instance)?;
        let root = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("ZeExFolder"),
            w!("ZeEx"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            840,
            650,
            None,
            None,
            Some(instance),
            None,
        )?;
        let mut app = App::new(root)?;
        DragAcceptFiles(root, true);
        app.resize();
        if app.dpi > 96 {
            let mut info = MONITORINFO {
                cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
                ..Default::default()
            };
            let ok = GetMonitorInfoW(
                MonitorFromWindow(root, MONITOR_DEFAULTTONEAREST),
                &raw mut info,
            )
            .as_bool();
            let (win_w, win_h) = initial_window_size_for_monitor(app.dpi, ok, &info);
            let _ = SetWindowPos(
                root,
                None,
                0,
                0,
                win_w,
                win_h,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            app.layout();
        }
        #[cfg(test)]
        let test_handle = TestWindowHandle {
            root: root.0 as isize,
            list: app.list.0 as isize,
            uia: app.uia.clone(),
        };
        let first = app.address.input;
        if let Some(pair) = initial_pair {
            text(app.address.input, &pair.url);
            text(app.fingerprint.input, &pair.fingerprint);
            app.sync_transport_mode();
            app.connect_with(pair);
        }
        APP.with(|state| state.replace(Some(app)));
        if activate {
            show(root, true);
            let _ = SetFocus(Some(first));
        } else {
            let _ = ShowWindow(root, SW_SHOWNOACTIVATE);
        }
        SetTimer(Some(root), 1, 32, None);
        #[cfg(test)]
        if let Some(tx) = ready {
            let _ = tx.send(test_handle);
        }
        let mut msg = MSG::default();
        while GetMessageW(&raw mut msg, None, 0, 0).0 > 0 {
            if handle_window_shortcut(&msg) {
                continue;
            }
            if !IsDialogMessageW(root, &raw const msg).as_bool() {
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
        Ok(())
    }
}

pub(super) fn run() -> Result<()> {
    #[cfg(test)]
    {
        run_window(None, None, true)
    }
    #[cfg(not(test))]
    {
        run_window(None, true)
    }
}

#[cfg(test)]
fn run_for_test(
    pair: Option<Pairing>,
    ready: std::sync::mpsc::Sender<TestWindowHandle>,
) -> Result<()> {
    run_window(pair, Some(ready), false)
}

fn handle_window_shortcut(msg: &MSG) -> bool {
    matches!(
        msg.message,
        windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN
            | windows::Win32::UI::WindowsAndMessaging::WM_SYSKEYDOWN
    ) && APP.with(|state| {
        state
            .borrow_mut()
            .as_mut()
            .is_some_and(|app| app.shortcut(msg))
    })
}

fn initial_window_size_for_monitor(dpi: u16, has_monitor: bool, info: &MONITORINFO) -> (i32, i32) {
    let (work_w, work_h) = if has_monitor {
        (
            info.rcWork.right - info.rcWork.left,
            info.rcWork.bottom - info.rcWork.top,
        )
    } else {
        (1920, 1040)
    };
    initial_window_size(dpi, work_w, work_h)
}

fn initial_window_size(dpi: u16, work_w: i32, work_h: i32) -> (i32, i32) {
    let dpi_i = i32::from(dpi.max(96));
    let desired_w = 840 * dpi_i / 96;
    let desired_h = 650 * dpi_i / 96;
    let max_w = (work_w - 40).max(456);
    let max_h = (work_h - 40).max(512);
    (desired_w.min(max_w), desired_h.min(max_h))
}

#[cfg(test)]
mod layout_tests {
    use super::{
        ControlPlacement, PlacementAction, RECT, SIZE_MINIMIZED, diff_placement,
        initial_window_size, should_layout_for_size,
    };

    #[test]
    fn initial_window_size_scales_with_dpi_and_clamps_to_work_area() {
        assert_eq!(initial_window_size(96, 1920, 1040), (840, 650));
        assert_eq!(initial_window_size(144, 1920, 1040), (1260, 975));
        assert_eq!(initial_window_size(144, 1024, 728), (984, 688));
        assert_eq!(initial_window_size(192, 1280, 800), (1240, 760));
    }

    #[test]
    fn wm_size_skips_layout_when_minimized_or_zero_client_rect() {
        let zero = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let restored = RECT {
            left: 0,
            top: 0,
            right: 824,
            bottom: 611,
        };
        let minimized = usize::try_from(SIZE_MINIMIZED).unwrap_or(1);
        assert!(!should_layout_for_size(minimized, zero));
        assert!(!should_layout_for_size(minimized, restored));
        assert!(!should_layout_for_size(0, zero));
        assert!(should_layout_for_size(0, restored));
        assert!(should_layout_for_size(2, restored));
    }

    #[test]
    fn placement_diff_skips_unchanged_controls_and_hides_in_place() {
        let hidden = ControlPlacement {
            x: 24,
            y: 48,
            w: 180,
            h: 36,
            visible: false,
            font: 10,
        };
        assert_eq!(diff_placement(None, hidden), PlacementAction::Noop);
        assert_eq!(diff_placement(Some(hidden), hidden), PlacementAction::Noop);

        let visible = ControlPlacement {
            visible: true,
            ..hidden
        };
        assert_eq!(
            diff_placement(None, visible),
            PlacementAction::Update {
                set_font: true,
                move_resize: true,
                show: true,
                redraw_for_font: false,
            }
        );
        assert_eq!(
            diff_placement(Some(hidden), visible),
            PlacementAction::Update {
                set_font: false,
                move_resize: false,
                show: true,
                redraw_for_font: false,
            }
        );
        assert_eq!(
            diff_placement(Some(visible), visible),
            PlacementAction::Noop
        );
        assert_eq!(diff_placement(Some(visible), hidden), PlacementAction::Hide);

        let new_font = ControlPlacement {
            font: 20,
            ..visible
        };
        assert_eq!(
            diff_placement(Some(visible), new_font),
            PlacementAction::Update {
                set_font: true,
                move_resize: false,
                show: false,
                redraw_for_font: true,
            }
        );

        let moved = ControlPlacement { x: 40, ..visible };
        assert_eq!(
            diff_placement(Some(visible), moved),
            PlacementAction::Update {
                set_font: false,
                move_resize: true,
                show: false,
                redraw_for_font: false,
            }
        );
    }
}
