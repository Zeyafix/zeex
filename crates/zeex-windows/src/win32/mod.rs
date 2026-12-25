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
mod volumes;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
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
            DeferWindowPos, DispatchMessageW, EN_CHANGE, ES_AUTOHSCROLL, EndDeferWindowPos,
            GetClientRect, GetMessageW, GetWindowTextLengthW, GetWindowTextW, HMENU, IDC_ARROW,
            IsDialogMessageW, IsWindowVisible, LoadCursorW, MSG, PostQuitMessage, RegisterClassW,
            SIZE_MINIMIZED, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, SWP_HIDEWINDOW, SWP_NOACTIVATE,
            SWP_NOCOPYBITS, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageW,
            SetTimer, SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE,
            WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DPICHANGED, WM_DROPFILES,
            WM_ERASEBKGND, WM_PAINT, WM_SETFONT, WM_SETTINGCHANGE, WM_SIZE, WM_TIMER, WNDCLASSW,
            WS_BORDER, WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VSCROLL,
        },
    },
};
use windows::core::{Error, HSTRING, PCWSTR, Result, w};
use zeex_client::DiscoveredPhoneEndpoint;
use zeex_core::{SessionAction, TransportSecurityMode};
use zeex_ui::{
    DEFAULT_FONT_SCALE_PCT, FocusTarget, FolderToolbar, FolderWindow, Palette, ROW_STYLE,
};

