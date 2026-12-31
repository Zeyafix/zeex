use std::cell::{Cell, RefCell};

use super::app_icons::AppIconBitmap;
use super::drawing::{ButtonVisual, Drawing, VolumeVisualState};
use super::drawing_panels::SettingsCategoryVisual;
use super::drawing_tabs::TabTileVisualState;
use super::pairing::{
    DISCOVERED_DEVICE, MAX_DISCOVERED_SLOTS, PAIR, PAIR_DISCOVER, PAIR_MANUAL, PAIR_QR,
};
use super::tab_previews::{TabTileRenderSlot, TabTransitionPreviewState};
use super::transfer::{TRANSFER_PROGRESS_BAR, TransferBarVisual};
use super::{
    EXIT, PC_STATUS, bounds, clipboard, editors, invalidate, navigation, operations, read, toolbar,
    volumes,
};
use windows::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{
        BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, HBRUSH, HDC, PAINTSTRUCT,
        SetBkColor, SetTextColor,
    },
    UI::{
        Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED},
        WindowsAndMessaging::{
            GetDlgCtrlID, MINMAXINFO, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC,
            WM_DRAWITEM, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_PAINT, WM_PRINTCLIENT,
        },
    },
};
use windows::core::Result;
use zeex_ui::{ActionIcon, DEFAULT_FONT_SCALE_PCT, Palette, ROW_STYLE, StorageVolumeView};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TextSearchChrome {
    Closed,
    Open,
    NoMatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ChromeState {
    pub(super) palette: Palette,
    pub(super) dpi: u16,
    pub(super) font_scale_pct: u16,
    pub(super) connected: bool,
    pub(super) current_crumb: Option<usize>,
    pub(super) current_tile: Option<usize>,
    pub(super) tabs_count: usize,
    pub(super) tabs_open: bool,
    pub(super) pc_is_http: bool,
    pub(super) text_search: TextSearchChrome,
}

impl ChromeState {
    pub(super) const INITIAL: Self = Self {
        palette: Palette::LIGHT,
        dpi: 96,
        font_scale_pct: DEFAULT_FONT_SCALE_PCT,
        connected: false,
        current_crumb: None,
        current_tile: None,
        tabs_count: 0,
        tabs_open: false,
        pc_is_http: false,
        text_search: TextSearchChrome::Closed,
    };

    pub(super) fn scale(self, value: i32) -> i32 {
        value * i32::from(self.dpi.max(1)) / 96
    }

    pub(super) const fn static_text_color(self) -> u32 {
        if self.connected {
            self.palette.folder
        } else {
            self.palette.ink
        }
    }

    pub(super) fn is_current_crumb(self, id: usize) -> bool {
        self.current_crumb == Some(id)
    }

    pub(super) fn is_current_tile(self, id: usize) -> bool {
        let slot = if id >= navigation::CLOSE {
            id - navigation::CLOSE
        } else if id >= navigation::TILE {
            id - navigation::TILE
        } else {
            return false;
        };
        self.current_tile == Some(slot)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ChromeDelta {
    pub(super) connected_changed: bool,
    pub(super) tab_highlight_changed: bool,
}

struct ThemeBrushes {
    surface_rgb: Option<u32>,
    surface: HBRUSH,
}

impl ThemeBrushes {
    const fn new() -> Self {
        Self {
            surface_rgb: None,
            surface: HBRUSH(std::ptr::null_mut()),
        }
    }

    fn surface_brush(&mut self, rgb: u32) -> HBRUSH {
        if self.surface_rgb == Some(rgb) && !self.surface.is_invalid() {
            return self.surface;
        }
        unsafe {
            let next = CreateSolidBrush(bgr(rgb));
            if !next.is_invalid() {
                let previous = std::mem::replace(&mut self.surface, next);
                if !previous.is_invalid() {
                    let _ = DeleteObject(previous.into());
                }
                self.surface_rgb = Some(rgb);
            }
            self.surface
        }
    }

    fn clear(&mut self) {
        let previous = std::mem::replace(&mut self.surface, HBRUSH(std::ptr::null_mut()));
        self.surface_rgb = None;
        if !previous.is_invalid() {
            unsafe {
                let _ = DeleteObject(previous.into());
            }
        }
    }
}

impl Drop for ThemeBrushes {
    fn drop(&mut self) {
        self.clear();
    }
}

#[derive(Default)]
pub(super) struct OpenWithChromeIcons {
    pub(super) zeex: Option<AppIconBitmap>,
    pub(super) external: Option<AppIconBitmap>,
    pub(super) assoc: Vec<Option<AppIconBitmap>>,
}

thread_local! {
    static CHROME: Cell<ChromeState> = const { Cell::new(ChromeState::INITIAL) };
    static BRUSHES: RefCell<ThemeBrushes> = const { RefCell::new(ThemeBrushes::new()) };
    static RENDERER: RefCell<Option<Drawing>> = const { RefCell::new(None) };
    static VOLUMES_CHROME: RefCell<(Vec<StorageVolumeView>, bool)> = const { RefCell::new((Vec::new(), false)) };
    static TOOLBAR_CHROME: RefCell<(Vec<ActionIcon>, Option<ActionIcon>)> = const { RefCell::new((Vec::new(), None)) };
    static OPEN_WITH_ICONS: RefCell<OpenWithChromeIcons> = RefCell::new(OpenWithChromeIcons::default());
    static TAB_TILES_CHROME: RefCell<Vec<Option<TabTileRenderSlot>>> = const { RefCell::new(Vec::new()) };
    static TAB_TRANSITION_PREVIEW: RefCell<Option<TabTransitionPreviewState>> = const { RefCell::new(None) };
    static TRANSFER_BAR_CHROME: Cell<TransferBarVisual> = const { Cell::new(TransferBarVisual { percent: None, indeterminate: true, pulse_phase_permille: 0 }) };
}

pub(super) fn sync_transfer_bar_chrome(visual: TransferBarVisual) {
    TRANSFER_BAR_CHROME.with(|cell| cell.set(visual));
}

pub(super) fn sync_tab_tiles_chrome(slots: Vec<Option<TabTileRenderSlot>>) {
    TAB_TILES_CHROME.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            *guard = slots;
        }
    });
}

