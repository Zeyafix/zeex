use std::time::Instant;

use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT},
    System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
    UI::{
        Accessibility::{UiaReturnRawElementProvider, UiaRootObjectId},
        Controls::SetScrollInfo,
        Input::KeyboardAndMouse::{
            GetKeyState, SetFocus, VIRTUAL_KEY, VK_A, VK_BACK, VK_C, VK_CONTROL, VK_DELETE,
            VK_DOWN, VK_END, VK_ESCAPE, VK_F2, VK_HOME, VK_LEFT, VK_N, VK_NEXT, VK_PRIOR,
            VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP, VK_V, VK_X, VK_Z,
        },
        WindowsAndMessaging::{
            CS_DBLCLKS, DLGC_WANTALLKEYS, DLGC_WANTARROWS, DefWindowProcW, GetScrollInfo,
            RegisterClassW, SB_BOTTOM, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP,
            SB_THUMBPOSITION, SB_THUMBTRACK, SB_TOP, SB_VERT, SCROLLINFO, SIF_ALL, SIF_PAGE,
            SIF_POS, SIF_RANGE, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
            SystemParametersInfoW, WM_CONTEXTMENU, WM_DESTROY, WM_ERASEBKGND, WM_GETDLGCODE,
            WM_GETOBJECT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
            WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN, WM_SETFOCUS, WM_SIZE, WM_VSCROLL, WNDCLASSW,
        },
    },
};
use windows::core::{Error, HSTRING, Result, w};
use zeex_ui::{
    DEFAULT_FONT_SCALE_PCT, FocusKey, FocusTarget, FolderSemantics, FolderWindow, LayoutConfig,
    MAX_FONT_SCALE_PCT, MIN_FONT_SCALE_PCT, ROW_STYLE, RowFocusPart, SelectionTransition,
    is_inspectable_image_name, reconcile_focus,
};

use super::theme;
use super::uia::{WM_APP_UIA_FOCUS, WM_APP_UIA_OPEN_FILE};
use super::{APP, App, FolderUpdate, Input, bounds, invalidate, text};

pub(super) const LIST_CLASS: &str = "ZeExFolderList";

pub(super) fn read_local_tz_offset_secs() -> i32 {
    use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    const TIME_ZONE_ID_STANDARD: u32 = 1;
    const TIME_ZONE_ID_DAYLIGHT: u32 = 2;
    let mut info = TIME_ZONE_INFORMATION::default();
    let id = unsafe { GetTimeZoneInformation(&raw mut info) };
    let bias_minutes = match id {
        TIME_ZONE_ID_STANDARD => info.Bias.saturating_add(info.StandardBias),
        TIME_ZONE_ID_DAYLIGHT => info.Bias.saturating_add(info.DaylightBias),
        _ => info.Bias,
    };
    bias_minutes.saturating_neg().saturating_mul(60)
}

pub(super) fn read_reduced_motion() -> bool {
    let mut enabled = 1_i32;
    unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut enabled).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS::default(),
        )
        .is_ok()
            && enabled == 0
    }
}

pub(super) fn read_font_scale_pct() -> u16 {
    let mut value = 0_u32;
    let mut size = u32::try_from(size_of::<u32>()).unwrap_or(4);
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Accessibility"),
            w!("TextScaleFactor"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&raw mut size),
        )
    };
    if status.is_ok() && value > 0 {
        u16::try_from(value)
            .unwrap_or(DEFAULT_FONT_SCALE_PCT)
            .clamp(MIN_FONT_SCALE_PCT, MAX_FONT_SCALE_PCT)
    } else {
        DEFAULT_FONT_SCALE_PCT
    }
}

