mod app_icons;
mod clipboard;
mod drawing;
mod drawing_panels;
mod drawing_tabs;
mod editors;
mod entry_details;
mod icon;
mod layout;
mod list;
mod navigation;
mod operations;
mod pairing;
mod row_layout;
mod row_thumbnail;
mod shell;
mod tab_previews;
mod theme;
mod thumbnails;
mod toolbar;
mod transfer;
mod uia;
#[cfg(test)]
mod uia_clipboard_test;
#[cfg(test)]
mod uia_editor_scroll_test;
#[cfg(test)]
mod uia_image_nav_test;
#[cfg(test)]
mod uia_open_with_test;
#[cfg(test)]
mod uia_rename_test;
#[cfg(test)]
mod uia_tab_overview_test;
#[cfg(test)]
mod uia_test;
#[cfg(test)]
mod uia_text_search_test;
#[cfg(test)]
mod uia_thumbnail_cache_test;
#[cfg(test)]
mod uia_transfer_test;
#[cfg(test)]
mod uia_updates_test;
mod volumes;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::Gdi::{
        CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, DeleteObject,
        GetMonitorInfoW, HBRUSH, HFONT, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
        MonitorFromWindow, OUT_DEFAULT_PRECIS,
    },
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        LibraryLoader::GetModuleHandleW,
    },
    UI::{
        HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
            SetProcessDpiAwarenessContext,
        },
        Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus},
        Shell::{DragAcceptFiles, HDROP},
        WindowsAndMessaging::{
            BS_OWNERDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW,
            EN_CHANGE, GetClientRect, GetMessageW, GetWindowTextLengthW, GetWindowTextW, HMENU,
            IDC_ARROW, IsDialogMessageW, IsWindowVisible, LoadCursorW, MSG, PostQuitMessage,
            RegisterClassExW, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE,
            SWP_NOZORDER, SendMessageW, SetTimer, SetWindowPos, SetWindowTextW, ShowWindow,
            TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_DESTROY,
            WM_DPICHANGED, WM_DROPFILES, WM_KEYDOWN, WM_SETTINGCHANGE, WM_SIZE, WM_SYSKEYDOWN,
            WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_TABSTOP,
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
    ConnectedPolicy, Connection, FolderUpdate, Input, Pairing, TransportMode, Update,
};
use list::{
    LIST_CLASS, read_font_scale_pct, read_local_tz_offset_secs, read_reduced_motion,
    register_list_class,
};
use pairing::{ADDRESS_INPUT, PAIR};
use uia::UiaBridge;

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

const LIST: usize = 100;
const EXIT: usize = 104;
pub(super) const PC_STATUS: usize = 107;
#[cfg_attr(not(test), allow(dead_code))]
pub(super) const STATUS_LABEL: usize = 118;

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

fn set_enabled(hwnd: HWND, enabled: bool) {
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

fn create_owner_button(parent: HWND, title: PCWSTR, id: usize) -> Result<HWND> {
    control(
        parent,
        w!("BUTTON"),
        title,
        id,
        WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW.unsigned_abs()),
    )
}