pub(super) fn set_tab_transition_preview(preview: Option<TabTransitionPreviewState>) {
    TAB_TRANSITION_PREVIEW.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            *guard = preview;
        }
    });
}

pub(super) fn update_tab_transition_corner_radius(radius_dip: f32) {
    TAB_TRANSITION_PREVIEW.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut()
            && let Some(state) = guard.as_mut()
        {
            state.corner_radius_dip = radius_dip;
        }
    });
}

pub(super) fn current_tab_transition_preview() -> Option<TabTransitionPreviewState> {
    TAB_TRANSITION_PREVIEW.with(|slot| slot.try_borrow().ok().and_then(|guard| guard.clone()))
}

pub(super) fn sync_open_with_icons(icons: OpenWithChromeIcons) {
    OPEN_WITH_ICONS.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            *guard = icons;
        }
    });
}

fn button_bitmap_icon(id: usize) -> Option<AppIconBitmap> {
    OPEN_WITH_ICONS.with(|slot| {
        let Ok(guard) = slot.try_borrow() else {
            return None;
        };
        if id == editors::OPEN_WITH_ZEEX_ONCE || id == editors::OPEN_WITH_ZEEX_ALWAYS {
            guard.zeex.clone()
        } else if id == editors::OPEN_WITH_EXTERNAL_ONCE || id == editors::OPEN_WITH_EXTERNAL_ALWAYS
        {
            guard.external.clone()
        } else if (editors::ASSOC_LABEL_BASE..editors::ASSOC_LABEL_BASE + editors::ASSOC_PAGE)
            .contains(&id)
        {
            guard
                .assoc
                .get(id - editors::ASSOC_LABEL_BASE)
                .cloned()
                .flatten()
        } else {
            None
        }
    })
}

pub(super) fn sync_volumes_chrome(items: &[StorageVolumeView], open: bool) {
    VOLUMES_CHROME.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            guard.0.clear();
            guard.0.extend_from_slice(items);
            guard.1 = open;
        }
    });
}

pub(super) fn sync_toolbar_chrome(primary: &[ActionIcon], danger: Option<ActionIcon>) {
    TOOLBAR_CHROME.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            guard.0.clear();
            guard.0.extend_from_slice(primary);
            guard.1 = danger;
        }
    });
}

pub(super) fn sync_chrome(next: ChromeState) -> ChromeDelta {
    CHROME.with(|cell| {
        let previous = cell.replace(next);
        ChromeDelta {
            connected_changed: previous.connected != next.connected,
            tab_highlight_changed: previous.current_crumb != next.current_crumb
                || previous.current_tile != next.current_tile
                || previous.tabs_open != next.tabs_open
                || previous.tabs_count != next.tabs_count,
        }
    })
}

pub(super) fn current_chrome() -> ChromeState {
    CHROME.with(Cell::get)
}