pub(super) fn register_list_class(instance: windows::Win32::Foundation::HINSTANCE) -> Result<()> {
    let name = HSTRING::from(LIST_CLASS);
    let class = WNDCLASSW {
        style: CS_DBLCLKS,
        lpfnWndProc: Some(list_procedure),
        hInstance: instance,
        lpszClassName: windows::core::PCWSTR(name.as_ptr()),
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

extern "system" fn list_procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if msg == WM_GETDLGCODE {
        let key = u16::try_from(w.0 & 0xffff).unwrap_or_default();
        if VIRTUAL_KEY(key) == VK_TAB {
            return LRESULT(0);
        }
        return LRESULT(isize::try_from(DLGC_WANTARROWS | DLGC_WANTALLKEYS).unwrap_or_default());
    }
    if msg == WM_DESTROY {
        unsafe {
            let _ = UiaReturnRawElementProvider(hwnd, WPARAM(0), LPARAM(0), None);
        }
        return LRESULT(0);
    }
    if msg == WM_PAINT {
        let painted = APP.with(|state| {
            let state = state.try_borrow().ok()?;
            let app = state.as_ref()?;
            app.paint_list(hwnd);
            Some(())
        });
        if painted.is_none() {
            theme::paint_surface_fallback(hwnd);
        }
        return LRESULT(0);
    }
    let handled = APP.with(|state| {
        let mut state = state.try_borrow_mut().ok()?;
        let app = state.as_mut()?;
        match msg {
            WM_GETOBJECT => {
                let obj_id = i32::try_from(l.0).unwrap_or_default();
                if obj_id == UiaRootObjectId {
                    let provider = app.uia.root_provider();
                    return Some(unsafe { UiaReturnRawElementProvider(hwnd, w, l, &provider) });
                }
                return None;
            }
            WM_SIZE => {
                app.sync_scrollbar();
                app.sync_uia();
                invalidate(hwnd);
            }
            WM_VSCROLL => {
                app.on_vscroll(w);
            }
            WM_MOUSEWHEEL => {
                app.on_mouse_wheel(w);
            }
            WM_LBUTTONDOWN => {
                app.on_pointer(l, false);
            }
            WM_LBUTTONDBLCLK => {
                app.on_pointer(l, true);
            }
            WM_RBUTTONDOWN => {
                app.on_right_down(l);
            }
            WM_CONTEXTMENU => {
                app.on_context_menu(l);
            }
            WM_KEYDOWN => {
                let code = u16::try_from(w.0 & 0xffff).unwrap_or_default();
                app.on_key_down(code);
            }
            WM_SETFOCUS => {
                app.list_focused = true;
                app.sync_uia();
                app.raise_current_focus();
                invalidate(hwnd);
            }
            WM_KILLFOCUS => {
                app.list_focused = false;
                app.sync_uia();
                invalidate(hwnd);
            }
            WM_APP_UIA_FOCUS => {
                if let Some((path, part)) = app.uia.take_pending_focus() {
                    app.apply_uia_focus(&path, part);
                }
            }
            WM_APP_UIA_OPEN_FILE => {
                if let Some(path) = app.uia.take_pending_open() {
                    let name = zeex_ui::entry_name(&path).to_owned();
                    let _ = app.open_file_if_supported(&path, &name);
                }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    });
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, w, l) })
}

fn signed_low_word(value: isize) -> i32 {
    let bits = u16::try_from(value & 0xffff).unwrap_or_default();
    i32::from(i16::from_ne_bytes(bits.to_ne_bytes()))
}

fn signed_high_word(value: isize) -> i32 {
    let bits = u16::try_from((value >> 16) & 0xffff).unwrap_or_default();
    i32::from(i16::from_ne_bytes(bits.to_ne_bytes()))
}

impl App {
    pub(super) fn layout_config(&self) -> LayoutConfig {
        let rect = bounds(self.list);
        let dpi = u32::from(self.dpi.max(1));
        let width_px = u32::try_from((rect.right - rect.left).max(1)).unwrap_or(1);
        let height_px = u32::try_from((rect.bottom - rect.top).max(1)).unwrap_or(1);
        let width_dip = width_px.saturating_mul(96).div_ceil(dpi).max(1);
        let height_dip = height_px.saturating_mul(96).div_ceil(dpi).max(1);
        LayoutConfig::new(
            width_dip,
            height_dip,
            self.font_scale_pct,
            self.reduced_motion,
        )
    }

    pub(super) fn refresh_accessibility_settings(&mut self) {
        self.reduced_motion = read_reduced_motion();
        self.font_scale_pct = read_font_scale_pct();
        if self.reduced_motion {
            self.transition = None;
        }
    }

    pub(super) fn sync_uia(&self) {
        let semantics = self
            .folder
            .as_ref()
            .filter(|_| {
                !self.tabs.open
                    && !self.volumes.open
                    && !self.ops.overlay_active()
                    && !self.editors.overlay_active()
            })
            .map(|folder| {
                FolderSemantics::from_window(
                    folder,
                    self.layout_config(),
                    self.first_visible,
                    self.focus.as_ref(),
                )
            });
        self.uia.update(self.dpi, self.list_focused, semantics);
    }

