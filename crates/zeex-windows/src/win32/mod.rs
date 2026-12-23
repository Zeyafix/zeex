mod drawing;
mod list;
mod navigation;
mod theme;
mod uia;
#[cfg(test)]
mod uia_test;

use std::cell::RefCell;
use std::time::Instant;
use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::Gdi::{
        CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLOR_WINDOW, CreateFontW, DEFAULT_CHARSET,
        DeleteObject, GetSysColorBrush, HFONT, InvalidateRect, OUT_DEFAULT_PRECIS,
    },
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Controls::EM_SETLIMITTEXT,
        HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
            SetProcessDpiAwarenessContext,
        },
        Input::KeyboardAndMouse::SetFocus,
        WindowsAndMessaging::{
            BS_OWNERDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW,
            ES_AUTOHSCROLL, ES_PASSWORD, GetClientRect, GetMessageW, GetWindowTextW, HMENU,
            IDC_ARROW, IsDialogMessageW, LoadCursorW, MSG, PostQuitMessage, RegisterClassW,
            SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
            SetTimer, SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE,
            WINDOW_STYLE, WM_COMMAND, WM_DESTROY, WM_DPICHANGED, WM_SETFONT, WM_SETTINGCHANGE,
            WM_SIZE, WM_TIMER, WNDCLASSW, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN,
            WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VSCROLL,
        },
    },
};
use windows::core::{Error, HSTRING, PCWSTR, Result, w};
use zeex_core::SessionAction;
use zeex_ui::{DEFAULT_FONT_SCALE_PCT, FocusTarget, FolderWindow, Palette, ROW_STYLE};

use crate::connection::{Connection, FolderUpdate, Input, Pairing, Update};
use drawing::Drawing;
use list::{LIST_CLASS, read_font_scale_pct, read_reduced_motion, register_list_class};
use uia::UiaBridge;

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

const LIST: usize = 100;
const PAIR: usize = 101;
const BACK: usize = 102;
const THEME: usize = 103;
const EXIT: usize = 104;

fn send(hwnd: HWND, msg: u32, w: usize, l: isize) -> isize {
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(w)), Some(LPARAM(l))).0 }
}