use crate::connection::{
    ConnectedPolicy, Connection, FolderUpdate, Input, LanDiscovery, ManualPendingDisplay, Pairing,
    PairingFocusTarget, PairingMethod, QrDisplay, TransportMode, Update, validate_manual_address,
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
const TRANSPORT_LABEL: usize = 109;
const QR_VIEW: usize = 117;
const STATUS_LABEL: usize = 118;
pub(super) const PAIR_DISCOVER: usize = 400;
pub(super) const PAIR_MANUAL: usize = 401;
const SAS_VIEW: usize = 402;
const PAIR_HEADING: usize = 403;
pub(super) const DISCOVERED_DEVICE: usize = 410;
pub(super) const MAX_DISCOVERED_SLOTS: usize = 6;
const QR_VIEW_CLASS: &str = "ZeExQrView";
const SAS_VIEW_CLASS: &str = "ZeExSasView";
const DISCOVERY_TIMEOUT: Duration = Duration::from_millis(1200);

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

fn register_sas_class(instance: HINSTANCE) -> Result<()> {
    let name = HSTRING::from(SAS_VIEW_CLASS);
    let class = WNDCLASSW {
        lpfnWndProc: Some(sas_procedure),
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

extern "system" fn sas_procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if msg == WM_PAINT {
        let painted = APP.with(|state| {
            let state = state.try_borrow().ok()?;
            let app = state.as_ref()?;
            app.paint_sas(hwnd);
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
    fn new(parent: HWND, id: usize, label: PCWSTR) -> Result<Self> {
        let label = control(parent, w!("STATIC"), label, 0, WINDOW_STYLE::default())?;
        let input = control(
            parent,
            w!("EDIT"),
            w!(""),
            id,
            WS_TABSTOP | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL.unsigned_abs()),
        )?;
        send(input, EM_SETLIMITTEXT, 500, 0);
        Ok(Self { label, input })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairingScreenMode {
    Discovering,
    DevicePicker,
    ManualForm,
    QrPending,
    ManualPending,
}

struct QrState {
    code: QrCode,
    expires_at_unix_secs: u64,
    transport: TransportMode,
    last_remaining: u64,
}

struct ManualPendingState {
    transport: TransportMode,
    verification_code: Option<String>,
    expires_at_unix_secs: u64,
    last_remaining: u64,
}

struct App {
    root: HWND,
    pair_heading: HWND,
    address: Field,
    transport: HWND,
    pair: HWND,
    pair_qr: HWND,
    pair_discover: HWND,
    pair_manual: HWND,
    qr_view: HWND,
    sas_view: HWND,
    discovered_buttons: Vec<HWND>,
    back: HWND,
    settings_btn: HWND,
    disconnect: HWND,
    status: HWND,
    list: HWND,
    tabs: navigation::TabBar,
    ops: operations::OpsPanel,
    editors: editors::EditorsPanel,
    volumes: volumes::VolumesPanel,
    placements: BTreeMap<isize, ControlPlacement>,
    palette: Palette,
    dpi: u16,
    font_scale_pct: u16,
    reduced_motion: bool,
    font: HFONT,
    connection: Option<Connection>,
    connected_policy: Option<ConnectedPolicy>,
    pairing_mode: PairingScreenMode,
    discovery: Option<LanDiscovery>,
    discovered_phones: Vec<DiscoveredPhoneEndpoint>,
    active_qr_target: Option<(String, Option<String>)>,
    qr: Option<QrState>,
    manual_pending: Option<ManualPendingState>,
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

fn create_owner_button(parent: HWND, title: PCWSTR, id: usize) -> Result<HWND> {
    control(
        parent,
        w!("BUTTON"),
        title,
        id,
        WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW.unsigned_abs()),
    )
}

fn create_discovered_buttons(root: HWND) -> Result<Vec<HWND>> {
    let mut buttons = Vec::with_capacity(MAX_DISCOVERED_SLOTS);
    for slot in 0..MAX_DISCOVERED_SLOTS {
        buttons.push(create_owner_button(
            root,
            w!("Phone"),
            DISCOVERED_DEVICE + slot,
        )?);
    }
    Ok(buttons)
}

#[derive(Clone, Copy)]
struct PairingFrame {
    rect: RECT,
    left: i32,
    top: i32,
    form: i32,
    pad: i32,
    h: i32,
}

impl App {
    fn new(root: HWND) -> Result<Self> {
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
        let sas_class = HSTRING::from(SAS_VIEW_CLASS);
        let sas_view = control(
            root,
            PCWSTR(sas_class.as_ptr()),
            w!("Pairing verification code"),
            SAS_VIEW,
            WINDOW_STYLE::default(),
        )?;
        let app = Self {
            root,
            pair_heading: control(
                root,
                w!("STATIC"),
                w!("Connect to your phone"),
                PAIR_HEADING,
                WINDOW_STYLE::default(),
            )?,
            address: Field::new(
                root,
                ADDRESS_INPUT,
                w!("Phone address (https://host:port or http://host:port)"),
            )?,
            transport: control(
                root,
                w!("STATIC"),
                w!("Transport: enter https://host:port or http://host:port"),
                TRANSPORT_LABEL,
                WINDOW_STYLE::default(),
            )?,
            pair: create_owner_button(root, w!("Request pairing"), PAIR)?,
            pair_qr: create_owner_button(root, w!("Show QR code"), PAIR_QR)?,
            pair_discover: create_owner_button(root, w!("Search local network"), PAIR_DISCOVER)?,
            pair_manual: create_owner_button(root, w!("Enter address manually"), PAIR_MANUAL)?,
            qr_view,
            sas_view,
            discovered_buttons: create_discovered_buttons(root)?,
            back: create_owner_button(root, w!("Up"), BACK)?,
            settings_btn: create_owner_button(root, w!("Settings"), editors::SETTINGS_OPEN)?,
            disconnect: create_owner_button(root, w!("Disconnect"), EXIT)?,
            status: control(
                root,
                w!("STATIC"),
                w!(
                    "Enter the phone address from PC access, or search the local network for automatic QR pairing."
                ),
                STATUS_LABEL,
                WINDOW_STYLE::default(),
            )?,
            list,
            tabs: navigation::TabBar::new(root)?,
            ops: operations::OpsPanel::new(root)?,
            editors: editors::EditorsPanel::new(root)?,
            volumes: volumes::VolumesPanel::new(root)?,
            placements: BTreeMap::new(),
            palette: Palette::LIGHT,
            dpi: 96,
            font_scale_pct: read_font_scale_pct(),
            reduced_motion: read_reduced_motion(),
            font: HFONT::default(),
            connection: None,
            connected_policy: None,
            pairing_mode: PairingScreenMode::ManualForm,
            discovery: None,
            discovered_phones: Vec::new(),
            active_qr_target: None,
            qr: None,
            manual_pending: None,
            folder: None,
            toolbar: None,
            selection_anchor: None,
            first_visible: 0,
            focus: None,
            list_focused: false,
            requested: false,
            transition: None,
            uia: UiaBridge::new(list, 96),
        };
        Ok(app)
    }

    fn scale(&self, n: i32) -> i32 {
        n * i32::from(self.dpi) / 96
    }

    pub(super) fn sync_chrome(&self) -> theme::ChromeDelta {
        theme::sync_volumes_chrome(&self.volumes.items, self.volumes.open);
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
                let erase = hwnd == self.address.input || self.ops.needs_theme_erase(hwnd);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, erase);
                }
            }
        }
    }

    fn sync_transport_mode(&self) {
        if self.pairing_mode == PairingScreenMode::ManualForm {
            let mode = TransportMode::detect(&read(self.address.input));
            text(self.transport, mode.label());
        }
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

    fn paint_sas(&self, hwnd: HWND) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(hwnd, &raw mut ps) };
        let rect = bounds(hwnd);
        if let Some(pending) = self.manual_pending.as_ref() {
            let dpi = self.dpi;
            let scale = self.font_scale_pct;
            let palette = self.palette;
            let code = pending.verification_code.as_deref();
            theme::with_renderer(|drawing| {
                drawing.render_sas_card(hdc, &rect, dpi, scale, palette, code)
            });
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
        self.hide_pairing_controls(place);
        let form = width.min(self.scale(580));
        let frame = PairingFrame {
            rect,
            left: (rect.right - form) / 2,
            top: h + pad * 2,
            form,
            pad,
            h,
        };
        place(self.pair_heading, frame.left, frame.top, form, h, true);
        match self.pairing_mode {
            PairingScreenMode::Discovering => self.layout_pairing_discovering(frame, place),
            PairingScreenMode::DevicePicker => self.layout_pairing_devices(frame, place),
            PairingScreenMode::ManualForm => self.layout_pairing_manual_form(frame, place),
            PairingScreenMode::QrPending => self.layout_pairing_qr(frame, place),
            PairingScreenMode::ManualPending => self.layout_pairing_manual_pending(frame, place),
        }
    }

    fn layout_pairing_discovering(
        &self,
        frame: PairingFrame,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let PairingFrame {
            left,
            top,
            form,
            pad,
            h,
            ..
        } = frame;
        let btn_w = ((form - pad) / 2).min(self.scale(220)).max(self.scale(130));
        place(self.status, left, top + h + pad, form, h * 2, true);
        let btn_y = top + h * 3 + pad * 2;
        place(self.pair_manual, left, btn_y, btn_w, h, true);
        place(
            self.pair_discover,
            left + btn_w + pad,
            btn_y,
            btn_w,
            h,
            true,
        );
    }

    fn layout_pairing_devices(
        &self,
        frame: PairingFrame,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let PairingFrame {
            left,
            top,
            form,
            pad,
            h,
            ..
        } = frame;
        let mut y = top + h + pad;
        let count = self.discovered_phones.len().min(MAX_DISCOVERED_SLOTS);
        for (idx, &btn) in self.discovered_buttons.iter().enumerate() {
            if idx < count {
                place(btn, left, y, form, h, true);
                y += h + pad / 2;
            }
        }
        y += pad / 2;
        let btn_w = ((form - pad) / 2).min(self.scale(220)).max(self.scale(130));
        place(self.pair_discover, left, y, btn_w, h, true);
        place(self.pair_manual, left + btn_w + pad, y, btn_w, h, true);
        place(self.status, left, y + h + pad, form, h * 2, true);
    }

    fn layout_pairing_manual_form(
        &self,
        frame: PairingFrame,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let PairingFrame {
            left,
            top,
            form,
            pad,
            h,
            ..
        } = frame;
        let mut y = top + h + pad;
        place(self.address.label, left, y, form, h, true);
        place(self.address.input, left, y + h - pad / 2, form, h, true);
        y += h * 2;
        place(self.transport, left, y, form, h, true);
        y += h + pad;
        let btn_w = ((form - pad) / 2).min(self.scale(220)).max(self.scale(130));
        place(self.pair, left, y, btn_w, h, true);
        place(self.pair_qr, left + btn_w + pad, y, btn_w, h, true);
        y += h + pad / 2;
        place(self.pair_discover, left, y, btn_w, h, true);
        place(self.status, left, y + h + pad, form, h * 2, true);
    }

    fn layout_pairing_qr(
        &self,
        frame: PairingFrame,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let PairingFrame {
            rect,
            left,
            top,
            form,
            pad,
            h,
        } = frame;
        place(self.transport, left, top + h, form, h, true);
        let wide_three = form >= self.scale(480);
        let btn_rows = if wide_three { 1 } else { 2 };
        let btn_y = if self.qr.is_some() {
            let qr_y = top + h * 2 + pad;
            let reserved = qr_y + h * (btn_rows + 2) + pad * (btn_rows + 2);
            let qr_side = (rect.bottom - reserved)
                .min(form)
                .min(self.scale(260))
                .max(self.scale(150));
            let qr_x = left + (form - qr_side) / 2;
            place(self.qr_view, qr_x, qr_y, qr_side, qr_side, true);
            qr_y + qr_side + pad
        } else {
            top + h * 2 + pad
        };
        if wide_three {
            let btn_w = (form - pad * 2) / 3;
            place(self.pair, left, btn_y, btn_w, h, true);
            place(self.pair_qr, left + btn_w + pad, btn_y, btn_w, h, true);
            place(
                self.pair_manual,
                left + (btn_w + pad) * 2,
                btn_y,
                btn_w,
                h,
                true,
            );
            place(self.status, left, btn_y + h + pad, form, h * 2, true);
        } else {
            let btn_w = ((form - pad) / 2).max(self.scale(116));
            place(self.pair, left, btn_y, btn_w, h, true);
            place(self.pair_qr, left + btn_w + pad, btn_y, btn_w, h, true);
            place(self.pair_manual, left, btn_y + h + pad / 2, form, h, true);
            place(
                self.status,
                left,
                btn_y + h * 2 + pad + pad / 2,
                form,
                h * 2,
                true,
            );
        }
    }

    fn layout_pairing_manual_pending(
        &self,
        frame: PairingFrame,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let PairingFrame {
            left,
            top,
            form,
            pad,
            h,
            ..
        } = frame;
        place(self.transport, left, top + h, form, h, true);
        let btn_y = if self.manual_pending.is_some() {
            let card_y = top + h * 2 + pad;
            let card_h = self.scale(128).max(h * 3);
            place(self.sas_view, left, card_y, form, card_h, true);
            card_y + card_h + pad
        } else {
            top + h * 2 + pad
        };
        let btn_w = ((form - pad) / 2).min(self.scale(220)).max(self.scale(130));
        place(self.pair, left, btn_y, btn_w, h, true);
        place(self.pair_qr, left + btn_w + pad, btn_y, btn_w, h, true);
        place(self.status, left, btn_y + h + pad, form, h * 2, true);
    }

    fn hide_pairing_controls(&self, place: &impl Fn(HWND, i32, i32, i32, i32, bool)) {
        for hidden in [
            self.pair_heading,
            self.address.label,
            self.address.input,
            self.transport,
            self.pair,
            self.pair_qr,
            self.pair_discover,
            self.pair_manual,
            self.qr_view,
            self.sas_view,
        ] {
            place(hidden, 0, 0, 1, 1, false);
        }
        for &btn in &self.discovered_buttons {
            place(btn, 0, 0, 1, 1, false);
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
        self.volumes.hide_all(place);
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

        let overlay = self.ops.overlay_active() || self.volumes.open;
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
        self.volumes.place(
            connected,
            self.ops.prompt.is_some() || self.ops.conflict.is_some(),
            [pad, width, h, button],
            icon_btn,
            self.scale(74),
            place,
        );
        self.ops.place(
            connected,
            self.tabs.open || self.volumes.open,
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
        let is_qr = pair.method == PairingMethod::Qr;
        let qr_target = is_qr.then(|| (pair.url.clone(), pair.device_name.clone()));
        let url_for_label = pair.url.clone();
        let transport = TransportMode::detect(&url_for_label);
        match Connection::start(pair) {
            Ok(c) => {
                self.discovery = None;
                self.qr = None;
                self.manual_pending = None;
                self.active_qr_target = qr_target;
                self.pairing_mode = if is_qr {
                    PairingScreenMode::QrPending
                } else {
                    PairingScreenMode::ManualPending
                };
                self.uia.set_sender(Some(c.input.clone()));
                self.connection = Some(c);
                text(
                    self.pair_heading,
                    if is_qr {
                        "Preparing QR pairing code"
                    } else {
                        "Requesting pairing on your phone"
                    },
                );
                text(
                    self.transport,
                    &format!("{} · {url_for_label}", transport.label()),
                );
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
                text(self.pair_manual, "Manual address");
                self.layout();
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
        let heading = display.device_name.as_deref().map_or_else(
            || "Scan QR code on your phone".to_owned(),
            |name| format!("{name} · Scan QR on your phone"),
        );
        text(self.pair_heading, &heading);
        text(
            self.transport,
            &format!("{} · {}", display.transport.label(), display.url),
        );
        text(
            self.status,
            &format!(
                "Scan this QR code in ZeEx on your phone to confirm pairing · {remaining}s left"
            ),
        );
        text(self.pair, "Cancel");
        text(self.pair_qr, "New QR code");
        text(self.pair_manual, "Manual address");
        self.pairing_mode = PairingScreenMode::QrPending;
        self.manual_pending = None;
        self.qr = Some(QrState {
            code,
            expires_at_unix_secs: display.expires_at_unix_secs,
            transport: display.transport,
            last_remaining: remaining,
        });
        self.layout();
        invalidate(self.qr_view);
    }

    fn show_manual_pending(&mut self, display: &ManualPendingDisplay) {
        let remaining = display.expires_at_unix_secs.saturating_sub(now_unix_secs());
        text(self.pair_heading, "Confirm pairing on your phone");
        text(
            self.transport,
            &format!("{} · {}", display.transport.label(), display.url),
        );
        let (sas_accessible, status_msg) = match display.verification_code.as_deref() {
            Some(code) => (
                format!("Verification code {code}. Match this 6-digit code on your phone."),
                format!("Check that {code} matches the request on your phone · {remaining}s left"),
            ),
            None => (
                "Trusted HTTP — unencrypted local network. Approve on your phone.".to_owned(),
                format!("Approve this Trusted HTTP request on your phone · {remaining}s left"),
            ),
        };
        text(self.sas_view, &sas_accessible);
        text(self.status, &status_msg);
        text(self.pair, "Cancel");
        text(self.pair_qr, "Show QR code");
        self.pairing_mode = PairingScreenMode::ManualPending;
        self.qr = None;
        self.manual_pending = Some(ManualPendingState {
            transport: display.transport,
            verification_code: display.verification_code.clone(),
            expires_at_unix_secs: display.expires_at_unix_secs,
            last_remaining: remaining,
        });
        self.layout();
        invalidate(self.sas_view);
    }

    fn focus_pairing_target(&self, target: PairingFocusTarget) {
        match target {
            PairingFocusTarget::Address => unsafe {
                let _ = SetFocus(Some(self.address.input));
            },
        }
    }

    fn enter_manual_form(&mut self, status_message: Option<&str>) {
        self.discovery = None;
        self.qr = None;
        self.manual_pending = None;
        self.active_qr_target = None;
        self.pairing_mode = PairingScreenMode::ManualForm;
        text(self.pair_heading, "Connect to your phone");
        text(self.pair, "Request pairing");
        text(self.pair_qr, "Show QR code");
        text(self.pair_discover, "Search local network");
        set_enabled(self.pair_discover, true);
        if let Some(message) = status_message {
            text(self.status, message);
        }
        self.sync_transport_mode();
        self.layout();
        self.focus_pairing_target(PairingFocusTarget::Address);
    }

    fn enter_device_picker(&mut self, status_message: &str) {
        self.discovery = None;
        self.qr = None;
        self.manual_pending = None;
        self.active_qr_target = None;
        self.pairing_mode = PairingScreenMode::DevicePicker;
        text(self.pair_heading, "Select a phone on this local network");
        text(self.pair_discover, "Search again");
        set_enabled(self.pair_discover, true);
        text(self.pair_manual, "Enter address manually");
        text(self.status, status_message);
        for (idx, &btn) in self.discovered_buttons.iter().enumerate() {
            if let Some(phone) = self.discovered_phones.get(idx) {
                let mode = match phone.transport_mode {
                    TransportSecurityMode::Tls => "HTTPS",
                    TransportSecurityMode::HttpTrustedNetwork => "Trusted HTTP",
                };
                let label = format!("{} · {mode} · {}", phone.device_name, phone.url);
                text(btn, &label);
            }
        }
        self.layout();
        if let Some(&first_btn) = self.discovered_buttons.first() {
            unsafe {
                let _ = SetFocus(Some(first_btn));
            }
        }
    }

    fn start_lan_discovery(&mut self) {
        if let Some(connection) = self.connection.take() {
            self.uia.set_sender(None);
            connection.close();
        }
        self.qr = None;
        self.manual_pending = None;
        self.active_qr_target = None;
        self.discovered_phones.clear();
        self.pairing_mode = PairingScreenMode::Discovering;
        text(self.pair_heading, "Connect to your phone");
        text(
            self.status,
            "Searching local network for phones running ZeEx…",
        );
        text(self.pair_manual, "Enter address manually");
        text(self.pair_discover, "Searching…");
        set_enabled(self.pair_discover, false);
        self.layout();
        match LanDiscovery::start(DISCOVERY_TIMEOUT) {
            Ok(discovery) => self.discovery = Some(discovery),
            Err(_) => self.enter_manual_form(Some(
                "Local network discovery is unavailable. Enter your phone's address above.",
            )),
        }
    }

    fn poll_lan_discovery(&mut self) {
        let discovered = self
            .discovery
            .as_ref()
            .and_then(|d| d.receiver.try_recv().ok());
        let Some(phones) = discovered else {
            return;
        };
        self.discovery = None;
        set_enabled(self.pair_discover, true);
        if self.pairing_mode != PairingScreenMode::Discovering || self.folder.is_some() {
            return;
        }
        self.discovered_phones = phones;
        match self.discovered_phones.as_slice() {
            [] => self.enter_manual_form(Some(
                "No phones found on this local network. Turn on PC access on your phone, search again, or enter its address above.",
            )),
            [only] => {
                let url = only.url.clone();
                let name = only.device_name.clone();
                text(self.address.input, &url);
                self.connect_with(Pairing::with_qr(url, Some(name)));
            }
            _ => self.enter_device_picker("Choose a phone to generate a QR pairing code."),
        }
    }

    fn start_manual_pairing(&mut self) {
        let raw_url = read(self.address.input);
        match validate_manual_address(&raw_url) {
            Ok((url, _)) => {
                if let Some(connection) = self.connection.take() {
                    self.uia.set_sender(None);
                    connection.close();
                }
                self.connect_with(Pairing::with_manual(url));
            }
            Err(error) => {
                text(self.status, &error.message);
                self.focus_pairing_target(error.focus);
            }
        }
    }

    fn start_qr_pairing(&mut self) {
        let (url, device_name) = if self.pairing_mode == PairingScreenMode::QrPending
            && let Some(target) = self.active_qr_target.clone()
        {
            target
        } else {
            let raw_url = read(self.address.input);
            match validate_manual_address(&raw_url) {
                Ok((validated, _)) => (validated, None),
                Err(error) => {
                    text(self.status, &error.message);
                    self.focus_pairing_target(error.focus);
                    return;
                }
            }
        };
        if let Some(connection) = self.connection.take() {
            self.uia.set_sender(None);
            connection.close();
        }
        self.connect_with(Pairing::with_qr(url, device_name));
    }

    fn select_discovered_phone(&mut self, slot: usize) {
        let Some(phone) = self.discovered_phones.get(slot).cloned() else {
            return;
        };
        let url = phone.url;
        text(self.address.input, &url);
        if let Some(connection) = self.connection.take() {
            self.uia.set_sender(None);
            connection.close();
        }
        self.connect_with(Pairing::with_qr(url, Some(phone.device_name)));
    }

    pub(super) fn handle_pairing_enter(&mut self) -> bool {
        if self.pairing_mode == PairingScreenMode::ManualForm && self.connection.is_none() {
            self.start_manual_pairing();
            return true;
        }
        false
    }

    pub(super) fn cancel_pairing(&mut self) {
        if self.connection.is_some() {
            if let Some(connection) = self.connection.take() {
                self.uia.set_sender(None);
                connection.close();
            }
            if self.discovered_phones.len() > 1 {
                self.enter_device_picker("Pairing cancelled. Choose a phone to try again.");
            } else {
                self.enter_manual_form(Some("Pairing cancelled."));
            }
        }
    }

    fn end(&mut self, reason: &str) {
        self.uia.set_sender(None);
        if let Some(connection) = self.connection.take() {
            connection.close();
        }
        self.discovery = None;
        self.qr = None;
        self.manual_pending = None;
        self.active_qr_target = None;
        self.connected_policy = None;
        self.tabs.reset();
        self.ops.reset();
        self.volumes.reset();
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
        self.enter_manual_form(Some(reason));
    }

    fn click(&mut self, id: usize) {
        match id {
            PAIR if self.connection.is_none() => self.start_manual_pairing(),
            PAIR if self.folder.is_none() => self.cancel_pairing(),
            PAIR_QR => self.start_qr_pairing(),
            PAIR_DISCOVER => self.start_lan_discovery(),
            PAIR_MANUAL => {
                if let Some(connection) = self.connection.take() {
                    self.uia.set_sender(None);
                    connection.close();
                }
                self.enter_manual_form(Some(
                    "Enter the phone address from PC access to request pairing or show a QR code.",
                ));
            }
            _ if (DISCOVERED_DEVICE..DISCOVERED_DEVICE + MAX_DISCOVERED_SLOTS).contains(&id) => {
                self.select_discovered_phone(id - DISCOVERED_DEVICE);
            }
            PAIR | EXIT => {
                if self.editors.has_unsaved_text() {
                    self.request_close_text_editor(editors::CloseTarget::Disconnect);
                } else {
                    self.end("Disconnected. Pair again to reconnect.");
                }
            }
            BACK => self.submit(FolderWindow::back()),
            _ => {
                if !self.editors_click(id) && !self.volumes_click(id) && !self.ops_click(id) {
                    self.tab_click(id);
                }
            }
        }
    }

    fn update_pairing_countdown(&mut self) {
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
        if let Some(pending) = self.manual_pending.as_mut() {
            let remaining = pending.expires_at_unix_secs.saturating_sub(now_unix_secs());
            if remaining != pending.last_remaining {
                pending.last_remaining = remaining;
                let message = if remaining == 0 {
                    "Pairing request expired. Request pairing again.".to_owned()
                } else if let Some(code) = pending.verification_code.as_deref() {
                    format!(
                        "Check that {code} matches the request on your phone · {remaining}s left"
                    )
                } else {
                    format!(
                        "{} · Approve on your phone ({remaining}s left)",
                        pending.transport.label()
                    )
                };
                text(self.status, &message);
            }
        }
    }

    fn start_initial_pairing(&mut self, initial_pair: Option<Pairing>, auto_discover: bool) {
        if let Some(pair) = initial_pair {
            text(self.address.input, &pair.url);
            self.sync_transport_mode();
            self.connect_with(pair);
        } else if auto_discover {
            self.start_lan_discovery();
        } else {
            self.enter_manual_form(None);
        }
    }

    fn tick(&mut self) {
        self.poll_lan_discovery();
        while let Some(update) = self
            .connection
            .as_ref()
            .and_then(|c| c.updates.try_recv().ok())
        {
            match update {
                Update::QrChallenge(display) => self.show_qr(&display),
                Update::ManualPending(display) => self.show_manual_pending(&display),
                Update::Connected(policy) => {
                    self.connected_policy = Some(policy);
                    self.refresh_settings_copy();
                }
                Update::Folder(folder) => {
                    self.qr = None;
                    self.manual_pending = None;
                    self.active_qr_target = None;
                    self.display(*folder);
                }
                Update::Volumes(items) => {
                    if self.volumes.update(items) {
                        self.layout();
                    }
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
        self.update_pairing_countdown();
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
                    && !app.volumes.open
                    && !app.ops.overlay_active()
                    && !app.editors.overlay_active() =>
            {
                let paths = shell::read_dropped_paths(HDROP(w.0 as *mut _));
                if app.folder.as_ref().is_some_and(|w| w.readonly) {
                    text(app.status, "Read-only folder — cannot upload here.");
                } else if !paths.is_empty() {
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
    auto_discover: bool,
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
        register_sas_class(instance)?;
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
        app.start_initial_pairing(initial_pair, auto_discover);
        APP.with(|state| state.replace(Some(app)));
        if activate {
            show(root, true);
            if !auto_discover {
                let _ = SetFocus(Some(first));
            }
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
        run_window(None, true, None, true)
    }
    #[cfg(not(test))]
    {
        run_window(None, true, true)
    }
}

#[cfg(test)]
fn run_for_test(
    pair: Option<Pairing>,
    ready: std::sync::mpsc::Sender<TestWindowHandle>,
) -> Result<()> {
    run_window(pair, false, Some(ready), false)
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