    pub(super) fn raise_current_focus(&self) {
        if !self.list_focused {
            return;
        }
        let target = self
            .focus
            .as_ref()
            .map(|focus| (focus.path.as_str(), focus.part));
        self.uia.raise_focus(target);
    }

    fn apply_uia_focus(&mut self, path: &str, part: RowFocusPart) {
        unsafe {
            let _ = SetFocus(Some(self.list));
        }
        self.list_focused = true;
        if let Some(folder) = self.folder.as_ref()
            && let Some(index) = folder.index_of_path(path)
        {
            self.focus = Some(FocusTarget {
                path: path.to_owned(),
                fallback_index: index,
                part,
            });
            self.ensure_index_visible(index);
            self.sync_uia();
            self.raise_current_focus();
            invalidate(self.list);
        }
    }

    pub(super) fn sync_scrollbar(&self) {
        let total = self.folder.as_ref().map_or(0, |folder| folder.total);
        let visible = self.layout_config().metrics().visible_rows.max(1);
        let max_pos = total.saturating_sub(1);
        let info = SCROLLINFO {
            cbSize: u32::try_from(size_of::<SCROLLINFO>()).unwrap_or_default(),
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMin: 0,
            nMax: i32::try_from(max_pos).unwrap_or(i32::MAX),
            nPage: visible,
            nPos: i32::try_from(self.first_visible.min(max_pos)).unwrap_or(0),
            nTrackPos: 0,
        };
        unsafe {
            let _ = SetScrollInfo(self.list, SB_VERT, &raw const info, true);
        }
    }

    fn ensure_index_visible(&mut self, index: u32) {
        let visible = self.layout_config().metrics().visible_rows.max(1);
        let end = self.first_visible.saturating_add(visible);
        if index < self.first_visible {
            self.set_first_visible(index);
        } else if index >= end {
            self.set_first_visible(index.saturating_sub(visible.saturating_sub(1)));
        }
    }

    fn set_first_visible(&mut self, next: u32) {
        let total = self.folder.as_ref().map_or(0, |folder| folder.total);
        let visible = self.layout_config().metrics().visible_rows.max(1);
        let max_first = total.saturating_sub(visible);
        let clamped = if total == 0 { 0 } else { next.min(max_first) };
        if clamped != self.first_visible {
            self.first_visible = clamped;
            self.sync_scrollbar();
            self.sync_uia();
            self.request_viewport_if_needed();
            self.schedule_visible_inspection();
            invalidate(self.list);
        }
    }

    pub(super) fn schedule_visible_inspection(&mut self) {
        const MAX_INSPECT_BATCH: usize = 32;
        const LOOKAHEAD_ROWS: u32 = 8;
        let (Some(folder), Some(connection)) = (&self.folder, &self.connection) else {
            return;
        };
        if folder.total == 0 {
            return;
        }
        let visible = self.layout_config().metrics().visible_rows.max(1);
        let end = self
            .first_visible
            .saturating_add(visible)
            .saturating_add(LOOKAHEAD_ROWS)
            .min(folder.total);
        let mut paths = Vec::new();
        for index in self.first_visible..end {
            let Some(row) = folder.row_at(index) else {
                continue;
            };
            if row.folder || row.image_width.is_some() || !is_inspectable_image_name(&row.name) {
                continue;
            }
            if self.inspected_cache.contains_key(&row.path)
                || self.in_flight_inspect.contains(&row.path)
            {
                continue;
            }
            paths.push(row.path.clone());
            if paths.len() >= MAX_INSPECT_BATCH {
                break;
            }
        }
        if paths.is_empty() {
            return;
        }
        for path in &paths {
            self.in_flight_inspect.insert(path.clone());
        }
        self.inspect_generation = self.inspect_generation.saturating_add(1);
        let request = Input::InspectEntries {
            generation: self.inspect_generation,
            revision: folder.revision.clone(),
            paths: paths.clone(),
        };
        if connection.input.try_send(request).is_err() {
            for path in &paths {
                self.in_flight_inspect.remove(path);
            }
        }
    }