pub(super) fn init_renderer() -> Result<()> {
    let drawing = Drawing::new()?;
    RENDERER.with(|slot| {
        slot.replace(Some(drawing));
    });
    Ok(())
}

pub(super) fn clear_thread_resources() {
    RENDERER.with(RefCell::take);
    BRUSHES.with(|brushes| brushes.borrow_mut().clear());
    VOLUMES_CHROME.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            guard.0.clear();
            guard.1 = false;
        }
    });
    TOOLBAR_CHROME.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            guard.0.clear();
            guard.1 = None;
        }
    });
    OPEN_WITH_ICONS.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            *guard = OpenWithChromeIcons::default();
        }
    });
    TAB_TILES_CHROME.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            guard.clear();
        }
    });
    TAB_TRANSITION_PREVIEW.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            *guard = None;
        }
    });
    CHROME.with(|cell| cell.set(ChromeState::INITIAL));
}

pub(super) fn with_renderer(mut render: impl FnMut(&mut Drawing) -> Result<()>) {
    RENDERER.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else {
            return;
        };
        if guard.is_none()
            && let Ok(created) = Drawing::new()
        {
            *guard = Some(created);
        }
        let Some(drawing) = guard.as_mut() else {
            return;
        };
        if render(drawing).is_err()
            && let Ok(rebuilt) = Drawing::new()
        {
            *drawing = rebuilt;
            let _ = render(drawing);
        }
    });
}

pub(super) fn surface_brush(rgb: u32) -> HBRUSH {
    BRUSHES.with(|brushes| brushes.borrow_mut().surface_brush(rgb))
}

pub(super) fn paint_surface_fallback(hwnd: HWND) {
    let surface = current_chrome().palette.surface;
    let fill = surface_brush(surface);
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &raw mut ps);
        let _ = FillRect(hdc, &raw const ps.rcPaint, fill);
        let _ = EndPaint(hwnd, &raw const ps);
    }
    invalidate(hwnd);
}

pub(super) fn bgr(rgb: u32) -> COLORREF {
    let [_, r, g, b] = rgb.to_be_bytes();
    COLORREF(u32::from_le_bytes([r, g, b, 0]))
}

fn configure_control_brush(dc: HDC, background: u32, foreground: u32) -> HBRUSH {
    let fill = surface_brush(background);
    unsafe {
        SetBkColor(dc, bgr(background));
        SetTextColor(dc, bgr(foreground));
    }
    fill
}