fn text(hwnd: HWND, value: &str) {
    unsafe {
        let _ = SetWindowTextW(hwnd, &HSTRING::from(value));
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

struct Field {
    label: HWND,
    input: HWND,
}

impl Field {
    fn new(parent: HWND, label: PCWSTR, secret: bool) -> Result<Self> {
        let style = ES_AUTOHSCROLL | if secret { ES_PASSWORD } else { 0 };
        let label = control(parent, w!("STATIC"), label, 0, WINDOW_STYLE::default())?;
        let input = control(
            parent,
            w!("EDIT"),
            w!(""),
            0,
            WS_TABSTOP | WS_BORDER | WINDOW_STYLE(style.unsigned_abs()),
        )?;
        send(input, EM_SETLIMITTEXT, 500, 0);
        Ok(Self { label, input })
    }
}

struct App {
    root: HWND,
    address: Field,
    fingerprint: Field,
    code: Field,
    pair: HWND,
    back: HWND,
    theme: HWND,
    disconnect: HWND,
    status: HWND,
    list: HWND,
    tabs: navigation::TabBar,
    drawing: Drawing,
    palette: Palette,
    dpi: u16,
    font_scale_pct: u16,
    reduced_motion: bool,
    font: HFONT,
    connection: Option<Connection>,
    folder: Option<FolderWindow>,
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
        let uia = UiaBridge::new(list, 96);
        let app = Self {
            root,
            address: Field::new(root, w!("Phone address (https://host:port)"), false)?,
            fingerprint: Field::new(root, w!("Certificate fingerprint (SHA-256)"), false)?,
            code: Field::new(root, w!("One-time code"), true)?,
            pair: button(w!("Connect"), PAIR)?,
            back: button(w!("Up"), BACK)?,
            theme: button(w!("Dark theme"), THEME)?,
            disconnect: button(w!("Disconnect"), EXIT)?,
            status: control(
                root,
                w!("STATIC"),
                w!("Enter the details from Pair PC on your phone."),
                0,
                WINDOW_STYLE::default(),
            )?,
            list,
            tabs: navigation::TabBar::new(root)?,
            drawing: Drawing::new()?,
            palette: Palette::LIGHT,
            dpi: 96,
            font_scale_pct: read_font_scale_pct(),
            reduced_motion: read_reduced_motion(),
            font: HFONT::default(),
            connection: None,
            folder: None,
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
            self.layout();
            if !previous.is_invalid() {
                let _ = DeleteObject(previous.into());
            }
            self.sync_scrollbar();
            self.sync_uia();
            invalidate(self.list);
        }
    }

    fn layout(&self) {
        let rect = bounds(self.root);
        let pad = self.scale(i32::from(ROW_STYLE.gutter));
        let width = rect.right - pad * 2;
        let button = self.scale(120).min((width - pad) / 4);
        let h = self.scale(36);
        let connected = self.folder.is_some();
        let place = |item: HWND, x: i32, y: i32, w: i32, height: i32, visible: bool| unsafe {
            send(item, WM_SETFONT, self.font.0 as usize, 1);
            let _ = SetWindowPos(
                item,
                None,
                x,
                y,
                w.max(1),
                height.max(1),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            show(item, visible);
            if visible {
                invalidate(item);
            }
        };
        let form = width.min(self.scale(580));
        let left = (rect.right - form) / 2;
        let mut y = pad * 2;
        for field in [&self.address, &self.fingerprint, &self.code] {
            place(field.label, left, y, form, h, !connected);
            place(field.input, left, y + h - pad / 2, form, h, !connected);
            y += h * 2 + pad;
        }
        place(self.pair, left, y, button, h, !connected);
        place(
            self.theme,
            rect.right - 2 * button - 2 * pad,
            pad,
            button,
            h,
            connected,
        );
        place(
            self.disconnect,
            rect.right - button - pad,
            pad,
            button,
            h,
            connected,
        );
        self.tabs.place([pad, width, h, button], place);
        place(
            self.back,
            pad + button,
            pad,
            button,
            h,
            connected && !self.tabs.open,
        );
        let top = h + 2 * pad;
        if connected {
            place(self.status, pad, top + h, width, h, !self.tabs.open);
        } else {
            place(self.status, left, y + h + pad, form, h * 2, true);
        }
        place(
            self.list,
            0,
            top + 2 * h,
            rect.right,
            rect.bottom - top - 2 * h,
            connected && !self.tabs.open,
        );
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
        match Connection::start(pair) {
            Ok(c) => {
                self.uia.set_sender(Some(c.input.clone()));
                self.connection = Some(c);
                text(self.status, "Connecting to phone…");
                text(self.pair, "Cancel");
            }
            Err(_) => text(self.status, "Cannot start connection. Try again."),
        }
    }

    fn end(&mut self, reason: &str) {
        self.uia.set_sender(None);
        if let Some(connection) = self.connection.take() {
            connection.close();
        }
        self.tabs.reset();
        self.folder = None;
        self.first_visible = 0;
        self.focus = None;
        self.list_focused = false;
        self.transition = None;
        self.requested = false;
        self.sync_scrollbar();
        self.sync_uia();
        self.uia.raise_structure_changed();
        text(self.status, reason);
        text(self.pair, "Connect");
        self.layout();
        self.background();
        unsafe {
            let _ = SetFocus(Some(self.code.input));
        }
    }

    fn click(&mut self, id: usize) {
        match id {
            PAIR if self.connection.is_none() => {
                let pair = Pairing {
                    url: read(self.address.input),
                    fingerprint: read(self.fingerprint.input),
                    code: read(self.code.input),
                };
                text(self.code.input, "");
                self.connect_with(pair);
            }
            PAIR | EXIT => self.end("Disconnected. Enter a new one-time code."),
            BACK => self.submit(FolderWindow::back()),
            THEME => {
                self.palette = if self.palette == Palette::LIGHT {
                    Palette::DARK
                } else {
                    Palette::LIGHT
                };
                text(
                    self.theme,
                    if self.palette == Palette::LIGHT {
                        "Dark theme"
                    } else {
                        "Light theme"
                    },
                );
                self.layout();
                self.background();
            }
            _ => self.tab_click(id),
        }
    }

    fn tick(&mut self) {
        while let Some(update) = self
            .connection
            .as_ref()
            .and_then(|c| c.updates.try_recv().ok())
        {
            match update {
                Update::Folder(folder) => self.display(*folder),
                Update::Rejected => text(self.status, "Action failed. Refreshing folder…"),
                Update::Ended(reason) => self.end(&reason),
            }
        }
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
    let result = APP.with(|state| {
        let mut state = state.try_borrow_mut().ok()?;
        let app = state.as_mut()?;
        match msg {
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
            WM_SIZE => app.layout(),
            WM_TIMER => app.tick(),
            WM_COMMAND if w.0 <= u16::MAX.into() => app.click(w.0),
            _ => return app.chrome(hwnd, msg, w, l),
        }
        Some(LRESULT(0))
    });
    result.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, w, l) })
}

#[cfg(test)]
struct TestWindowHandle {
    root: isize,
    list: isize,
    uia: UiaBridge,
}

fn run_window(
    initial_pair: Option<Pairing>,
    #[cfg(test)] ready: Option<std::sync::mpsc::Sender<TestWindowHandle>>,
    activate: bool,
) -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        register_list_class(instance)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: w!("ZeExFolder"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            ..Default::default()
        };
        if RegisterClassW(&raw const class) == 0 {
            let err = Error::from_thread();
            if err.code().0 != -2_147_023_486_i32 {
                return Err(err);
            }
        }
        let root = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class.lpszClassName,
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
        app.resize();
        #[cfg(test)]
        let test_handle = TestWindowHandle {
            root: root.0 as isize,
            list: app.list.0 as isize,
            uia: app.uia.clone(),
        };
        let first = app.address.input;
        if let Some(pair) = initial_pair {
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
            if matches!(
                msg.message,
                windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN
                    | windows::Win32::UI::WindowsAndMessaging::WM_SYSKEYDOWN
            ) && APP.with(|state| {
                state
                    .borrow_mut()
                    .as_mut()
                    .is_some_and(|app| app.shortcut(&msg))
            }) {
                continue;
            }
            if !IsDialogMessageW(root, &raw const msg).as_bool() {
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
        APP.with(RefCell::take);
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
fn run_for_test(pair: Pairing, ready: std::sync::mpsc::Sender<TestWindowHandle>) -> Result<()> {
    run_window(Some(pair), Some(ready), false)
}
