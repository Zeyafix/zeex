use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, RECT};
use windows::core::{Result, w};
use zeex_core::{TabId, TextDocumentSaveMode, TextEditorSnapshot};
use zeex_ui::{Palette, entry_name};

use super::super::{App, Input, set_enabled, text};
use super::richedit::{
    apply_richedit_style, cancel_richedit_inertia, create_richedit_input,
    get_richedit_first_visible_line, get_richedit_selection, read_full_text,
    read_visible_text_preview, scroll_richedit_page, scroll_richedit_to_edge,
    scroll_richedit_to_line, set_richedit_content, set_richedit_selection,
};
use super::tab_state::SavedTextViewport;
use super::text_search::{
    TEXT_SEARCH, TEXT_SEARCH_CLEAR, TEXT_SEARCH_CLOSE, TEXT_SEARCH_NEXT, TEXT_SEARCH_PREV,
    TextSearchBar,
};
use super::{editor_button, editor_header_label, editor_label, focus_control};
use crate::connection::{TextOpenUpdate, TextWindowUpdate};

pub(in crate::win32) const TEXT_BACK: usize = 300;
const TEXT_TITLE: usize = 301;
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::win32) const TEXT_DIRTY: usize = 302;
pub(in crate::win32) const TEXT_UNDO: usize = 303;
pub(in crate::win32) const TEXT_REDO: usize = 304;
pub(in crate::win32) const TEXT_SAVE: usize = 305;
const TEXT_BANNER: usize = 306;
pub(in crate::win32) const TEXT_INPUT: usize = 307;
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::win32) const TEXT_ERROR_LABEL: usize = 308;
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::win32) const TEXT_ERROR_BACK: usize = 309;
const TEXT_PREV_WINDOW: usize = 310;
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::win32) const TEXT_WINDOW_LABEL: usize = 311;
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::win32) const TEXT_NEXT_WINDOW: usize = 312;
pub(in crate::win32) const TEXT_CONFIRM_PRIMARY: usize = 313;
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::win32) const TEXT_CONFIRM_SECONDARY: usize = 314;
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::win32) const TEXT_CONFIRM_CANCEL: usize = 315;

const TEXT_SYNC_DEBOUNCE: Duration = Duration::from_millis(250);

#[derive(Clone, PartialEq, Eq)]
pub(in crate::win32) enum CloseTarget {
    BackToFiles,
    CloseTab(TabId),
    Disconnect,
    CloseWindow,
}

enum TextConfirm {
    UnsavedExit {
        target: CloseTarget,
    },
    ExternalConflict {
        document_id: String,
        deleted: bool,
        close_after: bool,
    },
}

enum TextMode {
    Loading,
    Editable {
        path: String,
        document_id: String,
        meta_subtitle: String,
        dirty: bool,
        can_undo: bool,
        can_redo: bool,
    },
    ReadOnly {
        path: String,
        history: Vec<u64>,
        current_offset: u64,
        next_offset: u64,
        has_more: bool,
        show_pager: bool,
    },
    Error,
}

pub(super) struct TextEditorState {
    mode: Option<TextMode>,
    confirm: Option<TextConfirm>,
    suppress_change: bool,
    pending_sync: Option<Instant>,
    back: HWND,
    title: HWND,
    dirty: HWND,
    undo: HWND,
    redo: HWND,
    save: HWND,
    banner: HWND,
    confirm_primary: HWND,
    confirm_secondary: HWND,
    confirm_cancel: HWND,
    input: HWND,
    error_label: HWND,
    error_back: HWND,
    prev_window: HWND,
    window_label: HWND,
    next_window: HWND,
    search: TextSearchBar,
}

