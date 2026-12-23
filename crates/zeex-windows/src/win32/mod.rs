mod drawing;
mod list;
mod theme;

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
        Controls::{
            CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_NOTIFYITEMDRAW, CDRF_SKIPDEFAULT,
            EM_SETLIMITTEXT, HIMAGELIST, ICC_LISTVIEW_CLASSES, ILC_COLOR32, INITCOMMONCONTROLSEX,
            ImageList_Create, ImageList_Destroy, InitCommonControlsEx, LVCF_WIDTH, LVCOLUMNW,
            LVIF_TEXT, LVIS_SELECTED, LVITEMW, LVM_ENSUREVISIBLE, LVM_GETCOUNTPERPAGE,
            LVM_GETNEXTITEM, LVM_GETTOPINDEX, LVM_INSERTCOLUMNW, LVM_SETBKCOLOR,
            LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETIMAGELIST, LVM_SETITEMCOUNT,
            LVM_SETITEMSTATE, LVM_SETUNICODEFORMAT, LVN_GETDISPINFOW, LVN_KEYDOWN, LVNI_FOCUSED,
            LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_NOCOLUMNHEADER, LVS_OWNERDATA,
            LVS_REPORT, LVSICF_NOSCROLL, LVSIL_SMALL, NM_CLICK, NM_CUSTOMDRAW, NM_DBLCLK,
            NMCUSTOMDRAW, NMHDR, NMITEMACTIVATE, NMLVDISPINFOW, NMLVKEYDOWN, WC_LISTVIEWW,
        },
        HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
            SetProcessDpiAwarenessContext,
        },
        Input::KeyboardAndMouse::{
            EnableWindow, GetKeyState, SetFocus, VIRTUAL_KEY, VK_A, VK_BACK, VK_CONTROL, VK_ESCAPE,
            VK_RETURN, VK_SPACE,
        },
        WindowsAndMessaging::{
            CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW, ES_AUTOHSCROLL,
            ES_PASSWORD, GetClientRect, GetMessageW, GetWindowTextW, HMENU, IDC_ARROW,
            IsDialogMessageW, LoadCursorW, MSG, PostQuitMessage, RegisterClassW,
            SPI_GETCLIENTAREAANIMATION, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER,
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW, SetTimer, SetWindowPos,
            SetWindowTextW, ShowWindow, SystemParametersInfoW, TranslateMessage, WINDOW_EX_STYLE,
            WINDOW_STYLE, WM_COMMAND, WM_DESTROY, WM_DPICHANGED, WM_NOTIFY, WM_SETFONT, WM_SIZE,
            WM_TIMER, WNDCLASSW, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
            WS_TABSTOP, WS_VSCROLL,
        },
    },
};
use windows::core::{Error, HSTRING, PCWSTR, Result, w};
use zeex_core::SessionAction;
use zeex_ui::{FolderWindow, Palette, ROW_STYLE};

use crate::connection::{Connection, Input, Pairing, Update};
use drawing::Drawing;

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
    drawing: Drawing,
    palette: Palette,
    dpi: u16,
    font: HFONT,
    connection: Option<Connection>,
    folder: Option<FolderWindow>,
    requested: bool,
    transition: Option<(Instant, Vec<String>)>,
}

impl App {
    fn new(root: HWND) -> Result<Self> {
        let button = |title, id| {
            control(
                root,
                w!("BUTTON"),
                title,
                id,
                WS_TABSTOP
                    | WINDOW_STYLE(
                        windows::Win32::UI::WindowsAndMessaging::BS_OWNERDRAW.unsigned_abs(),
                    ),
            )
        };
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
            list: control(
                root,
                WC_LISTVIEWW,
                w!("Files"),
                LIST,
                WS_TABSTOP
                    | WS_VSCROLL
                    | WINDOW_STYLE(LVS_REPORT | LVS_OWNERDATA | LVS_NOCOLUMNHEADER),
            )?,
            drawing: Drawing::new()?,
            palette: Palette::LIGHT,
            dpi: 96,
            font: HFONT::default(),
            connection: None,
            folder: None,
            requested: false,
            transition: None,
        };
        app.init_list();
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
            let font = CreateFontW(
                -self.scale(i32::from(ROW_STYLE.text)),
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
            self.resize_rows();
        }
    }

    fn layout(&self) {
        let rect = bounds(self.root);
        let pad = self.scale(i32::from(ROW_STYLE.gutter));
        let width = rect.right - pad * 2;
        let button = self.scale(120);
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
        place(self.back, pad, pad, button, h, connected);
        let top = h + 2 * pad;
        if connected {
            place(self.status, pad, top, width, h, true);
        } else {
            place(self.status, left, y + h + pad, form, h * 2, true);
        }
        place(
            self.list,
            0,
            top + h,
            rect.right,
            rect.bottom - top - h,
            connected,
        );
        self.column();
    }

    fn submit(&self, action: SessionAction) {
        if let Some(c) = &self.connection
            && c.input.try_send(Input::Action(action)).is_err()
        {
            text(self.status, "Waiting for the phone. Try again.");
        }
    }

    fn end(&mut self, reason: &str) {
        if let Some(connection) = self.connection.take() {
            connection.close();
        }
        self.folder = None;
        self.transition = None;
        self.requested = false;
        send(self.list, LVM_SETITEMCOUNT, 0, 0);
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
                match Connection::start(pair) {
                    Ok(c) => {
                        self.connection = Some(c);
                        text(self.status, "Connecting to phone…");
                        text(self.pair, "Cancel");
                    }
                    Err(_) => text(self.status, "Cannot start connection. Try again."),
                }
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
                self.background();
            }
            _ => {}
        }
    }

    fn tick(&mut self) {
        while let Some(update) = self
            .connection
            .as_ref()
            .and_then(|c| c.updates.try_recv().ok())
        {
            match update {
                Update::Folder(folder) => self.display(folder),
                Update::Rejected => text(self.status, "Action failed. Refreshing folder…"),
                Update::Ended(reason) => self.end(&reason),
            }
        }
        self.refresh();
    }
}

impl Drop for App {
    fn drop(&mut self) {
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
            WM_SIZE => app.layout(),
            WM_TIMER => app.tick(),
            WM_COMMAND if w.0 <= u16::MAX.into() => app.click(w.0),
            WM_NOTIFY if w.0 == LIST && l.0 != 0 => return app.notify(l),
            _ => return app.chrome(hwnd, msg, w, l),
        }
        Some(LRESULT(0))
    });
    result.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, w, l) })
}

pub(super) fn run() -> Result<()> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: u32::try_from(size_of::<INITCOMMONCONTROLSEX>()).unwrap_or_default(),
            dwICC: ICC_LISTVIEW_CLASSES,
        })
        .ok()?;
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: w!("ZeExFolder"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            ..Default::default()
        };
        if RegisterClassW(&raw const class) == 0 {
            return Err(Error::from_thread());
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
        let first = app.address.input;
        APP.with(|state| state.replace(Some(app)));
        show(root, true);
        let _ = SetFocus(Some(first));
        SetTimer(Some(root), 1, 32, None);
        let mut msg = MSG::default();
        while GetMessageW(&raw mut msg, None, 0, 0).0 > 0 {
            if !IsDialogMessageW(root, &raw const msg).as_bool() {
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
        APP.with(RefCell::take);
        Ok(())
    }
}