struct App {
    root: HWND,
    pairing: pairing::PairingPanel,
    pc_status_btn: HWND,
    settings_btn: HWND,
    disconnect: HWND,
    status: HWND,
    list: HWND,
    tabs: navigation::TabBar,
    toolbar_bar: toolbar::ToolbarBar,
    ops: operations::OpsPanel,
    clipboard: clipboard::ClipboardPanel,
    editors: editors::EditorsPanel,
    volumes: volumes::VolumesPanel,
    layout_state: layout::LayoutState,
    icons: icon::WindowIcons,
    palette: Palette,
    dpi: u16,
    font_scale_pct: u16,
    reduced_motion: bool,
    font: HFONT,
    connection: Option<Connection>,
    connected_policy: Option<ConnectedPolicy>,
    folder: Option<FolderWindow>,
    toolbar: Option<FolderToolbar>,
    selected_entry_kind: Option<(String, zeex_core::StorageEntryKind)>,
    selection_anchor: Option<u32>,
    first_visible: u32,
    focus: Option<FocusTarget>,
    list_focused: bool,
    requested: bool,
    inspect_generation: u64,
    inspected_cache: HashMap<String, entry_details::CachedRowDetails>,
    in_flight_inspect: HashSet<String>,
    thumbnails: thumbnails::WinThumbnailStore,
    tab_previews: tab_previews::TabPreviewCache,
    handler_icons: app_icons::WinAppIconCache,
    tz_offset_secs: i32,
    transition: Option<(Instant, Vec<String>)>,
    uia: UiaBridge,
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
        let editors = editors::EditorsPanel::new(root)?;
        let palette = if editors.saved_dark_theme().unwrap_or(false) {
            Palette::DARK
        } else {
            Palette::LIGHT
        };
        let mut handler_icons = app_icons::WinAppIconCache::default();
        handler_icons.request(app_icons::AppIconKey::ZeexApp);
        Ok(Self {
            root,
            pairing: pairing::PairingPanel::new(root)?,
            pc_status_btn: create_owner_button(
                root,
                w!("PC access: connected. Open PC access settings"),
                PC_STATUS,
            )?,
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
            toolbar_bar: toolbar::ToolbarBar::new(root)?,
            ops: operations::OpsPanel::new(root)?,
            clipboard: clipboard::ClipboardPanel::new(root)?,
            editors,
            volumes: volumes::VolumesPanel::new(root)?,
            layout_state: layout::LayoutState::new(),
            icons: icon::WindowIcons::new(),
            palette,
            dpi: 96,
            font_scale_pct: read_font_scale_pct(),
            reduced_motion: read_reduced_motion(),
            font: HFONT::default(),
            connection: None,
            connected_policy: None,
            folder: None,
            toolbar: None,
            selected_entry_kind: None,
            selection_anchor: None,
            first_visible: 0,
            focus: None,
            list_focused: false,
            requested: false,
            inspect_generation: 0,
            inspected_cache: HashMap::new(),
            in_flight_inspect: HashSet::new(),
            thumbnails: thumbnails::WinThumbnailStore::default(),
            tab_previews: tab_previews::TabPreviewCache::default(),
            handler_icons,
            tz_offset_secs: read_local_tz_offset_secs(),
            transition: None,
            uia: UiaBridge::new(list, 96),
        })
    }

    fn scale(&self, n: i32) -> i32 {
        layout::scale_px(n, self.dpi)
    }

    fn sync_chrome(&self) -> theme::ChromeDelta {
        theme::sync_volumes_chrome(&self.volumes.items, self.volumes.open);
        let (primary_icons, danger_icon) = self.toolbar_bar.icon_slots();
        theme::sync_toolbar_chrome(&primary_icons, danger_icon);
        theme::sync_tab_tiles_chrome(self.tabs.page_render_slots(&self.tab_previews));
        let tabs_count = self.tabs.data.as_ref().map_or(0, |nav| nav.tabs.len());
        let pc_is_http = self
            .connected_policy
            .as_ref()
            .is_some_and(|policy| policy.transport == TransportMode::TrustedHttp);
        theme::sync_chrome(theme::ChromeState {
            palette: self.palette,
            dpi: self.dpi,
            font_scale_pct: self.font_scale_pct,
            connected: self.folder.is_some(),
            current_crumb: self.tabs.current_crumb_id(),
            current_tile: self.tabs.current_tile_slot(),
            tabs_count,
            tabs_open: self.tabs.open,
            pc_is_http,
            text_search: if !self.editors.text_search_open() {
                theme::TextSearchChrome::Closed
            } else if self.editors.text_search_no_match() {
                theme::TextSearchChrome::NoMatch
            } else {
                theme::TextSearchChrome::Open
            },
        })
    }

    fn repaint_all_visible(&self) {
        let address_input = self.pairing.address_input();
        let search_input = self.editors.text_search_input_handle();
        self.layout_state.repaint_visible(self.root, |hwnd| {
            hwnd == address_input || hwnd == search_input || self.ops.needs_theme_erase(hwnd)
        });
    }

    fn resize(&mut self) {
        unsafe {
            self.dpi = u16::try_from(GetDpiForWindow(self.root))
                .unwrap_or(96)
                .max(1);
            self.icons.apply(self.root, self.dpi);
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
            let _ = self.sync_chrome();
            self.editors.apply_theme(self.palette, self.font_scale_pct);
            self.refresh_settings_copy();
            self.layout();
            self.layout_state.sync_hidden_fonts(self.font);
            if !previous.is_invalid() {
                let _ = DeleteObject(previous.into());
            }
            self.sync_scrollbar();
            self.sync_uia();
            self.repaint_all_visible();
        }
    }

    fn submit(&self, action: SessionAction) {
        let input = match action {
            SessionAction::NavigateTo { path } => Input::Navigate(
                zeex_ui::NavigationAction::NavigateTo { path },
                self.first_visible,
            ),
            SessionAction::Back => {
                Input::Navigate(zeex_ui::NavigationAction::Back, self.first_visible)
            }
            SessionAction::NavigateUp => {
                Input::Navigate(zeex_ui::NavigationAction::NavigateUp, self.first_visible)
            }
            SessionAction::NavigateToBreadcrumb { index } => Input::Navigate(
                zeex_ui::NavigationAction::Breadcrumb { index },
                self.first_visible,
            ),
            other => Input::Action(other),
        };
        if let Some(c) = &self.connection
            && c.input.try_send(input).is_err()
        {
            text(self.status, "Waiting for the phone. Try again.");
        }
    }

    fn close_connection(&mut self) {
        self.uia.set_sender(None);
        if let Some(connection) = self.connection.take() {
            connection.close();
        }
    }

    fn end(&mut self, reason: &str) {
        self.close_connection();
        self.pairing.reset_for_disconnect();
        self.connected_policy = None;
        self.tabs.reset();
        self.toolbar_bar.reset();
        self.ops.reset();
        self.clipboard.reset();
        self.volumes.reset();
        self.editors.reset_connected_views();
        crate::file_open_store::cleanup_temp_open_dir();
        self.folder = None;
        self.refresh_settings_copy();
        self.toolbar = None;
        self.selection_anchor = None;
        self.first_visible = 0;
        self.focus = None;
        self.list_focused = false;
        self.transition = None;
        self.requested = false;
        self.inspect_generation = self.inspect_generation.saturating_add(1);
        self.inspected_cache.clear();
        self.in_flight_inspect.clear();
        self.thumbnails.clear_all();
        self.tab_previews.clear();
        theme::sync_tab_tiles_chrome(Vec::new());
        theme::set_tab_transition_preview(None);
        self.sync_scrollbar();
        self.sync_uia();
        self.uia.raise_structure_changed();
        let _ = self.sync_chrome();
        self.enter_manual_form(Some(reason));
    }

    fn click(&mut self, id: usize) {
        if self.pairing_click(id) {
            return;
        }
        match id {
            PAIR | EXIT => {
                if self.editors.has_unsaved_text() {
                    self.request_close_text_editor(editors::CloseTarget::Disconnect);
                } else {
                    self.end("Disconnected. Pair again to reconnect.");
                }
            }
            PC_STATUS => self.toggle_pc_access(!self.editors.pc_access_open()),
            _ => {
                if !self.editors_click(id)
                    && !self.volumes_click(id)
                    && !self.toolbar_click(id)
                    && !self.clipboard_click(id)
                    && !self.ops_click(id)
                {
                    self.tab_click(id);
                }
            }
        }
    }

    fn apply_update(&mut self, update: Update) {
        match update {
            Update::QrChallenge(display) => self.show_qr(&display),
            Update::ManualPending(display) => self.show_manual_pending(&display),
            Update::Connected(policy) => {
                let pc_label = match policy.transport {
                    TransportMode::TrustedHttp => {
                        "PC access: Trusted HTTP. Open PC access settings"
                    }
                    TransportMode::Https | TransportMode::Invalid => {
                        "PC access: HTTPS. Open PC access settings"
                    }
                };
                text(self.pc_status_btn, pc_label);
                self.connected_policy = Some(policy);
                self.refresh_settings_copy();
                self.request_thumbnail_cache_status();
                let _ = self.sync_chrome();
                invalidate(self.pc_status_btn);
            }
            Update::Folder(folder) => {
                let first_folder = self.folder.is_none();
                self.pairing.clear_pending_on_folder();
                self.display(*folder);
                if first_folder {
                    self.refresh_settings_copy();
                }
            }
            Update::Navigation(navigation) => {
                self.tab_previews.reconcile(&navigation.tabs);
                let switched = self.tabs.update(*navigation);
                self.sync_active_tab_view(switched);
                self.layout();
            }
            Update::EntryDetails {
                generation,
                revision,
                entries,
            } => self.apply_entry_details(generation, &revision, &entries),
            Update::ThumbnailLoaded {
                generation,
                revision,
                path,
                width,
                height,
                rgba_bytes,
            } => self.apply_thumbnail_loaded(thumbnails::ThumbnailLoadedPayload {
                generation,
                revision: &revision,
                path: &path,
                width,
                height,
                rgba_bytes: &rgba_bytes,
            }),
            Update::ThumbnailFailed {
                generation,
                revision,
                path,
            } => self.apply_thumbnail_failed(generation, &revision, &path),
            Update::Volumes(items) => {
                if self.volumes.update(items) {
                    self.layout();
                }
            }
            Update::Trash(items) => self.show_trash(items),
            Update::TrashEmptyFinished { ok, message } => self.finish_empty_trash(ok, &message),
            Update::Conflict(view) => self.show_conflict(view),
            Update::UndoAvailable { message, item_ids } => {
                self.ops.show_undo(message, item_ids, Instant::now());
                self.layout();
            }
            Update::TransferProgress {
                label,
                done_bytes,
                total_bytes,
            } => self.show_transfer_progress(&label, done_bytes, total_bytes),
            Update::RemoteTransferProgress(view) => self.show_remote_transfer_progress(&view),
            Update::RemoteTransferCleared => self.clear_remote_transfer_progress(),
            Update::TransferFinished(message) => self.finish_transfer(&message),
            Update::ExternalOpenReady {
                local_path,
                file_name,
                choose_app,
            } => self.handle_external_open_ready(&local_path, &file_name, choose_app),
            Update::ThumbnailDiskCacheStatus(_)
            | Update::ThumbnailDiskCacheCleared { .. }
            | Update::ThumbnailDiskCacheError(_)
            | Update::TextOpened(_)
            | Update::TextWindow(_)
            | Update::TextSynced(_)
            | Update::TextRestored(_)
            | Update::TextSaved { .. }
            | Update::TextConflict { .. }
            | Update::TextError { .. }
            | Update::ImageLoaded(_)
            | Update::ImageBoundary { .. }
            | Update::ImageError { .. } => self.apply_editor_update(update),
            Update::Notice(message) => text(self.status, &message),
            Update::Rejected => text(self.status, "Action failed. Refreshing folder…"),
            Update::Ended(reason) => self.end(&reason),
        }
    }

    fn apply_editor_update(&mut self, update: Update) {
        match update {
            Update::ThumbnailDiskCacheStatus(status) => {
                self.handle_thumbnail_cache_status(status);
            }
            Update::ThumbnailDiskCacheCleared {
                removed_entries,
                freed_bytes,
                status,
            } => {
                self.handle_thumbnail_cache_cleared(removed_entries, freed_bytes, status);
            }
            Update::ThumbnailDiskCacheError(message) => {
                self.handle_thumbnail_cache_error(&message);
            }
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
            Update::ImageBoundary {
                request_id,
                direction,
                siblings,
            } => self.handle_image_boundary(request_id, direction, siblings),
            Update::ImageError {
                request_id,
                file_name,
                message,
            } => {
                self.handle_image_error(request_id, &file_name, &message);
            }
            _ => {}
        }
    }

    fn tick(&mut self) {
        self.poll_lan_discovery();
        self.poll_app_updates();
        if self.handler_icons.poll_completed() {
            if self.editors.open_with_open() {
                self.sync_open_with_icons();
            }
            invalidate(self.list);
        }
        while let Some(update) = self
            .connection
            .as_ref()
            .and_then(|c| c.updates.try_recv().ok())
        {
            self.apply_update(update);
        }
        self.flush_pending_text_sync(false);
        self.tick_undo_banner(Instant::now());
        self.tick_transfer_progress_bar();
        self.pairing.update_countdown(self.status);
        self.animate_tabs();
        self.tick_image_animation();
        self.refresh();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.persist_workspace_before_exit();
        self.uia.set_sender(None);
        if let Some(c) = self.connection.take() {
            c.close();
        }
        crate::file_open_store::cleanup_temp_open_dir();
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
            WM_CLOSE => {
                app.persist_workspace_before_exit();
                return None;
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
                app.schedule_visible_thumbnails();
            },
            WM_SETTINGCHANGE => {
                app.refresh_accessibility_settings();
                app.resize();
            }
            WM_SIZE => {
                let rect = bounds(hwnd);
                if layout::should_layout_for_size(w.0, rect) {
                    app.layout();
                    invalidate(hwnd);
                }
            }
            WM_TIMER => app.tick(),
            WM_DROPFILES
                if app.folder.is_some()
                    && !app.tabs.open
                    && !app.volumes.open
                    && !app.clipboard.open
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
                        app.pairing.sync_transport_mode();
                    } else if id == editors::TEXT_INPUT {
                        app.on_text_input_changed();
                    } else if id == editors::TEXT_SEARCH_INPUT {
                        app.on_text_search_query_changed();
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

fn register_root_class(instance: HINSTANCE) -> Result<()> {
    let (h_icon, h_icon_sm) = icon::load_class_icons(instance);
    let class = WNDCLASSEXW {
        cbSize: u32::try_from(size_of::<WNDCLASSEXW>()).unwrap_or(80),
        lpfnWndProc: Some(procedure),
        hInstance: instance,
        hIcon: h_icon,
        hIconSm: h_icon_sm,
        lpszClassName: w!("ZeExFolder"),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        hbrBackground: HBRUSH::default(),
        ..Default::default()
    };
    unsafe {
        if RegisterClassExW(&raw const class) == 0 {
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
        pairing::register_qr_class(instance)?;
        pairing::register_sas_class(instance)?;
        editors::register_image_class(instance)?;
        navigation::register_tab_transition_class(instance)?;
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
            let (win_w, win_h) = layout::initial_window_size_for_monitor(app.dpi, ok, &info);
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
        let first = app.pairing.address_input();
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
    crate::updater::cleanup_current_exe_artifacts();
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
    matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN)
        && APP.with(|state| {
            state
                .borrow_mut()
                .as_mut()
                .is_some_and(|app| app.shortcut(msg))
        })
}