impl TextEditorState {
    pub(super) fn new(root: HWND) -> Result<Self> {
        let input = create_richedit_input(root, TEXT_INPUT)?;
        let search = TextSearchBar::new(root)?;
        Ok(Self {
            mode: None,
            confirm: None,
            suppress_change: false,
            pending_sync: None,
            back: editor_button(root, TEXT_BACK, w!("Back to files"))?,
            title: editor_header_label(root, TEXT_TITLE, w!(""))?,
            dirty: editor_header_label(root, TEXT_DIRTY, w!("Unsaved"))?,
            undo: editor_button(root, TEXT_UNDO, w!("Undo"))?,
            redo: editor_button(root, TEXT_REDO, w!("Redo"))?,
            save: editor_button(root, TEXT_SAVE, w!("Save file"))?,
            banner: editor_label(root, TEXT_BANNER, w!(""))?,
            confirm_primary: editor_button(root, TEXT_CONFIRM_PRIMARY, w!("Save file"))?,
            confirm_secondary: editor_button(root, TEXT_CONFIRM_SECONDARY, w!("Discard"))?,
            confirm_cancel: editor_button(root, TEXT_CONFIRM_CANCEL, w!("Cancel"))?,
            input,
            error_label: editor_label(root, TEXT_ERROR_LABEL, w!(""))?,
            error_back: editor_button(root, TEXT_ERROR_BACK, w!("Back to files"))?,
            prev_window: editor_button(root, TEXT_PREV_WINDOW, w!("Previous"))?,
            window_label: editor_label(root, TEXT_WINDOW_LABEL, w!(""))?,
            next_window: editor_button(root, TEXT_NEXT_WINDOW, w!("Next"))?,
            search,
        })
    }

    pub(super) const fn is_active(&self) -> bool {
        self.mode.is_some()
    }

    pub(super) fn has_unsaved(&self) -> bool {
        matches!(self.mode, Some(TextMode::Editable { dirty: true, .. }))
            || self.pending_sync.is_some()
    }

    pub(super) fn reset(&mut self) {
        cancel_richedit_inertia(self.input);
        self.search.reset();
        self.mode = None;
        self.confirm = None;
        self.pending_sync = None;
    }

    pub(super) const fn can_search(&self) -> bool {
        matches!(
            self.mode,
            Some(TextMode::Editable { .. } | TextMode::ReadOnly { .. })
        )
    }

    pub(super) const fn search_open(&self) -> bool {
        self.search.is_open()
    }

    pub(super) fn search_no_match(&self) -> bool {
        self.search.is_no_match()
    }

    pub(super) const fn search_input_handle(&self) -> HWND {
        self.search.query_input_handle()
    }

    pub(super) fn open_search(&mut self) -> bool {
        if !self.can_search() {
            return false;
        }
        self.search.open_and_focus();
        true
    }

    pub(super) fn close_search(&mut self, palette: Palette) -> bool {
        self.search
            .close_and_clear(self.input, palette, &mut self.suppress_change)
    }

    pub(super) fn on_search_query_changed(&mut self, palette: Palette) -> bool {
        self.search
            .on_query_changed(self.input, palette, &mut self.suppress_change)
    }

    pub(super) fn clear_search_query(&mut self, palette: Palette) {
        self.search
            .clear_query(self.input, palette, &mut self.suppress_change);
    }

    pub(super) fn step_search(&mut self, forward: bool, palette: Palette) {
        let _ = self
            .search
            .step(forward, self.input, palette, &mut self.suppress_change);
    }

    pub(super) fn dismiss_confirm(&mut self) -> bool {
        self.confirm.take().is_some()
    }

    pub(super) fn active_document_id(&self) -> Option<String> {
        match &self.mode {
            Some(TextMode::Editable { document_id, .. }) => Some(document_id.clone()),
            _ => None,
        }
    }

    pub(super) fn matches_document(&self, id: &str) -> bool {
        matches!(&self.mode, Some(TextMode::Editable { document_id, .. }) if document_id == id)
    }

    pub(super) fn matches_read_only(&self, target_path: &str, offset: u64) -> bool {
        matches!(
            &self.mode,
            Some(TextMode::ReadOnly {
                path,
                current_offset,
                ..
            }) if path == target_path && *current_offset == offset
        )
    }

    pub(super) const fn input_handle(&self) -> HWND {
        self.input
    }

    pub(super) fn visible_text_preview(&self) -> String {
        read_visible_text_preview(self.input)
    }

    pub(super) fn cancel_scroll(&self) {
        cancel_richedit_inertia(self.input);
    }

    pub(super) fn scroll_page(&self, down: bool) {
        focus_control(self.input);
        scroll_richedit_page(self.input, down);
    }

    pub(super) fn scroll_edge(&self, bottom: bool) {
        focus_control(self.input);
        scroll_richedit_to_edge(self.input, bottom);
    }