fn button_icon_spec(id: usize, raw_text: &str, dark: bool) -> (Option<ActionIcon>, bool) {
    if (toolbar::TOOLBAR_PRIMARY..toolbar::TOOLBAR_PRIMARY + toolbar::MAX_TOOLBAR_SLOTS)
        .contains(&id)
    {
        let idx = id - toolbar::TOOLBAR_PRIMARY;
        let icon = TOOLBAR_CHROME.with(|slot| slot.borrow().0.get(idx).copied());
        return (icon, true);
    }
    if id == toolbar::TOOLBAR_DANGER {
        let icon = TOOLBAR_CHROME.with(|slot| slot.borrow().1);
        return (icon.or(Some(ActionIcon::Trash)), true);
    }
    match id {
        EXIT => (Some(ActionIcon::LogOut), true),
        editors::SETTINGS_OPEN => (Some(ActionIcon::Settings), true),
        operations::TRASH_OPEN => (Some(ActionIcon::Trash), true),
        editors::TEXT_BACK
        | editors::IMAGE_BACK
        | editors::SETTINGS_BACK
        | editors::APPEARANCE_BACK
        | editors::PC_ACCESS_BACK
        | editors::THUMB_CACHE_BACK
        | editors::UPDATES_BACK
        | editors::OPEN_WITH_CANCEL
        | editors::ASSOC_BACK
        | operations::TRASH_BACK
        | clipboard::CLIPBOARD_BACK
        | volumes::VOLUMES_BACK => (Some(ActionIcon::ArrowLeft), true),
        editors::TEXT_UNDO => (Some(ActionIcon::Undo), true),
        editors::TEXT_REDO => (Some(ActionIcon::Redo), true),
        editors::TEXT_SAVE => (Some(ActionIcon::Save), true),
        editors::TEXT_SEARCH => (Some(ActionIcon::Search), true),
        editors::TEXT_SEARCH_CLEAR | editors::TEXT_SEARCH_CLOSE => (Some(ActionIcon::Clear), true),
        editors::TEXT_SEARCH_PREV => (Some(ActionIcon::ChevronUp), true),
        editors::TEXT_SEARCH_NEXT => (Some(ActionIcon::ChevronDown), true),
        editors::IMAGE_PREV | navigation::EARLIER => (Some(ActionIcon::ChevronLeft), true),
        editors::IMAGE_NEXT | navigation::LATER => (Some(ActionIcon::ChevronRight), true),
        editors::IMAGE_ROTATE_LEFT => (Some(ActionIcon::RotateCcw), true),
        editors::IMAGE_ROTATE_RIGHT => (Some(ActionIcon::RotateCw), true),
        editors::IMAGE_ZOOM_OUT => (Some(ActionIcon::ZoomOut), true),
        editors::IMAGE_ZOOM_RESET => (Some(ActionIcon::ZoomReset), true),
        editors::IMAGE_ZOOM_IN => (Some(ActionIcon::ZoomIn), true),
        PAIR => {
            let icon = if raw_text == "Cancel" {
                ActionIcon::Clear
            } else {
                ActionIcon::Shield
            };
            (Some(icon), false)
        }
        PAIR_QR => (Some(ActionIcon::QrCode), false),
        PAIR_DISCOVER => (Some(ActionIcon::PcAccess), false),
        PAIR_MANUAL => (Some(ActionIcon::Pencil), false),
        _ if (DISCOVERED_DEVICE..DISCOVERED_DEVICE + MAX_DISCOVERED_SLOTS).contains(&id) => {
            (Some(ActionIcon::PcAccess), false)
        }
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
        navigation::RESTORE => (Some(ActionIcon::Undo), false),
        operations::UNDO_BTN => {
            let icon = match raw_text {
                "Paste" => ActionIcon::ClipboardPaste,
                "Cancel" => ActionIcon::Clear,
                _ => ActionIcon::Undo,
            };
            (Some(icon), false)
        }
        operations::TRASH_EMPTY => (Some(ActionIcon::Trash), false),
        clipboard::CLIPBOARD_PANEL_PASTE => (Some(ActionIcon::ClipboardPaste), false),
        clipboard::CLIPBOARD_PANEL_CLEAR => (Some(ActionIcon::ClipboardX), false),
        _ if (navigation::CLOSE..operations::TRASH_OPEN).contains(&id)
            || (operations::TRASH_DELETE..operations::TRASH_DELETE + 10).contains(&id)
            || (clipboard::CLIPBOARD_REMOVE
                ..clipboard::CLIPBOARD_REMOVE + clipboard::CLIPBOARD_PAGE)
                .contains(&id) =>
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
    raw_text: &str,
    item_state: u32,
    chrome: ChromeState,
    crumb: bool,
    tile: bool,
) -> (u32, u32, Option<u32>) {
    let theme = chrome.palette;
    let disabled = item_state & ODS_DISABLED.0 != 0;
    let trash_del = (operations::TRASH_DELETE..operations::TRASH_DELETE + 10).contains(&id);
    let device_row = (DISCOVERED_DEVICE..DISCOVERED_DEVICE + MAX_DISCOVERED_SLOTS).contains(&id);
    let cancel_pair = id == PAIR && raw_text == "Cancel";
    let danger_btn = id == operations::TRASH_EMPTY
        || id == operations::CONFLICT_OVERWRITE
        || id == editors::SETTINGS_DISCONNECT
        || id == editors::THUMB_CACHE_CLEAR
        || id == EXIT
        || id == toolbar::TOOLBAR_DANGER
        || trash_del;
    let primary_btn = (id == PAIR && !cancel_pair)
        || id == operations::PROMPT_OK
        || id == editors::TEXT_SAVE
        || id == editors::TEXT_CONFIRM_PRIMARY;
    let secondary_accent =
        id == PAIR_QR || id == editors::SETTINGS_THEME_TOGGLE || id == editors::THUMB_CACHE_TOGGLE;
    let thumb_preset = (editors::THUMB_CACHE_PRESET_BASE
        ..editors::THUMB_CACHE_PRESET_BASE + editors::THUMB_CACHE_PRESET_COUNT)
        .contains(&id);
    let outlined = id == PAIR_DISCOVER
        || id == PAIR_MANUAL
        || thumb_preset
        || id == editors::OPEN_WITH_ZEEX_ONCE
        || id == editors::OPEN_WITH_ZEEX_ALWAYS
        || id == editors::OPEN_WITH_EXTERNAL_ONCE
        || id == editors::OPEN_WITH_EXTERNAL_ALWAYS;
    let assoc_label =
        (editors::ASSOC_LABEL_BASE..editors::ASSOC_LABEL_BASE + editors::ASSOC_PAGE).contains(&id);
    if assoc_label {
        return (theme.surface, theme.ink, None);
    }
    let search_open = chrome.text_search != TextSearchChrome::Closed;
    let neutral_icon = id == editors::SETTINGS_OPEN
        || id == editors::TEXT_BACK
        || id == editors::TEXT_SEARCH_CLOSE
        || (id == editors::TEXT_SEARCH && !search_open)
        || id == editors::IMAGE_BACK
        || id == editors::SETTINGS_BACK
        || id == editors::APPEARANCE_BACK
        || id == editors::PC_ACCESS_BACK
        || id == editors::THUMB_CACHE_BACK
        || id == editors::UPDATES_BACK
        || id == operations::TRASH_BACK
        || id == operations::TRASH_OPEN
        || id == volumes::VOLUMES_BACK;

    if item_state & ODS_SELECTED.0 != 0 {
        (theme.folder, theme.surface, None)
    } else if disabled {
        (theme.surface, theme.muted, None)
    } else if id == editors::TEXT_SEARCH && search_open {
        (theme.selected, theme.action, Some(theme.divider))
    } else if id == editors::TEXT_SEARCH_CLEAR {
        (theme.surface, theme.muted, None)
    } else if primary_btn {
        (theme.action, theme.surface, None)
    } else if secondary_accent {
        (theme.folder, theme.surface, None)
    } else if cancel_pair {
        (theme.surface, theme.danger, Some(theme.divider))
    } else if danger_btn {
        (theme.surface, theme.danger, None)
    } else if device_row {
        (theme.surface, theme.ink, Some(theme.divider))
    } else if outlined {
        (theme.surface, theme.action, Some(theme.divider))
    } else if crumb && chrome.is_current_crumb(id) {
        (theme.surface, theme.folder, None)
    } else if tile && chrome.is_current_tile(id) {
        (theme.selected, theme.ink, Some(theme.divider))
    } else if tile {
        (theme.surface, theme.ink, Some(theme.divider))
    } else if neutral_icon {
        (theme.surface, theme.ink, None)
    } else {
        (theme.surface, theme.action, None)
    }
}

fn draw_volume_button(id: usize, item: &DRAWITEMSTRUCT, chrome: ChromeState) -> bool {
    let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
    let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
    if id == volumes::VOLUMES_OPEN {
        let snapshot = VOLUMES_CHROME.with(|slot| {
            let guard = slot.borrow();
            let active = guard
                .0
                .iter()
                .find(|vol| vol.active)
                .or_else(|| guard.0.first())
                .cloned();
            active.map(|vol| (vol, guard.1))
        });
        if let Some((volume, open)) = snapshot {
            let visual = VolumeVisualState {
                dpi: chrome.dpi,
                font_scale_pct: chrome.font_scale_pct,
                palette: chrome.palette,
                highlighted: open || pressed,
                focused,
            };
            with_renderer(|drawing| {
                drawing.render_volume_trigger(item.hDC, &item.rcItem, visual, &volume)
            });
            return true;
        }
    }
    if (volumes::VOLUME_SLOT..volumes::VOLUME_SLOT + volumes::MAX_VOLUME_SLOTS).contains(&id) {
        let index = id - volumes::VOLUME_SLOT;
        let volume = VOLUMES_CHROME.with(|slot| slot.borrow().0.get(index).cloned());
        if let Some(volume) = volume {
            let visual = VolumeVisualState {
                dpi: chrome.dpi,
                font_scale_pct: chrome.font_scale_pct,
                palette: chrome.palette,
                highlighted: pressed,
                focused,
            };
            with_renderer(|drawing| {
                drawing.render_volume_card(item.hDC, &item.rcItem, visual, &volume)
            });
            return true;
        }
    }
    false
}

fn draw_special_control(id: usize, item: &DRAWITEMSTRUCT, chrome: ChromeState) -> bool {
    let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
    let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
    if id == navigation::TABS {
        with_renderer(|drawing| {
            drawing.render_tabs_button(
                item.hDC,
                &item.rcItem,
                chrome.dpi,
                chrome.palette,
                chrome.tabs_count,
                chrome.tabs_open,
                pressed,
                focused,
            )
        });
        return true;
    }
    if id == PC_STATUS {
        with_renderer(|drawing| {
            drawing.render_pc_status_button(
                item.hDC,
                &item.rcItem,
                chrome.dpi,
                chrome.palette,
                chrome.pc_is_http,
                pressed,
                focused,
            )
        });
        return true;
    }
    if (navigation::TILE..navigation::TILE + navigation::PAGE).contains(&id) {
        let slot_index = id - navigation::TILE;
        let slot_data =
            TAB_TILES_CHROME.with(|slot| slot.borrow().get(slot_index).cloned().flatten());
        if let Some(entry) = slot_data {
            let visual = TabTileVisualState {
                dpi: chrome.dpi,
                font_scale_pct: chrome.font_scale_pct,
                palette: chrome.palette,
                pressed,
                focused,
            };
            with_renderer(|drawing| {
                drawing.render_tab_tile(
                    item.hDC,
                    &item.rcItem,
                    &visual,
                    &entry.tile,
                    entry.preview.as_ref(),
                )
            });
            return true;
        }
    }
    if (navigation::CLOSE..navigation::CLOSE + navigation::PAGE).contains(&id) {
        with_renderer(|drawing| {
            drawing.render_tab_close_button(
                item.hDC,
                &item.rcItem,
                chrome.dpi,
                chrome.palette,
                pressed,
                focused,
            )
        });
        return true;
    }
    if (toolbar::TOOLBAR_DIVIDER..toolbar::TOOLBAR_DIVIDER + toolbar::MAX_TOOLBAR_DIVIDERS)
        .contains(&id)
    {
        with_renderer(|drawing| {
            drawing.render_toolbar_divider(item.hDC, &item.rcItem, chrome.dpi, chrome.palette)
        });
        return true;
    }
    if id == TRANSFER_PROGRESS_BAR {
        let visual = TRANSFER_BAR_CHROME.with(Cell::get);
        with_renderer(|drawing| {
            drawing.render_transfer_progress_bar(
                item.hDC,
                &item.rcItem,
                chrome.dpi,
                chrome.palette,
                visual.percent,
                visual.indeterminate,
                visual.pulse_phase_permille,
            )
        });
        return true;
    }
    false
}

fn draw_settings_category_button(id: usize, item: &DRAWITEMSTRUCT, chrome: ChromeState) -> bool {
    let icon = match id {
        editors::SETTINGS_APPEARANCE => {
            if chrome.palette == Palette::DARK {
                ActionIcon::Sun
            } else {
                ActionIcon::Moon
            }
        }
        editors::SETTINGS_ASSOCIATIONS => ActionIcon::FileText,
        editors::SETTINGS_THUMB_CACHE => ActionIcon::Image,
        editors::SETTINGS_UPDATES => ActionIcon::Download,
        _ => return false,
    };
    let raw_text = read(item.hwndItem);
    let visual = SettingsCategoryVisual {
        dpi: chrome.dpi,
        font_scale_pct: chrome.font_scale_pct,
        palette: chrome.palette,
        icon,
        pressed: item.itemState.0 & ODS_SELECTED.0 != 0,
        focused: item.itemState.0 & ODS_FOCUS.0 != 0,
    };
    with_renderer(|drawing| {
        drawing.render_settings_category_button(item.hDC, &item.rcItem, visual, &raw_text)
    });
    true
}

fn draw_button(item: &DRAWITEMSTRUCT, chrome: ChromeState) {
    let id = item.CtlID as usize;
    if draw_special_control(id, item, chrome)
        || draw_volume_button(id, item, chrome)
        || draw_settings_category_button(id, item, chrome)
    {
        return;
    }
    let crumb = (navigation::CRUMB..navigation::TILE).contains(&id);
    let tile = (navigation::TILE..operations::TRASH_OPEN).contains(&id);
    let device_row = (DISCOVERED_DEVICE..DISCOVERED_DEVICE + MAX_DISCOVERED_SLOTS).contains(&id);
    let trash_res = (operations::TRASH_RESTORE..operations::TRASH_DELETE).contains(&id);
    let open_with_row = id == editors::OPEN_WITH_ZEEX_ONCE
        || id == editors::OPEN_WITH_ZEEX_ALWAYS
        || id == editors::OPEN_WITH_EXTERNAL_ONCE
        || id == editors::OPEN_WITH_EXTERNAL_ALWAYS
        || (editors::ASSOC_LABEL_BASE..editors::ASSOC_LABEL_BASE + editors::ASSOC_PAGE)
            .contains(&id);
    let raw_text = read(item.hwndItem);
    let dark = chrome.palette == Palette::DARK;
    let (icon, icon_only) = button_icon_spec(id, &raw_text, dark);
    let bitmap_icon = button_bitmap_icon(id);
    let (background, foreground, border) =
        button_colors(id, &raw_text, item.itemState.0, chrome, crumb, tile);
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
        u32::from(ROW_STYLE.text) * u32::from(chrome.font_scale_pct.max(DEFAULT_FONT_SCALE_PCT))
            / 100,
    )
    .unwrap_or(16)
    .clamp(12, 24);
    let visual = ButtonVisual {
        background,
        foreground,
        border,
        focus_color: (item.itemState.0 & ODS_FOCUS.0 != 0).then_some(chrome.palette.folder),
        icon,
        bitmap_icon: bitmap_icon.as_ref(),
        label: caption.as_deref(),
        align_left: crumb || device_row || open_with_row,
        font_size,
    };
    with_renderer(|drawing| {
        drawing.render_button(item.hDC, &item.rcItem, chrome.dpi, chrome.palette, &visual)
    });
}