    pub(super) fn apply_entry_details(
        &mut self,
        _generation: u64,
        revision: &str,
        entries: &[zeex_core::DirectoryEntryDetails],
    ) {
        const MAX_CACHED_DETAILS: usize = 512;
        for detail in entries {
            self.in_flight_inspect.remove(&detail.relative_path);
        }
        let Some(folder) = self.folder.as_mut() else {
            return;
        };
        if folder.revision != revision {
            return;
        }
        if self.inspected_cache.len() > MAX_CACHED_DETAILS {
            self.inspected_cache.clear();
        }
        for detail in entries {
            self.inspected_cache.insert(
                detail.relative_path.clone(),
                detail.image_dimensions.map(|d| (d.width, d.height)),
            );
        }
        if folder.apply_entry_details(entries, self.tz_offset_secs) {
            self.sync_uia();
            invalidate(self.list);
        }
    }

    fn request_viewport_if_needed(&mut self) {
        let (Some(folder), Some(connection)) = (&self.folder, &self.connection) else {
            return;
        };
        if self.requested || folder.total == 0 {
            return;
        }
        let visible = self.layout_config().metrics().visible_rows.max(1);
        let lookahead = visible / 2;
        if !folder.covers(self.first_visible, visible.saturating_add(lookahead)) {
            self.requested = connection
                .input
                .try_send(Input::Scroll(self.first_visible, visible))
                .is_ok();
        }
    }

    fn apply_selection_transitions(
        &mut self,
        previous: Option<&FolderWindow>,
        path_changed: bool,
    ) -> Vec<(String, bool, bool)> {
        self.transition = None;
        let mut selection_deltas = Vec::new();
        if let (Some(folder), Some(old)) =
            (self.folder.as_ref(), previous.filter(|_| !path_changed))
        {
            for row in &folder.rows {
                if let Some(prev) = old.rows.iter().find(|item| item.path == row.path)
                    && prev.selected != row.selected
                {
                    selection_deltas.push((row.path.clone(), prev.selected, row.selected));
                }
            }
            if !selection_deltas.is_empty() && !self.reduced_motion {
                let paths = selection_deltas
                    .iter()
                    .map(|(path, _, _)| path.clone())
                    .collect();
                self.transition = Some((Instant::now(), paths));
            }
        }
        selection_deltas
    }

    fn sync_folder_inspection_cache(
        &mut self,
        window: &mut FolderWindow,
        revision_changed: bool,
        switched: bool,
    ) {
        window.apply_tz_offset(self.tz_offset_secs);
        let revision_or_path_changed = switched
            || revision_changed
            || self
                .folder
                .as_ref()
                .is_none_or(|old| old.path != window.path || old.revision != window.revision);
        if revision_or_path_changed {
            self.inspect_generation = self.inspect_generation.saturating_add(1);
            self.inspected_cache.clear();
            self.in_flight_inspect.clear();
            return;
        }
        for row in &mut window.rows {
            if row.image_width.is_none()
                && let Some(&cached_dims) = self.inspected_cache.get(&row.path)
            {
                let _ = row.apply_image_dimensions(cached_dims, self.tz_offset_secs);
            }
        }
    }