    pub(super) fn capture_viewport(&self) -> SavedTextViewport {
        let (sel_start, sel_end) = get_richedit_selection(self.input);
        let first_visible_line = get_richedit_first_visible_line(self.input);
        let read_only_history = match &self.mode {
            Some(TextMode::ReadOnly { history, .. }) => history.clone(),
            _ => Vec::new(),
        };
        SavedTextViewport {
            sel_start,
            sel_end,
            first_visible_line,
            read_only_history,
        }
    }

    pub(super) fn restore_viewport(&mut self, viewport: SavedTextViewport) {
        if let Some(TextMode::ReadOnly { history, .. }) = &mut self.mode {
            *history = viewport.read_only_history;
            set_enabled(self.prev_window, !history.is_empty());
        }
        set_richedit_selection(self.input, viewport.sel_start, viewport.sel_end);
        scroll_richedit_to_line(self.input, viewport.first_visible_line);
    }

    fn active_file_name(&self) -> String {
        match &self.mode {
            Some(TextMode::Editable { path, .. }) => entry_name(path).to_owned(),
            _ => "file".to_owned(),
        }
    }

    pub(super) fn begin_loading(&mut self, path: &str) {
        self.confirm = None;
        self.pending_sync = None;
        self.search.reset();
        let name = entry_name(path);
        text(self.title, &format!("{name} · Loading…"));
        self.mode = Some(TextMode::Loading);
    }

    pub(super) fn apply_theme(&mut self, palette: Palette, font_scale_pct: u16) {
        self.suppress_change = true;
        apply_richedit_style(self.input, palette, font_scale_pct);
        self.suppress_change = false;
        self.search
            .reapply_theme(self.input, palette, &mut self.suppress_change);
    }

    fn set_richedit_text(&mut self, value: &str, read_only: bool, palette: Palette, scale: u16) {
        self.suppress_change = true;
        set_richedit_content(self.input, value, read_only, palette, scale);
        self.suppress_change = false;
    }

    fn sync_buttons(&self) {
        if let Some(TextMode::Editable {
            dirty,
            can_undo,
            can_redo,
            ..
        }) = &self.mode
        {
            let pending = self.pending_sync.is_some();
            let eff_dirty = *dirty || pending;
            let eff_undo = *can_undo || pending;
            let eff_redo = *can_redo && !pending;
            set_enabled(self.save, eff_dirty);
            set_enabled(self.undo, eff_undo);
            set_enabled(self.redo, eff_redo);
        }
    }

    fn record_input_changed(&mut self) -> bool {
        if self.suppress_change {
            return false;
        }
        if matches!(self.mode, Some(TextMode::Editable { .. })) {
            let was_dirty = self.has_unsaved();
            self.pending_sync = Some(Instant::now());
            self.sync_buttons();
            return !was_dirty;
        }
        false
    }

    fn take_pending_sync(&mut self, force: bool) -> Option<(String, String)> {
        let at = self.pending_sync?;
        if !force && at.elapsed() < TEXT_SYNC_DEBOUNCE {
            return None;
        }
        let Some(TextMode::Editable { document_id, .. }) = &self.mode else {
            return None;
        };
        let content = read_full_text(self.input);
        let doc_id = document_id.clone();
        self.pending_sync = None;
        Some((doc_id, content))
    }

    fn apply_opened(&mut self, opened: TextOpenUpdate, palette: Palette, scale: u16) -> HWND {
        self.search.reset();
        match opened {
            TextOpenUpdate::Editable {
                document_id,
                snapshot,
                meta,
            } => {
                text(
                    self.title,
                    &format!("{}  ·  {}", meta.file_name, meta.subtitle),
                );
                self.pending_sync = None;
                self.confirm = None;
                let content = snapshot.content.clone();
                self.mode = Some(TextMode::Editable {
                    path: snapshot.relative_path,
                    document_id,
                    meta_subtitle: meta.subtitle,
                    dirty: snapshot.is_dirty,
                    can_undo: snapshot.can_undo,
                    can_redo: snapshot.can_redo,
                });
                self.set_richedit_text(&content, false, palette, scale);
                self.sync_buttons();
                self.input
            }
            TextOpenUpdate::ReadOnly {
                document,
                window,
                meta,
            } => {
                text(
                    self.title,
                    &format!("{}  ·  {}", meta.file_name, meta.subtitle),
                );
                let banner = meta.read_only_banner.unwrap_or_default();
                let window_label = meta.window_label.unwrap_or_default();
                text(self.banner, &banner);
                text(self.window_label, &window_label);
                self.confirm = None;
                let has_more = window.has_more;
                let show_pager = has_more || window.byte_offset > 0;
                self.search.set_window_scoped(show_pager);
                let content = window.content.clone();
                self.mode = Some(TextMode::ReadOnly {
                    path: document.relative_path,
                    history: Vec::new(),
                    current_offset: window.byte_offset,
                    next_offset: window.next_byte_offset,
                    has_more,
                    show_pager,
                });
                self.set_richedit_text(&content, true, palette, scale);
                set_enabled(self.prev_window, false);
                set_enabled(self.next_window, has_more);
                self.input
            }
        }
    }