fn static_control_color(ctrl_id: usize, chrome: ChromeState) -> u32 {
    match ctrl_id {
        editors::SETTINGS_HEADING
        | editors::APPEARANCE_HEADING
        | editors::PC_ACCESS_HEADING
        | editors::THUMB_CACHE_HEADING
        | editors::THUMB_CACHE_SUMMARY
        | editors::SETTINGS_POLICY_SUMMARY => chrome.palette.ink,
        editors::APPEARANCE_THEME_HEADING
        | editors::APPEARANCE_DISPLAY_HEADING
        | editors::THUMB_CACHE_LIMIT_HEADING
        | editors::PC_ACCESS_CONNECTION_HEADING
        | editors::PC_ACCESS_POLICY_HEADING => chrome.palette.folder,
        editors::SETTINGS_DISPLAY_INFO
        | editors::THUMB_CACHE_NOTE
        | editors::THUMB_CACHE_STATUS
        | editors::SETTINGS_POLICY_NOTE
        | operations::TRASH_PLACEHOLDER => chrome.palette.muted,
        editors::TEXT_SEARCH_COUNTER => {
            if chrome.text_search == TextSearchChrome::NoMatch {
                chrome.palette.danger
            } else {
                chrome.palette.muted
            }
        }
        _ => chrome.static_text_color(),
    }
}