    pub(super) fn display(&mut self, mut update: FolderUpdate) {
        let initial = self.folder.is_none();
        let prev_clip = self.toolbar.as_ref().map_or(0, |bar| bar.clipboard_count);
        let next_clip = update.toolbar.clipboard_count;
        self.toolbar = Some(update.toolbar);
        let toolbar_changed = self.toolbar_bar.sync(self.toolbar.as_ref());
        let volumes_changed = self.volumes.update(update.volumes);
        let prev_volume_id = self.tabs.data.as_ref().map(|nav| nav.volume_id.clone());
        let volume_switched = prev_volume_id
            .as_ref()
            .is_some_and(|prev| *prev != update.navigation.volume_id);
        let changed = self.tabs.data.as_ref() != Some(&update.navigation)
            || (prev_clip == 0) != (next_clip == 0)
            || toolbar_changed
            || volumes_changed;
        let switched = self.tabs.update(update.navigation) || volume_switched;
        self.sync_folder_inspection_cache(&mut update.window, update.revision_changed, switched);
        let previous = self.folder.replace(update.window);
        let old_focus = self.focus.clone();
        let Some(folder) = self.folder.as_ref() else {
            return;
        };
        let path_changed = switched || previous.as_ref().is_none_or(|old| old.path != folder.path);
        if path_changed {
            self.selection_anchor = None;
        }
        self.requested = false;
        if path_changed {
            self.first_visible = update.first;
        } else if let Some(target) = update.scroll_to {
            self.first_visible = target;
        }
        if folder.total == 0 {
            self.first_visible = 0;
        } else if self.first_visible > folder.total.saturating_sub(1) {
            let visible = self.layout_config().metrics().visible_rows.max(1);
            self.first_visible = folder.total.saturating_sub(visible);
        }
        if let Some(target_index) =
            reconcile_focus(&mut self.focus, folder, path_changed, self.first_visible)
        {
            let visible = self.layout_config().metrics().visible_rows.max(1);
            let viewport_end = self.first_visible.saturating_add(visible);
            if target_index < self.first_visible {
                self.first_visible = target_index;
            } else if target_index >= viewport_end {
                self.first_visible = target_index.saturating_sub(visible.saturating_sub(1));
            }
        }

        let _ = self.sync_chrome();
        let summary = if folder.total == 0 {
            "Empty folder".to_owned()
        } else if folder.selected > 0 {
            format!("{} selected", folder.selected)
        } else if folder.total == 1 {
            "1 item".to_owned()
        } else {
            format!("{} items", folder.total)
        };
        let status = if folder.readonly {
            format!("Read-only · {summary}")
        } else {
            summary
        };
        text(self.status, &status);
        if changed {
            self.layout();
        }
        if initial {
            unsafe {
                let _ = SetFocus(Some(self.list));
            }
            self.list_focused = true;
        }

        let selection_deltas = self.apply_selection_transitions(previous.as_ref(), path_changed);
        self.sync_scrollbar();
        self.sync_uia();
        if path_changed || update.revision_changed {
            self.uia.raise_structure_changed();
        }
        for (changed_path, old_selected, new_selected) in selection_deltas {
            self.uia
                .raise_selection_changed(&changed_path, old_selected, new_selected);
        }
        if self.list_focused && (initial || old_focus != self.focus || path_changed) {
            self.raise_current_focus();
        }
        self.request_viewport_if_needed();
        self.schedule_visible_inspection();
        invalidate(self.list);
    }

    pub(super) fn refresh(&mut self) {
        if let Some((start, _)) = &self.transition {
            let duration = u128::from(SelectionTransition::duration_ms(self.reduced_motion));
            if duration == 0 || start.elapsed().as_millis() >= duration {
                self.transition = None;
            }
            invalidate(self.list);
        }
        self.request_viewport_if_needed();
    }