    fn apply_window(&mut self, update: &TextWindowUpdate, palette: Palette, scale: u16) -> bool {
        let Some(TextMode::ReadOnly {
            history,
            current_offset,
            next_offset,
            has_more,
            show_pager,
            ..
        }) = &mut self.mode
        else {
            return false;
        };
        *current_offset = update.window.byte_offset;
        *next_offset = update.window.next_byte_offset;
        *has_more = update.window.has_more;
        let can_prev = !history.is_empty();
        let can_next = *has_more;
        *show_pager = can_prev || can_next || update.window.byte_offset > 0;
        let window_scoped = *show_pager;
        text(self.window_label, &update.window_label);
        self.set_richedit_text(&update.window.content, true, palette, scale);
        set_enabled(self.prev_window, can_prev);
        set_enabled(self.next_window, can_next);
        self.search.set_window_scoped(window_scoped);
        self.search
            .refresh_for_content(self.input, palette, true, &mut self.suppress_change);
        true
    }

    fn apply_updated(
        &mut self,
        snapshot: &TextEditorSnapshot,
        replace_text: bool,
        palette: Palette,
        scale: u16,
    ) -> bool {
        let Some(TextMode::Editable {
            dirty,
            can_undo,
            can_redo,
            meta_subtitle,
            ..
        }) = &mut self.mode
        else {
            return false;
        };
        *dirty = snapshot.is_dirty;
        *can_undo = snapshot.can_undo;
        *can_redo = snapshot.can_redo;
        text(
            self.title,
            &format!(
                "{}  ·  {}",
                entry_name(&snapshot.relative_path),
                meta_subtitle
            ),
        );
        if replace_text && self.pending_sync.is_none() {
            self.set_richedit_text(&snapshot.content, false, palette, scale);
            self.search
                .refresh_for_content(self.input, palette, false, &mut self.suppress_change);
        }
        self.sync_buttons();
        true
    }

    fn apply_conflict(&mut self, document_id: String, deleted: bool, close_after: bool) -> HWND {
        let file_name = self.active_file_name();
        let message = if deleted {
            format!(
                "\"{file_name}\" was deleted outside the editor. Save your text as a new file or cancel?"
            )
        } else {
            format!(
                "\"{file_name}\" was modified outside the editor. Overwrite the file on disk or reload the latest version?"
            )
        };
        text(self.banner, &message);
        text(self.confirm_primary, "Overwrite file");
        text(self.confirm_secondary, "Reload from disk");
        self.confirm = Some(TextConfirm::ExternalConflict {
            document_id,
            deleted,
            close_after,
        });
        self.confirm_primary
    }

    fn apply_error(&mut self, file_name: &str, message: &str) -> HWND {
        text(self.title, &format!("Cannot open \"{file_name}\""));
        text(self.error_label, message);
        self.confirm = None;
        self.pending_sync = None;
        self.search.reset();
        self.mode = Some(TextMode::Error);
        self.error_back
    }

    fn prepare_unsaved_exit(&mut self, target: CloseTarget) -> HWND {
        let file_name = self.active_file_name();
        text(
            self.banner,
            &format!("Save changes to \"{file_name}\" before closing?"),
        );
        text(self.confirm_primary, "Save file");
        text(self.confirm_secondary, "Discard");
        self.confirm = Some(TextConfirm::UnsavedExit { target });
        self.confirm_primary
    }

