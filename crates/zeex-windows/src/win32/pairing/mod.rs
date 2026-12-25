mod layout;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT},
    UI::{
        Controls::EM_SETLIMITTEXT,
        Input::KeyboardAndMouse::SetFocus,
        WindowsAndMessaging::{
            DefWindowProcW, ES_AUTOHSCROLL, RegisterClassW, WINDOW_STYLE, WM_ERASEBKGND, WM_PAINT,
            WNDCLASSW, WS_BORDER, WS_TABSTOP,
        },
    },
};
use windows::core::{Error, HSTRING, PCWSTR, Result, w};
use zeex_client::DiscoveredPhoneEndpoint;
use zeex_core::TransportSecurityMode;
use zeex_ui::Palette;

use crate::connection::{
    Connection, LanDiscovery, ManualPendingDisplay, Pairing, PairingFocusTarget, PairingMethod,
    QrDisplay, TransportMode, validate_manual_address,
};
use crate::qr::QrCode;

use super::{
    APP, App, bounds, control, create_owner_button, invalidate, read, send, set_enabled, text,
    theme,
};

pub(super) const PAIR: usize = 101;
pub(super) const PAIR_QR: usize = 105;
pub(super) const ADDRESS_INPUT: usize = 106;
pub(super) const TRANSPORT_LABEL: usize = 109;
pub(super) const QR_VIEW: usize = 117;
pub(super) const PAIR_DISCOVER: usize = 400;
pub(super) const PAIR_MANUAL: usize = 401;
pub(super) const SAS_VIEW: usize = 402;
const PAIR_HEADING: usize = 403;
pub(super) const DISCOVERED_DEVICE: usize = 410;
pub(super) const MAX_DISCOVERED_SLOTS: usize = 6;
const QR_VIEW_CLASS: &str = "ZeExQrView";
const SAS_VIEW_CLASS: &str = "ZeExSasView";
const DISCOVERY_TIMEOUT: Duration = Duration::from_millis(1200);

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

pub(super) fn register_qr_class(instance: HINSTANCE) -> Result<()> {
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
            app.pairing.paint_qr(hwnd, app.dpi, app.palette);
            Some(())
        });
        if painted.is_none() {
            theme::paint_surface_fallback(hwnd);
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

pub(super) fn register_sas_class(instance: HINSTANCE) -> Result<()> {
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
            app.pairing
                .paint_sas(hwnd, app.dpi, app.font_scale_pct, app.palette);
            Some(())
        });
        if painted.is_none() {
            theme::paint_surface_fallback(hwnd);
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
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

pub(super) struct PairingPanel {
    heading: HWND,
    address: Field,
    transport: HWND,
    pair: HWND,
    pair_qr: HWND,
    pair_discover: HWND,
    pair_manual: HWND,
    qr_view: HWND,
    sas_view: HWND,
    discovered_buttons: Vec<HWND>,
    mode: PairingScreenMode,
    discovery: Option<LanDiscovery>,
    discovered_phones: Vec<DiscoveredPhoneEndpoint>,
    active_qr_target: Option<(String, Option<String>)>,
    qr: Option<QrState>,
    manual_pending: Option<ManualPendingState>,
}

impl PairingPanel {
    pub(super) fn new(root: HWND) -> Result<Self> {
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
        Ok(Self {
            heading: control(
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
            mode: PairingScreenMode::ManualForm,
            discovery: None,
            discovered_phones: Vec::new(),
            active_qr_target: None,
            qr: None,
            manual_pending: None,
        })
    }

    pub(super) const fn address_input(&self) -> HWND {
        self.address.input
    }

    pub(super) fn sync_transport_mode(&self) {
        if self.mode == PairingScreenMode::ManualForm {
            let mode = TransportMode::detect(&read(self.address.input));
            text(self.transport, mode.label());
        }
    }

    pub(super) fn clear_pending_on_folder(&mut self) {
        self.qr = None;
        self.manual_pending = None;
        self.active_qr_target = None;
    }

    pub(super) fn reset_for_disconnect(&mut self) {
        self.discovery = None;
        self.qr = None;
        self.manual_pending = None;
        self.active_qr_target = None;
    }

    fn paint_qr(&self, hwnd: HWND, dpi: u16, palette: Palette) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(hwnd, &raw mut ps) };
        let rect = bounds(hwnd);
        if let Some(qr) = self.qr.as_ref() {
            theme::with_renderer(|drawing| drawing.render_qr(hdc, &rect, dpi, palette, &qr.code));
        }
        unsafe {
            let _ = EndPaint(hwnd, &raw const ps);
        }
    }

    fn paint_sas(&self, hwnd: HWND, dpi: u16, font_scale_pct: u16, palette: Palette) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(hwnd, &raw mut ps) };
        let rect = bounds(hwnd);
        if let Some(pending) = self.manual_pending.as_ref() {
            let code = pending.verification_code.as_deref();
            theme::with_renderer(|drawing| {
                drawing.render_sas_card(hdc, &rect, dpi, font_scale_pct, palette, code)
            });
        }
        unsafe {
            let _ = EndPaint(hwnd, &raw const ps);
        }
    }

    pub(super) fn update_countdown(&mut self, status: HWND) {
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
                text(status, &message);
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
                text(status, &message);
            }
        }
    }

    fn focus_target(&self, target: PairingFocusTarget) {
        match target {
            PairingFocusTarget::Address => unsafe {
                let _ = SetFocus(Some(self.address.input));
            },
        }
    }
}