    fn paint_list(&self, hwnd: HWND) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(hwnd, &raw mut ps) };
        let rect = bounds(hwnd);
        let config = self.layout_config();
        let metrics = config.metrics();
        let base_geom = config.row_geometry(0);
        let mut commands = Vec::new();

        if let Some(folder) = self.folder.as_ref() {
            let count = metrics
                .visible_rows
                .min(folder.total.saturating_sub(self.first_visible));
            for slot in 0..count {
                let index = self.first_visible.saturating_add(slot);
                let Some(row) = folder.row_at(index) else {
                    continue;
                };
                let y = i32::try_from(slot.saturating_mul(metrics.row_height)).unwrap_or(i32::MAX);
                let focused_part = self
                    .focus
                    .as_ref()
                    .filter(|target| self.list_focused && target.path == row.path)
                    .map(|target| target.part);
                let elapsed_ms = self
                    .transition
                    .as_ref()
                    .filter(|(_, paths)| paths.contains(&row.path))
                    .map_or(u32::from(ROW_STYLE.transition_ms), |(start, _)| {
                        u32::try_from(start.elapsed().as_millis()).unwrap_or(u32::MAX)
                    });
                let progress = SelectionTransition::progress_permille(
                    row.selected,
                    elapsed_ms,
                    self.reduced_motion,
                );
                commands.extend(base_geom.at_y(y).draw_commands(row, focused_part, progress));
            }
        }

        let dpi = self.dpi;
        let palette = self.palette;
        theme::with_renderer(|drawing| drawing.render_frame(hdc, &rect, dpi, palette, &commands));
        unsafe {
            let _ = EndPaint(hwnd, &raw const ps);
        }
    }

    fn on_vscroll(&mut self, w: WPARAM) {
        let code = u32::try_from(w.0 & 0xffff).unwrap_or_default();
        let total = self.folder.as_ref().map_or(0, |folder| folder.total);
        let visible = self.layout_config().metrics().visible_rows.max(1);
        let mut info = SCROLLINFO {
            cbSize: u32::try_from(size_of::<SCROLLINFO>()).unwrap_or_default(),
            fMask: SIF_ALL,
            ..Default::default()
        };
        unsafe {
            let _ = GetScrollInfo(self.list, SB_VERT, &raw mut info);
        }
        let next = match windows::Win32::UI::WindowsAndMessaging::SCROLLBAR_COMMAND(
            i32::try_from(code).unwrap_or_default(),
        ) {
            SB_LINEUP => self.first_visible.saturating_sub(1),
            SB_LINEDOWN => self.first_visible.saturating_add(1),
            SB_PAGEUP => self.first_visible.saturating_sub(visible),
            SB_PAGEDOWN => self.first_visible.saturating_add(visible),
            SB_TOP => 0,
            SB_BOTTOM => total.saturating_sub(visible),
            SB_THUMBTRACK | SB_THUMBPOSITION => u32::try_from(info.nTrackPos.max(0)).unwrap_or(0),
            _ => return,
        };
        self.set_first_visible(next);
    }

    fn on_mouse_wheel(&mut self, w: WPARAM) {
        let delta = signed_high_word(w.0.cast_signed());
        let steps = (delta / 120).clamp(-10, 10) * 3;
        if steps > 0 {
            self.set_first_visible(
                self.first_visible
                    .saturating_sub(u32::try_from(steps).unwrap_or(0)),
            );
        } else if steps < 0 {
            self.set_first_visible(self.first_visible.saturating_add(steps.unsigned_abs()));
        }
    }

    fn hit_row_at_client(&self, x_px: i32, y_px: i32) -> Option<(u32, zeex_ui::Row, RowFocusPart)> {
        let dpi = i32::from(self.dpi.max(1));
        let x_dip = x_px.saturating_mul(96) / dpi;
        let y_dip = y_px.saturating_mul(96) / dpi;
        if y_dip < 0 {
            return None;
        }
        let config = self.layout_config();
        let row_height = i32::try_from(config.metrics().row_height)
            .unwrap_or(48)
            .max(1);
        let slot = u32::try_from(y_dip / row_height).unwrap_or(0);
        let local_y = y_dip % row_height;
        let index = self.first_visible.saturating_add(slot);
        let part = config.row_geometry(0).hit_test(x_dip, local_y)?;
        let row = self.folder.as_ref()?.row_at(index)?.clone();
        Some((index, row, part))
    }

    fn on_pointer(&mut self, l: LPARAM, double_click: bool) {
        unsafe {
            let _ = SetFocus(Some(self.list));
        }
        self.list_focused = true;
        let x_px = signed_low_word(l.0);
        let y_px = signed_high_word(l.0);
        let Some((index, row, part)) = self.hit_row_at_client(x_px, y_px) else {
            if !double_click && self.folder.as_ref().is_some_and(|w| w.selected > 0) {
                self.submit(FolderWindow::clear_selection());
            }
            return;
        };
        self.focus = Some(FocusTarget {
            path: row.path.clone(),
            fallback_index: index,
            part,
        });
        self.sync_uia();
        self.raise_current_focus();
        invalidate(self.list);
        match part {
            RowFocusPart::Toggle => {
                self.selection_anchor = Some(index);
                self.submit(row.toggle());
            }
            RowFocusPart::Row => {
                if double_click {
                    if row.folder {
                        self.submit(row.activate());
                    } else {
                        let _ = self.open_file_if_supported(&row.path, &row.name);
                    }
                } else if unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0 {
                    let anchor = self.selection_anchor.unwrap_or(index);
                    self.send_input(Input::SelectRange(anchor, index));
                } else if unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } < 0 {
                    self.selection_anchor = Some(index);
                    self.submit(row.toggle());
                } else {
                    self.selection_anchor = Some(index);
                    self.submit(row.select());
                }
            }
        }
    }

    fn on_right_down(&mut self, l: LPARAM) {
        unsafe {
            let _ = SetFocus(Some(self.list));
        }
        self.list_focused = true;
        let x_px = signed_low_word(l.0);
        let y_px = signed_high_word(l.0);
        if let Some((index, row, part)) = self.hit_row_at_client(x_px, y_px) {
            self.focus = Some(FocusTarget {
                path: row.path.clone(),
                fallback_index: index,
                part,
            });
            self.selection_anchor = Some(index);
            if !row.selected {
                self.submit(row.select());
                if let Some(window) = self.folder.as_mut() {
                    window.selected = 1;
                    let is_readonly = row.readonly || window.readonly;
                    let mut actions = Vec::new();
                    if row.folder {
                        actions.push(zeex_core::SelectionContextAction::Open);
                    } else {
                        match zeex_ui::file_viewer_kind(&row.name) {
                            Some(zeex_ui::FileViewerKind::Text) => {
                                actions.push(if is_readonly {
                                    zeex_core::SelectionContextAction::ViewText
                                } else {
                                    zeex_core::SelectionContextAction::EditText
                                });
                            }
                            Some(zeex_ui::FileViewerKind::Image) => {
                                actions.push(zeex_core::SelectionContextAction::EditImage);
                            }
                            None => {}
                        }
                    }
                    actions.push(zeex_core::SelectionContextAction::Copy);
                    if !is_readonly {
                        actions.push(zeex_core::SelectionContextAction::Cut);
                        actions.push(zeex_core::SelectionContextAction::Rename);
                        actions.push(zeex_core::SelectionContextAction::Delete);
                    }
                    window.actions.selection_actions = actions;
                }
                if let Some(bar) = self.toolbar.as_mut() {
                    bar.selected_paths = vec![row.path];
                }
            }
            self.sync_uia();
            invalidate(self.list);
        }
    }

    fn on_context_menu(&mut self, l: LPARAM) {
        if self.folder.is_none() || self.tabs.open || self.ops.overlay_active() {
            return;
        }
        let raw_x = signed_low_word(l.0);
        let raw_y = signed_high_word(l.0);
        if raw_x == -1 && raw_y == -1 {
            let (ax, ay) = self.context_menu_anchor();
            let on_item = self.folder.as_ref().is_some_and(|w| w.selected > 0);
            self.show_list_context_menu(ax, ay, on_item);
            return;
        }
        let mut pt = windows::Win32::Foundation::POINT { x: raw_x, y: raw_y };
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::ScreenToClient(self.list, &raw mut pt);
        }
        let on_item = self.hit_row_at_client(pt.x, pt.y).is_some();
        self.show_list_context_menu(raw_x, raw_y, on_item);
    }

    fn move_focus_by_key(&mut self, key: FocusKey) {
        let Some(folder) = self.folder.as_ref() else {
            return;
        };
        if folder.total == 0 {
            self.focus = None;
            return;
        }
        let visible = self.layout_config().metrics().visible_rows.max(1);
        let last_index = folder.total.saturating_sub(1);
        let current_index = self.focus.as_ref().map_or(self.first_visible, |target| {
            target.fallback_index.min(last_index)
        });
        let current_part = self
            .focus
            .as_ref()
            .map_or(RowFocusPart::Row, |target| target.part);
        let (next_index, next_part) = match key {
            FocusKey::Left => (current_index, RowFocusPart::Row),
            FocusKey::Right => (current_index, RowFocusPart::Toggle),
            FocusKey::Up => (current_index.saturating_sub(1), current_part),
            FocusKey::Down => (
                current_index.saturating_add(1).min(last_index),
                current_part,
            ),
            FocusKey::PageUp => (current_index.saturating_sub(visible), current_part),
            FocusKey::PageDown => (
                current_index.saturating_add(visible).min(last_index),
                current_part,
            ),
            FocusKey::Home => (0, RowFocusPart::Row),
            FocusKey::End => (last_index, current_part),
        };
        let next_path = folder.row_at(next_index).map_or_else(
            || {
                self.focus
                    .as_ref()
                    .filter(|target| target.fallback_index == next_index)
                    .map(|target| target.path.clone())
                    .unwrap_or_default()
            },
            |row| row.path.clone(),
        );
        self.focus = Some(FocusTarget {
            path: next_path,
            fallback_index: next_index,
            part: next_part,
        });
        self.ensure_index_visible(next_index);
        self.sync_uia();
        self.raise_current_focus();
        invalidate(self.list);
    }

    fn on_key_down(&mut self, key: u16) {
        match VIRTUAL_KEY(key) {
            VK_UP => self.move_focus_by_key(FocusKey::Up),
            VK_DOWN => self.move_focus_by_key(FocusKey::Down),
            VK_LEFT => self.move_focus_by_key(FocusKey::Left),
            VK_RIGHT => self.move_focus_by_key(FocusKey::Right),
            VK_PRIOR => self.move_focus_by_key(FocusKey::PageUp),
            VK_NEXT => self.move_focus_by_key(FocusKey::PageDown),
            VK_HOME => self.move_focus_by_key(FocusKey::Home),
            VK_END => self.move_focus_by_key(FocusKey::End),
            VK_BACK => self.submit(FolderWindow::back()),
            VK_ESCAPE => self.submit(FolderWindow::clear_selection()),
            VK_SPACE => {
                if let Some((row, _)) = self.focused_row() {
                    self.submit(row.toggle());
                }
            }
            VK_RETURN => {
                if let Some((row, part)) = self.focused_row() {
                    match part {
                        RowFocusPart::Row => {
                            if row.folder || !self.open_file_if_supported(&row.path, &row.name) {
                                self.submit(row.activate());
                            }
                        }
                        RowFocusPart::Toggle => self.submit(row.toggle()),
                    }
                }
            }
            VK_DELETE => {
                let can_delete = self.folder.as_ref().is_some_and(|w| {
                    w.actions
                        .selection_actions
                        .contains(&zeex_core::SelectionContextAction::Delete)
                });
                if can_delete {
                    self.send_input(Input::DeleteSelected);
                } else if self.folder.as_ref().is_some_and(|w| w.selected > 0) {
                    text(self.status, "Cannot delete — selected item is read-only.");
                }
            }
            VK_F2 => self.trigger_rename_shortcut(),
            other if unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } < 0 => {
                self.on_ctrl_key_down(other);
            }
            _ => {}
        }
    }

    fn trigger_rename_shortcut(&mut self) {
        let can_rename = self.folder.as_ref().is_some_and(|w| {
            w.actions
                .selection_actions
                .contains(&zeex_core::SelectionContextAction::Rename)
        });
        if can_rename {
            if let Some(from_path) = self
                .toolbar
                .as_ref()
                .filter(|bar| bar.selected_paths.len() == 1)
                .and_then(|bar| bar.selected_paths.first())
                .cloned()
            {
                self.open_prompt(super::operations::PromptKind::Rename { from_path });
            }
        } else if self.folder.as_ref().is_some_and(|w| w.selected == 1) {
            text(self.status, "Cannot rename — selected item is read-only.");
        }
    }

    fn on_ctrl_key_down(&mut self, key: VIRTUAL_KEY) {
        match key {
            VK_A => self.submit(FolderWindow::select_all()),
            VK_C => self.submit(zeex_core::SessionAction::CopySelected),
            VK_X => {
                let can_cut = self.folder.as_ref().is_some_and(|w| {
                    w.actions
                        .selection_actions
                        .contains(&zeex_core::SelectionContextAction::Cut)
                });
                if can_cut {
                    self.submit(zeex_core::SessionAction::CutSelected);
                } else if self.folder.as_ref().is_some_and(|w| w.selected > 0) {
                    text(self.status, "Cannot cut — selected item is read-only.");
                }
            }
            VK_V => {
                if self.folder.as_ref().is_some_and(|w| w.readonly) {
                    text(self.status, "Read-only folder — cannot paste here.");
                } else {
                    self.send_input(Input::Paste);
                }
            }
            VK_Z => self.trigger_undo(),
            VK_N => {
                if self.folder.as_ref().is_some_and(|w| w.readonly) {
                    text(self.status, "Read-only folder — cannot create items here.");
                } else {
                    let is_folder = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0;
                    self.open_prompt(if is_folder {
                        super::operations::PromptKind::CreateFolder
                    } else {
                        super::operations::PromptKind::CreateFile
                    });
                }
            }
            _ => {}
        }
    }

    pub(super) fn focused_row(&self) -> Option<(zeex_ui::Row, RowFocusPart)> {
        let folder = self.folder.as_ref()?;
        let target = self.focus.as_ref()?;
        let row = folder
            .index_of_path(&target.path)
            .and_then(|idx| folder.row_at(idx))
            .or_else(|| folder.row_at(target.fallback_index))?;
        Some((row.clone(), target.part))
    }
}