    fn step_window_request(&mut self, next: bool) -> Option<(String, u64)> {
        let Some(TextMode::ReadOnly {
            path,
            history,
            current_offset,
            next_offset,
            has_more,
            ..
        }) = &mut self.mode
        else {
            return None;
        };
        if next {
            if *has_more {
                history.push(*current_offset);
                Some((path.clone(), *next_offset))
            } else {
                None
            }
        } else {
            history.pop().map(|prev| (path.clone(), prev))
        }
    }

    fn place_header(
        &self,
        area: [i32; 4],
        left_inset: i32,
        visible: bool,
        is_editable: bool,
        can_search: bool,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h, _button] = area;
        let is_dirty = self.has_unsaved();
        let icon_btn = (h + 4).max(36);
        let gap = pad / 2;
        let start_x = pad + left_inset;
        place(self.back, start_x, pad, icon_btn, h, visible);
        let actions_total = if is_editable {
            icon_btn * 4 + gap * 3
        } else if can_search {
            icon_btn
        } else {
            0
        };
        let dirty_w = if visible && is_editable && is_dirty {
            72
        } else {
            0
        };
        let title_x = start_x + icon_btn + pad;
        let title_w = (width - left_inset - icon_btn - pad - actions_total - dirty_w - pad).max(60);
        place(self.title, title_x, pad, title_w, h, visible);
        place(
            self.dirty,
            title_x + title_w + gap,
            pad,
            dirty_w,
            h,
            visible && is_editable && is_dirty,
        );

        let right_edge = pad + width;
        let search_x = if is_editable {
            right_edge - icon_btn * 4 - gap * 3
        } else {
            right_edge - icon_btn
        };
        self.search
            .place_toggle(search_x, pad, icon_btn, h, visible && can_search, place);
        place(
            self.save,
            right_edge - icon_btn,
            pad,
            icon_btn,
            h,
            visible && is_editable,
        );
        place(
            self.redo,
            right_edge - icon_btn * 2 - gap,
            pad,
            icon_btn,
            h,
            visible && is_editable,
        );
        place(
            self.undo,
            right_edge - icon_btn * 3 - gap * 2,
            pad,
            icon_btn,
            h,
            visible && is_editable,
        );
    }

    fn place_pager(
        &self,
        area: [i32; 4],
        pager_y: i32,
        visible: bool,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h, button] = area;
        place(self.prev_window, pad, pager_y, button, h, visible);
        place(
            self.window_label,
            pad + button + pad,
            pager_y,
            (width - button * 2 - pad * 2).max(40),
            h,
            visible,
        );
        place(
            self.next_window,
            pad + width - button,
            pager_y,
            button,
            h,
            visible,
        );
    }

    pub(super) fn place(
        &self,
        rect: RECT,
        area: [i32; 4],
        obscured: bool,
        left_inset: i32,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h, button] = area;
        let visible = self.mode.is_some() && !obscured;
        let is_editable = matches!(self.mode, Some(TextMode::Editable { .. }));
        let is_readonly = matches!(self.mode, Some(TextMode::ReadOnly { .. }));
        let is_error = matches!(self.mode, Some(TextMode::Error));
        let can_search = is_editable || is_readonly;
        let has_confirm = visible && self.confirm.is_some();

        self.place_header(area, left_inset, visible, is_editable, can_search, place);

        let mut content_top = pad + h + pad;
        if has_confirm {
            let btn_w = button.min((width - 2 * pad) / 4).max(88);
            place(self.banner, pad, content_top, width, h * 2, true);
            let btn_y = content_top + h * 2 + pad / 2;
            let show_secondary = !matches!(
                self.confirm,
                Some(TextConfirm::ExternalConflict { deleted: true, .. })
            );
            place(self.confirm_primary, pad, btn_y, btn_w, h, true);
            place(
                self.confirm_secondary,
                pad + btn_w + pad,
                btn_y,
                btn_w,
                h,
                show_secondary,
            );
            let cancel_x = if show_secondary {
                pad + (btn_w + pad) * 2
            } else {
                pad + btn_w + pad
            };
            place(self.confirm_cancel, cancel_x, btn_y, btn_w, h, true);
            content_top = btn_y + h + pad;
        } else if visible && is_readonly {
            place(self.banner, pad, content_top, width, h, true);
            place(self.confirm_primary, 0, 0, 1, 1, false);
            place(self.confirm_secondary, 0, 0, 1, 1, false);
            place(self.confirm_cancel, 0, 0, 1, 1, false);
            content_top += h + pad / 2;
        } else {
            place(self.banner, 0, 0, 1, 1, false);
            place(self.confirm_primary, 0, 0, 1, 1, false);
            place(self.confirm_secondary, 0, 0, 1, 1, false);
            place(self.confirm_cancel, 0, 0, 1, 1, false);
        }

        content_top += self
            .search
            .place_bar(area, content_top, visible && can_search, place);

        let show_pager = matches!(
            self.mode,
            Some(TextMode::ReadOnly {
                show_pager: true,
                ..
            })
        );
        let pager_h = if visible && show_pager { h + pad } else { 0 };
        let input_h = (rect.bottom - content_top - pad - pager_h).max(60);
        place(
            self.input,
            pad,
            content_top,
            width,
            input_h,
            visible && (is_editable || is_readonly),
        );

        let err_form = width.min(560);
        let err_left = pad + (width - err_form) / 2;
        place(
            self.error_label,
            err_left,
            content_top + pad * 2,
            err_form,
            h * 3,
            visible && is_error,
        );
        place(
            self.error_back,
            err_left,
            content_top + pad * 3 + h * 3,
            button,
            h,
            visible && is_error,
        );

        let pager_y = rect.bottom - pad - h;
        self.place_pager(
            [pad, width, h, button],
            pager_y,
            visible && show_pager,
            place,
        );
    }
}