pub(super) fn handle_chrome_message(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
    let chrome = current_chrome();
    let palette = chrome.palette;
    match msg {
        WM_GETMINMAXINFO if l.0 != 0 => {
            unsafe {
                let limits = &mut *(l.0 as *mut MINMAXINFO);
                limits.ptMinTrackSize.x = chrome.scale(456);
                limits.ptMinTrackSize.y = chrome.scale(512);
            }
            Some(LRESULT(0))
        }
        WM_ERASEBKGND | WM_PRINTCLIENT => {
            let dc = HDC(w.0 as *mut _);
            let fill = surface_brush(palette.surface);
            unsafe {
                let _ = FillRect(dc, &bounds(hwnd), fill);
            }
            Some(LRESULT(1))
        }
        WM_PAINT => {
            let fill = surface_brush(palette.surface);
            unsafe {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &raw mut ps);
                let _ = FillRect(hdc, &raw const ps.rcPaint, fill);
                let _ = EndPaint(hwnd, &raw const ps);
            }
            Some(LRESULT(0))
        }
        WM_CTLCOLORSTATIC => {
            let dc = HDC(w.0 as *mut _);
            let ctrl_id = if l.0 != 0 {
                usize::try_from(unsafe { GetDlgCtrlID(HWND(l.0 as *mut _)) }).unwrap_or(0)
            } else {
                0
            };
            let brush =
                configure_control_brush(dc, palette.surface, static_control_color(ctrl_id, chrome));
            Some(LRESULT(brush.0 as isize))
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORBTN => {
            let dc = HDC(w.0 as *mut _);
            let brush = configure_control_brush(dc, palette.surface, palette.ink);
            Some(LRESULT(brush.0 as isize))
        }
        WM_DRAWITEM if l.0 != 0 => {
            let item = unsafe { *(l.0 as *const DRAWITEMSTRUCT) };
            draw_button(&item, chrome);
            Some(LRESULT(1))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win32::{APP, procedure};
    use windows::Win32::{
        Foundation::RECT,
        Graphics::Gdi::{
            CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, GetBkColor, GetDC, GetPixel,
            GetTextColor, ReleaseDC, SelectObject,
        },
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::{
            Controls::{ODA_DRAWENTIRE, ODT_BUTTON},
            WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP},
        },
    };
    use windows::core::w;

    fn assert_reentrant_dark_chrome(hwnd: HWND, mem_dc: HDC, rect: RECT, white_brush: HBRUSH) {
        unsafe {
            let _ = FillRect(mem_dc, &raw const rect, white_brush);
            let erase = procedure(hwnd, WM_ERASEBKGND, WPARAM(mem_dc.0 as usize), LPARAM(0));
            assert_eq!(erase, LRESULT(1));
            assert_eq!(GetPixel(mem_dc, 4, 4), bgr(Palette::DARK.surface));

            let _ = FillRect(mem_dc, &raw const rect, white_brush);
            let print = procedure(hwnd, WM_PRINTCLIENT, WPARAM(mem_dc.0 as usize), LPARAM(0));
            assert_eq!(print, LRESULT(1));
            assert_eq!(GetPixel(mem_dc, 4, 4), bgr(Palette::DARK.surface));

            for msg in [WM_CTLCOLORSTATIC, WM_CTLCOLOREDIT, WM_CTLCOLORBTN] {
                let _ = FillRect(mem_dc, &raw const rect, white_brush);
                let raw = procedure(hwnd, msg, WPARAM(mem_dc.0 as usize), LPARAM(0));
                let hbr = HBRUSH(raw.0 as *mut _);
                assert!(!hbr.is_invalid());
                let _ = FillRect(mem_dc, &raw const rect, hbr);
                assert_eq!(GetPixel(mem_dc, 4, 4), bgr(Palette::DARK.surface));
                assert_eq!(GetBkColor(mem_dc), bgr(Palette::DARK.surface));
                assert_eq!(GetTextColor(mem_dc), bgr(Palette::DARK.ink));
            }

            let _ = sync_chrome(ChromeState {
                palette: Palette::DARK,
                dpi: 96,
                font_scale_pct: 100,
                connected: true,
                current_crumb: Some(navigation::CRUMB),
                current_tile: Some(0),
                tabs_count: 1,
                tabs_open: false,
                pc_is_http: false,
                text_search: TextSearchChrome::Closed,
            });
            let _ = procedure(
                hwnd,
                WM_CTLCOLORSTATIC,
                WPARAM(mem_dc.0 as usize),
                LPARAM(0),
            );
            assert_eq!(GetTextColor(mem_dc), bgr(Palette::DARK.folder));

            let _ = FillRect(mem_dc, &raw const rect, white_brush);
            let item = DRAWITEMSTRUCT {
                CtlType: ODT_BUTTON,
                CtlID: u32::try_from(editors::SETTINGS_OPEN).unwrap_or(0),
                itemID: 0,
                itemAction: ODA_DRAWENTIRE,
                itemState: windows::Win32::UI::Controls::ODS_DEFAULT,
                hwndItem: hwnd,
                hDC: mem_dc,
                rcItem: rect,
                itemData: 0,
            };
            let draw = procedure(
                hwnd,
                WM_DRAWITEM,
                WPARAM(0),
                LPARAM((&raw const item) as isize),
            );
            assert_eq!(draw, LRESULT(1));
            assert_eq!(GetPixel(mem_dc, 0, 0), bgr(Palette::DARK.surface));
        }
    }

    #[test]
    fn reentrant_paint_and_ctlcolor_messages_preserve_dark_theme_while_app_is_borrowed()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            init_renderer()?;
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("Settings"),
                WS_POPUP,
                0,
                0,
                40,
                36,
                None,
                None,
                None,
                None,
            )?;
            let screen = GetDC(None);
            let mem_dc = CreateCompatibleDC(Some(screen));
            let bmp = CreateCompatibleBitmap(screen, 40, 36);
            let prev_bmp = SelectObject(mem_dc, bmp.into());
            let white_brush = CreateSolidBrush(bgr(0x00ff_ffff));
            let rect = RECT {
                left: 0,
                top: 0,
                right: 40,
                bottom: 36,
            };

            let _ = sync_chrome(ChromeState {
                palette: Palette::DARK,
                dpi: 96,
                font_scale_pct: 100,
                connected: false,
                current_crumb: None,
                current_tile: None,
                tabs_count: 0,
                tabs_open: false,
                pc_is_http: false,
                text_search: TextSearchChrome::Closed,
            });

            APP.with(|state| {
                let _held_mut_borrow = state.borrow_mut();
                assert_reentrant_dark_chrome(hwnd, mem_dc, rect, white_brush);
            });

            let _ = DeleteObject(white_brush.into());
            let _ = SelectObject(mem_dc, prev_bmp);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen);
            let _ = DestroyWindow(hwnd);
            clear_thread_resources();
            CoUninitialize();
        }
        Ok(())
    }
}