impl App {
    fn connect_with(&mut self, pair: Pairing) {
        let is_qr = pair.method == PairingMethod::Qr;
        let qr_target = is_qr.then(|| (pair.url.clone(), pair.device_name.clone()));
        let url_for_label = pair.url.clone();
        let transport = TransportMode::detect(&url_for_label);
        match Connection::start(pair) {
            Ok(c) => {
                self.pairing.discovery = None;
                self.pairing.qr = None;
                self.pairing.manual_pending = None;
                self.pairing.active_qr_target = qr_target;
                self.pairing.mode = if is_qr {
                    PairingScreenMode::QrPending
                } else {
                    PairingScreenMode::ManualPending
                };
                self.uia.set_sender(Some(c.input.clone()));
                self.connection = Some(c);
                text(
                    self.pairing.heading,
                    if is_qr {
                        "Preparing QR pairing code"
                    } else {
                        "Requesting pairing on your phone"
                    },
                );
                text(
                    self.pairing.transport,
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
                text(self.pairing.pair, "Cancel");
                text(
                    self.pairing.pair_qr,
                    if is_qr { "New QR code" } else { "Show QR code" },
                );
                text(self.pairing.pair_manual, "Manual address");
                self.layout();
                invalidate(self.pairing.pair);
                invalidate(self.pairing.pair_qr);
            }
            Err(_) => text(self.status, "Cannot start connection. Try again."),
        }
    }

    pub(super) fn show_qr(&mut self, display: &QrDisplay) {
        let Some(code) = QrCode::encode(display.payload.as_bytes()) else {
            self.end("Cannot render QR pairing payload from phone.");
            return;
        };
        let remaining = display.expires_at_unix_secs.saturating_sub(now_unix_secs());
        let heading = display.device_name.as_deref().map_or_else(
            || "Scan QR code on your phone".to_owned(),
            |name| format!("{name} · Scan QR on your phone"),
        );
        text(self.pairing.heading, &heading);
        text(
            self.pairing.transport,
            &format!("{} · {}", display.transport.label(), display.url),
        );
        text(
            self.status,
            &format!(
                "Scan this QR code in ZeEx on your phone to confirm pairing · {remaining}s left"
            ),
        );
        text(self.pairing.pair, "Cancel");
        text(self.pairing.pair_qr, "New QR code");
        text(self.pairing.pair_manual, "Manual address");
        self.pairing.mode = PairingScreenMode::QrPending;
        self.pairing.manual_pending = None;
        self.pairing.qr = Some(QrState {
            code,
            expires_at_unix_secs: display.expires_at_unix_secs,
            transport: display.transport,
            last_remaining: remaining,
        });
        self.layout();
        invalidate(self.pairing.qr_view);
    }

    pub(super) fn show_manual_pending(&mut self, display: &ManualPendingDisplay) {
        let remaining = display.expires_at_unix_secs.saturating_sub(now_unix_secs());
        text(self.pairing.heading, "Confirm pairing on your phone");
        text(
            self.pairing.transport,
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
        text(self.pairing.sas_view, &sas_accessible);
        text(self.status, &status_msg);
        text(self.pairing.pair, "Cancel");
        text(self.pairing.pair_qr, "Show QR code");
        self.pairing.mode = PairingScreenMode::ManualPending;
        self.pairing.qr = None;
        self.pairing.manual_pending = Some(ManualPendingState {
            transport: display.transport,
            verification_code: display.verification_code.clone(),
            expires_at_unix_secs: display.expires_at_unix_secs,
            last_remaining: remaining,
        });
        self.layout();
        invalidate(self.pairing.sas_view);
    }

    pub(super) fn enter_manual_form(&mut self, status_message: Option<&str>) {
        self.pairing.reset_for_disconnect();
        self.pairing.mode = PairingScreenMode::ManualForm;
        text(self.pairing.heading, "Connect to your phone");
        text(self.pairing.pair, "Request pairing");
        text(self.pairing.pair_qr, "Show QR code");
        text(self.pairing.pair_discover, "Search local network");
        set_enabled(self.pairing.pair_discover, true);
        if let Some(message) = status_message {
            text(self.status, message);
        }
        self.pairing.sync_transport_mode();
        self.layout();
        self.pairing.focus_target(PairingFocusTarget::Address);
    }

    fn enter_device_picker(&mut self, status_message: &str) {
        self.pairing.reset_for_disconnect();
        self.pairing.mode = PairingScreenMode::DevicePicker;
        text(self.pairing.heading, "Select a phone on this local network");
        text(self.pairing.pair_discover, "Search again");
        set_enabled(self.pairing.pair_discover, true);
        text(self.pairing.pair_manual, "Enter address manually");
        text(self.status, status_message);
        for (idx, &btn) in self.pairing.discovered_buttons.iter().enumerate() {
            if let Some(phone) = self.pairing.discovered_phones.get(idx) {
                let mode = match phone.transport_mode {
                    TransportSecurityMode::Tls => "HTTPS",
                    TransportSecurityMode::HttpTrustedNetwork => "Trusted HTTP",
                };
                let label = format!("{} · {mode} · {}", phone.device_name, phone.url);
                text(btn, &label);
            }
        }
        self.layout();
        if let Some(&first_btn) = self.pairing.discovered_buttons.first() {
            unsafe {
                let _ = SetFocus(Some(first_btn));
            }
        }
    }

    fn start_lan_discovery(&mut self) {
        self.close_connection();
        self.pairing.clear_pending_on_folder();
        self.pairing.discovered_phones.clear();
        self.pairing.mode = PairingScreenMode::Discovering;
        text(self.pairing.heading, "Connect to your phone");
        text(
            self.status,
            "Searching local network for phones running ZeEx…",
        );
        text(self.pairing.pair_manual, "Enter address manually");
        text(self.pairing.pair_discover, "Searching…");
        set_enabled(self.pairing.pair_discover, false);
        self.layout();
        match LanDiscovery::start(DISCOVERY_TIMEOUT) {
            Ok(discovery) => self.pairing.discovery = Some(discovery),
            Err(_) => self.enter_manual_form(Some(
                "Local network discovery is unavailable. Enter your phone's address above.",
            )),
        }
    }

    pub(super) fn poll_lan_discovery(&mut self) {
        let discovered = self
            .pairing
            .discovery
            .as_ref()
            .and_then(|d| d.receiver.try_recv().ok());
        let Some(phones) = discovered else {
            return;
        };
        self.pairing.discovery = None;
        set_enabled(self.pairing.pair_discover, true);
        if self.pairing.mode != PairingScreenMode::Discovering || self.folder.is_some() {
            return;
        }
        self.pairing.discovered_phones = phones;
        match self.pairing.discovered_phones.as_slice() {
            [] => self.enter_manual_form(Some(
                "No phones found on this local network. Turn on PC access on your phone, search again, or enter its address above.",
            )),
            [only] => {
                let url = only.url.clone();
                let name = only.device_name.clone();
                text(self.pairing.address.input, &url);
                self.connect_with(Pairing::with_qr(url, Some(name)));
            }
            _ => self.enter_device_picker("Choose a phone to generate a QR pairing code."),
        }
    }

    fn start_manual_pairing(&mut self) {
        let raw_url = read(self.pairing.address.input);
        match validate_manual_address(&raw_url) {
            Ok((url, _)) => {
                self.close_connection();
                self.connect_with(Pairing::with_manual(url));
            }
            Err(error) => {
                text(self.status, &error.message);
                self.pairing.focus_target(error.focus);
            }
        }
    }

    fn start_qr_pairing(&mut self) {
        let (url, device_name) = if self.pairing.mode == PairingScreenMode::QrPending
            && let Some(target) = self.pairing.active_qr_target.clone()
        {
            target
        } else {
            let raw_url = read(self.pairing.address.input);
            match validate_manual_address(&raw_url) {
                Ok((validated, _)) => (validated, None),
                Err(error) => {
                    text(self.status, &error.message);
                    self.pairing.focus_target(error.focus);
                    return;
                }
            }
        };
        self.close_connection();
        self.connect_with(Pairing::with_qr(url, device_name));
    }

    fn select_discovered_phone(&mut self, slot: usize) {
        let Some(phone) = self.pairing.discovered_phones.get(slot).cloned() else {
            return;
        };
        let url = phone.url;
        text(self.pairing.address.input, &url);
        self.close_connection();
        self.connect_with(Pairing::with_qr(url, Some(phone.device_name)));
    }

    pub(super) fn handle_pairing_enter(&mut self) -> bool {
        if self.pairing.mode == PairingScreenMode::ManualForm && self.connection.is_none() {
            self.start_manual_pairing();
            return true;
        }
        false
    }

    pub(super) fn cancel_pairing(&mut self) {
        if self.connection.is_some() {
            self.close_connection();
            if self.pairing.discovered_phones.len() > 1 {
                self.enter_device_picker("Pairing cancelled. Choose a phone to try again.");
            } else {
                self.enter_manual_form(Some("Pairing cancelled."));
            }
        }
    }

    pub(super) fn start_initial_pairing(
        &mut self,
        initial_pair: Option<Pairing>,
        auto_discover: bool,
    ) {
        if let Some(pair) = initial_pair {
            text(self.pairing.address.input, &pair.url);
            self.pairing.sync_transport_mode();
            self.connect_with(pair);
        } else if auto_discover {
            self.start_lan_discovery();
        } else {
            self.enter_manual_form(None);
        }
    }

    pub(super) fn pairing_click(&mut self, id: usize) -> bool {
        match id {
            PAIR if self.connection.is_none() => self.start_manual_pairing(),
            PAIR if self.folder.is_none() => self.cancel_pairing(),
            PAIR_QR => self.start_qr_pairing(),
            PAIR_DISCOVER => self.start_lan_discovery(),
            PAIR_MANUAL => {
                self.close_connection();
                self.enter_manual_form(Some(
                    "Enter the phone address from PC access to request pairing or show a QR code.",
                ));
            }
            _ if (DISCOVERED_DEVICE..DISCOVERED_DEVICE + MAX_DISCOVERED_SLOTS).contains(&id) => {
                self.select_discovered_phone(id - DISCOVERED_DEVICE);
            }
            _ => return false,
        }
        true
    }
}