impl App {
    pub(in crate::win32) fn on_text_input_changed(&mut self) {
        let became_dirty = self.editors.text.record_input_changed();
        if self.editors.text.search_open() {
            let palette = self.palette;
            let state = &mut self.editors.text;
            state.search.refresh_for_content(
                state.input,
                palette,
                false,
                &mut state.suppress_change,
            );
            let _ = self.sync_chrome();
        }
        if became_dirty {
            self.layout();
        }
    }

    pub(in crate::win32) fn flush_pending_text_sync(&mut self, force: bool) {
        if let Some((document_id, content)) = self.editors.text.take_pending_sync(force) {
            self.send_input(Input::UpdateText {
                document_id,
                content,
            });
        }
    }

    pub(in crate::win32) fn handle_text_opened(&mut self, opened: TextOpenUpdate) {
        let focus = self
            .editors
            .text
            .apply_opened(opened, self.palette, self.font_scale_pct);
        if let Some(viewport) = self.editors.tab_state.pending_text_restore.take() {
            self.editors.text.restore_viewport(viewport);
        }
        if let Some((path, offset_bytes)) = self.editors.tab_state.pending_readonly_offset.take() {
            self.send_input(Input::ReadTextWindow { path, offset_bytes });
        }
        self.layout();
        if !self.tabs.open && !self.editors.settings_open() {
            focus_control(focus);
        }
        if let Some(tab_id) = self.editors.tab_state.pending_close_dirty_tab.take() {
            self.request_close_text_editor(CloseTarget::CloseTab(tab_id));
        }
    }

    pub(in crate::win32) fn handle_text_window(&mut self, update: &TextWindowUpdate) {
        if self
            .editors
            .text
            .apply_window(update, self.palette, self.font_scale_pct)
        {
            self.layout();
        }
    }

    pub(in crate::win32) fn handle_text_updated(
        &mut self,
        snapshot: &TextEditorSnapshot,
        replace_text: bool,
    ) {
        if self.editors.text.apply_updated(
            snapshot,
            replace_text,
            self.palette,
            self.font_scale_pct,
        ) {
            self.layout();
        }
    }

    pub(in crate::win32) fn handle_text_saved(
        &mut self,
        snapshot: &TextEditorSnapshot,
        close_after: bool,
    ) {
        let confirm = self.editors.text.confirm.take();
        self.handle_text_updated(snapshot, false);
        text(self.status, "File saved.");
        if close_after {
            let target = confirm.map_or(CloseTarget::BackToFiles, |item| match item {
                TextConfirm::UnsavedExit { target } => target,
                TextConfirm::ExternalConflict { .. } => CloseTarget::BackToFiles,
            });
            self.close_text_editor_immediately(target);
        }
    }

    pub(in crate::win32) fn handle_text_conflict(
        &mut self,
        document_id: String,
        deleted: bool,
        close_after: bool,
    ) {
        let focus = self
            .editors
            .text
            .apply_conflict(document_id, deleted, close_after);
        self.layout();
        focus_control(focus);
    }

    pub(in crate::win32) fn handle_text_error(&mut self, file_name: &str, message: &str) {
        let focus = self.editors.text.apply_error(file_name, message);
        self.layout();
        focus_control(focus);
    }

    pub(in crate::win32) fn request_close_text_editor(&mut self, target: CloseTarget) {
        if self.editors.has_unsaved_text() {
            let focus = self.editors.text.prepare_unsaved_exit(target);
            self.layout();
            focus_control(focus);
        } else {
            self.close_text_editor_immediately(target);
        }
    }

    fn flush_and_active_document_id(&mut self) -> Option<String> {
        self.flush_pending_text_sync(true);
        self.editors.text.active_document_id()
    }

    pub(in crate::win32) fn trigger_text_save(
        &mut self,
        mode: TextDocumentSaveMode,
        close_after: bool,
    ) {
        if let Some(document_id) = self.flush_and_active_document_id() {
            self.send_input(Input::SaveText {
                document_id,
                mode,
                close_after,
            });
        }
    }

    pub(in crate::win32) fn trigger_text_undo(&mut self) {
        if let Some(document_id) = self.flush_and_active_document_id() {
            self.send_input(Input::UndoText(document_id));
        }
    }

    pub(in crate::win32) fn trigger_text_redo(&mut self) {
        if let Some(document_id) = self.flush_and_active_document_id() {
            self.send_input(Input::RedoText(document_id));
        }
    }

    pub(super) fn text_editor_click(&mut self, id: usize) -> bool {
        match id {
            TEXT_BACK | TEXT_ERROR_BACK => {
                self.request_close_text_editor(CloseTarget::BackToFiles);
            }
            TEXT_SEARCH => self.toggle_text_search(),
            TEXT_SEARCH_CLEAR => self.clear_text_search_query(),
            TEXT_SEARCH_PREV => self.step_text_search(false),
            TEXT_SEARCH_NEXT => self.step_text_search(true),
            TEXT_SEARCH_CLOSE => {
                let _ = self.close_text_search();
            }
            TEXT_UNDO => self.trigger_text_undo(),
            TEXT_REDO => self.trigger_text_redo(),
            TEXT_SAVE => self.trigger_text_save(TextDocumentSaveMode::StrictRevision, false),
            TEXT_PREV_WINDOW => self.step_text_window(false),
            TEXT_NEXT_WINDOW => self.step_text_window(true),
            TEXT_CONFIRM_PRIMARY => self.confirm_text_primary(),
            TEXT_CONFIRM_SECONDARY => self.confirm_text_secondary(),
            TEXT_CONFIRM_CANCEL => {
                self.editors.text.confirm = None;
                self.layout();
                focus_control(self.editors.text.input);
            }
            _ => return false,
        }
        true
    }

    fn step_text_window(&mut self, next: bool) {
        if let Some((path, offset_bytes)) = self.editors.text.step_window_request(next) {
            self.send_input(Input::ReadTextWindow { path, offset_bytes });
        }
    }

    fn confirm_text_primary(&mut self) {
        match self.editors.text.confirm.take() {
            Some(TextConfirm::UnsavedExit { target }) => {
                self.editors.text.confirm = Some(TextConfirm::UnsavedExit { target });
                self.trigger_text_save(TextDocumentSaveMode::StrictRevision, true);
            }
            Some(TextConfirm::ExternalConflict {
                document_id,
                close_after,
                ..
            }) => {
                self.send_input(Input::SaveText {
                    document_id,
                    mode: TextDocumentSaveMode::ForceOverwrite,
                    close_after,
                });
            }
            None => {}
        }
    }

    fn confirm_text_secondary(&mut self) {
        match self.editors.text.confirm.take() {
            Some(TextConfirm::UnsavedExit { target }) => {
                self.close_text_editor_immediately(target);
            }
            Some(TextConfirm::ExternalConflict { .. }) => {
                if let Some(TextMode::Editable { path, .. }) = &self.editors.text.mode {
                    let target_path = path.clone();
                    self.open_text_editor(&target_path);
                }
            }
            None => {}
        }
    }
}

#[cfg(test)]
#[path = "text_tests.rs"]
mod tests;
