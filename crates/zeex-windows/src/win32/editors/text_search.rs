#[cfg(test)]
use windows::Win32::Foundation::RECT;
use windows::Win32::{
    Foundation::HWND,
    UI::{
        Controls::{EM_SETCUEBANNER, EM_SETSEL},
        WindowsAndMessaging::{ES_AUTOHSCROLL, WINDOW_STYLE, WS_BORDER, WS_TABSTOP},
    },
};
use windows::core::{Result, w};
use zeex_core::TextSearchMatch;
use zeex_ui::{EditorSearchSession, Palette};

use super::super::{App, control, read, send, set_enabled, text};
use super::richedit::{
    apply_richedit_search_highlights, clear_richedit_search_highlights, get_richedit_selection,
    read_full_text,
};
use super::{editor_button, editor_header_label, focus_control};

pub(in crate::win32) const TEXT_SEARCH: usize = 700;
pub(in crate::win32) const TEXT_SEARCH_INPUT: usize = 701;
pub(in crate::win32) const TEXT_SEARCH_CLEAR: usize = 702;
pub(in crate::win32) const TEXT_SEARCH_COUNTER: usize = 703;
pub(in crate::win32) const TEXT_SEARCH_PREV: usize = 704;
pub(in crate::win32) const TEXT_SEARCH_NEXT: usize = 705;
pub(in crate::win32) const TEXT_SEARCH_CLOSE: usize = 706;

pub(super) struct TextSearchBar {
    session: EditorSearchSession,
    suppress_query_change: bool,
    toggle_btn: HWND,
    query_input: HWND,
    clear_btn: HWND,
    counter: HWND,
    prev_btn: HWND,
    next_btn: HWND,
    close_btn: HWND,
}

impl TextSearchBar {
    pub(super) fn new(root: HWND) -> Result<Self> {
        let query_input = control(
            root,
            w!("EDIT"),
            w!(""),
            TEXT_SEARCH_INPUT,
            WS_TABSTOP | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL.unsigned_abs()),
        )?;
        let cue = w!("Find in file…");
        send(query_input, EM_SETCUEBANNER, 1, cue.as_ptr() as isize);

        let bar = Self {
            session: EditorSearchSession::default(),
            suppress_query_change: false,
            toggle_btn: editor_button(root, TEXT_SEARCH, w!("Find in file"))?,
            query_input,
            clear_btn: editor_button(root, TEXT_SEARCH_CLEAR, w!("Clear search"))?,
            counter: editor_header_label(root, TEXT_SEARCH_COUNTER, w!(""))?,
            prev_btn: editor_button(root, TEXT_SEARCH_PREV, w!("Previous match"))?,
            next_btn: editor_button(root, TEXT_SEARCH_NEXT, w!("Next match"))?,
            close_btn: editor_button(root, TEXT_SEARCH_CLOSE, w!("Close find bar"))?,
        };
        bar.sync_controls();
        Ok(bar)
    }

    #[cfg(test)]
    pub(super) fn fake(base_id: usize) -> Self {
        let fake = |offset: usize| HWND(std::ptr::without_provenance_mut(base_id + offset));
        Self {
            session: EditorSearchSession::default(),
            suppress_query_change: false,
            toggle_btn: fake(0),
            query_input: fake(1),
            clear_btn: fake(2),
            counter: fake(3),
            prev_btn: fake(4),
            next_btn: fake(5),
            close_btn: fake(6),
        }
    }

    pub(super) const fn is_open(&self) -> bool {
        self.session.is_open()
    }

    pub(super) fn is_no_match(&self) -> bool {
        self.session.is_open() && self.session.is_no_match()
    }

    pub(super) const fn query_input_handle(&self) -> HWND {
        self.query_input
    }

    #[cfg(test)]
    pub(super) const fn toggle_handle(&self) -> HWND {
        self.toggle_btn
    }

    #[cfg(test)]
    pub(super) const fn clear_handle(&self) -> HWND {
        self.clear_btn
    }

    #[cfg(test)]
    pub(super) const fn counter_handle(&self) -> HWND {
        self.counter
    }

    #[cfg(test)]
    pub(super) const fn prev_handle(&self) -> HWND {
        self.prev_btn
    }

    #[cfg(test)]
    pub(super) const fn next_handle(&self) -> HWND {
        self.next_btn
    }

    #[cfg(test)]
    pub(super) const fn close_handle(&self) -> HWND {
        self.close_btn
    }

    pub(super) fn set_window_scoped(&mut self, window_scoped: bool) {
        self.session.set_window_scoped(window_scoped);
        self.sync_controls();
    }

    pub(super) fn reset(&mut self) {
        self.session.reset();
        self.set_query_text("");
        self.sync_controls();
    }

    pub(super) fn open_and_focus(&mut self) {
        self.session.open();
        self.sync_controls();
        focus_control(self.query_input);
        send(self.query_input, EM_SETSEL, 0, -1);
    }

    pub(super) fn close_and_clear(
        &mut self,
        editor_input: HWND,
        palette: Palette,
        suppress_editor_change: &mut bool,
    ) -> bool {
        if !self.session.is_open() {
            return false;
        }
        self.session.close();
        self.set_query_text("");
        self.sync_controls();
        *suppress_editor_change = true;
        clear_richedit_search_highlights(editor_input, palette);
        *suppress_editor_change = false;
        focus_control(editor_input);
        true
    }

    pub(super) fn clear_query(
        &mut self,
        editor_input: HWND,
        palette: Palette,
        suppress_editor_change: &mut bool,
    ) {
        self.session.clear_query();
        self.set_query_text("");
        self.sync_controls();
        *suppress_editor_change = true;
        clear_richedit_search_highlights(editor_input, palette);
        *suppress_editor_change = false;
        focus_control(self.query_input);
    }

    pub(super) fn on_query_changed(
        &mut self,
        editor_input: HWND,
        palette: Palette,
        suppress_editor_change: &mut bool,
    ) -> bool {
        if self.suppress_query_change || !self.session.is_open() {
            return false;
        }
        let query = read(self.query_input);
        let content = read_full_text(editor_input);
        let (sel_start, _) = get_richedit_selection(editor_input);
        let was_empty = self.session.query().is_empty();
        self.session.set_query(query, &content, sel_start);
        self.sync_controls();
        self.paint_highlights(editor_input, palette, true, suppress_editor_change);
        was_empty != self.session.query().is_empty()
    }

    pub(super) fn refresh_for_content(
        &mut self,
        editor_input: HWND,
        palette: Palette,
        scroll_to_active: bool,
        suppress_editor_change: &mut bool,
    ) {
        if !self.session.is_open() {
            return;
        }
        let content = read_full_text(editor_input);
        let (sel_start, _) = get_richedit_selection(editor_input);
        self.session.refresh_content(&content, sel_start);
        self.sync_controls();
        self.paint_highlights(
            editor_input,
            palette,
            scroll_to_active,
            suppress_editor_change,
        );
    }

    pub(super) fn reapply_theme(
        &self,
        editor_input: HWND,
        palette: Palette,
        suppress_editor_change: &mut bool,
    ) {
        if !self.session.is_open() || self.session.matches().is_empty() {
            return;
        }
        self.paint_highlights(editor_input, palette, false, suppress_editor_change);
    }

    pub(super) fn step(
        &mut self,
        forward: bool,
        editor_input: HWND,
        palette: Palette,
        suppress_editor_change: &mut bool,
    ) -> Option<TextSearchMatch> {
        if !self.session.is_open() {
            return None;
        }
        let matched = self.session.step(forward);
        self.sync_controls();
        if matched.is_some() {
            self.paint_highlights(editor_input, palette, true, suppress_editor_change);
        }
        matched
    }

    fn set_query_text(&mut self, value: &str) {
        self.suppress_query_change = true;
        text(self.query_input, value);
        self.suppress_query_change = false;
    }

    fn sync_controls(&self) {
        let label = self.session.counter_label();
        text(self.counter, &label);
        let can_step = self.session.can_step();
        set_enabled(self.prev_btn, can_step);
        set_enabled(self.next_btn, can_step);
    }

    fn paint_highlights(
        &self,
        editor_input: HWND,
        palette: Palette,
        scroll_to_active: bool,
        suppress_editor_change: &mut bool,
    ) {
        *suppress_editor_change = true;
        if self.session.matches().is_empty() {
            clear_richedit_search_highlights(editor_input, palette);
        } else {
            apply_richedit_search_highlights(
                editor_input,
                self.session.matches(),
                self.session.active_index(),
                palette,
                scroll_to_active,
            );
        }
        *suppress_editor_change = false;
    }

    pub(super) fn place_toggle(
        &self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        visible: bool,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        place(self.toggle_btn, x, y, w, h, visible);
    }

    pub(super) fn place_bar(
        &self,
        area: [i32; 4],
        top_y: i32,
        visible: bool,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) -> i32 {
        let [pad, width, h, _button] = area;
        if !visible || !self.session.is_open() {
            for hidden in [
                self.query_input,
                self.clear_btn,
                self.counter,
                self.prev_btn,
                self.next_btn,
                self.close_btn,
            ] {
                place(hidden, 0, 0, 1, 1, false);
            }
            return 0;
        }

        let icon_btn = (h + 4).max(36);
        let gap = (pad / 2).max(6);
        let has_query = !self.session.query().is_empty();
        let clear_w = if has_query { icon_btn } else { 0 };
        let clear_gap = if has_query { gap } else { 0 };
        let counter_w = if self.session.window_scoped() {
            (h * 4).max(132)
        } else {
            (h * 3).max(96)
        };
        let min_single_row_input = (h * 4).max(140);
        let controls_total = clear_w + clear_gap + counter_w + gap + icon_btn * 3 + gap * 3;
        let single_row_input_w = width - controls_total;

        if single_row_input_w >= min_single_row_input {
            let right_edge = pad + width;
            let close_x = right_edge - icon_btn;
            let next_x = close_x - gap - icon_btn;
            let prev_x = next_x - gap - icon_btn;
            let counter_x = prev_x - gap - counter_w;
            let clear_x = counter_x - gap - clear_w;
            let input_w = (clear_x - clear_gap - pad).max(80);
            place(self.query_input, pad, top_y, input_w, h, true);
            place(self.clear_btn, clear_x, top_y, clear_w, h, has_query);
            place(self.counter, counter_x, top_y, counter_w, h, true);
            place(self.prev_btn, prev_x, top_y, icon_btn, h, true);
            place(self.next_btn, next_x, top_y, icon_btn, h, true);
            place(self.close_btn, close_x, top_y, icon_btn, h, true);
            h + gap
        } else {
            let row1_input_w = (width - clear_w - clear_gap).max(80);
            place(self.query_input, pad, top_y, row1_input_w, h, true);
            place(
                self.clear_btn,
                pad + row1_input_w + clear_gap,
                top_y,
                clear_w,
                h,
                has_query,
            );
            let row2_y = top_y + h + gap;
            let right_edge = pad + width;
            let close_x = right_edge - icon_btn;
            let next_x = close_x - gap - icon_btn;
            let prev_x = next_x - gap - icon_btn;
            let flex_counter_w = (prev_x - gap - pad).max(40);
            place(self.counter, pad, row2_y, flex_counter_w, h, true);
            place(self.prev_btn, prev_x, row2_y, icon_btn, h, true);
            place(self.next_btn, next_x, row2_y, icon_btn, h, true);
            place(self.close_btn, close_x, row2_y, icon_btn, h, true);
            h * 2 + gap * 2
        }
    }

    #[cfg(test)]
    pub(super) fn set_test_open_with_query(&mut self, query: &str, content: &str) {
        self.session.open();
        self.session.set_query(query, content, 0);
    }

    #[cfg(test)]
    pub(super) fn layout_bounds(
        &self,
        area: [i32; 4],
        top_y: i32,
        visible: bool,
    ) -> (i32, std::collections::BTreeMap<isize, (RECT, bool)>) {
        let out = std::cell::RefCell::new(std::collections::BTreeMap::new());
        let consumed = self.place_bar(area, top_y, visible, &|hwnd, x, y, w, h, vis| {
            out.borrow_mut().insert(
                hwnd.0 as isize,
                (
                    RECT {
                        left: x,
                        top: y,
                        right: x + w,
                        bottom: y + h,
                    },
                    vis,
                ),
            );
        });
        (consumed, out.into_inner())
    }
}

impl App {
    pub(in crate::win32) fn on_text_search_query_changed(&mut self) {
        let palette = self.palette;
        let clear_toggled = self.editors.text.on_search_query_changed(palette);
        let _ = self.sync_chrome();
        if clear_toggled {
            self.layout();
        }
    }

    pub(in crate::win32) fn open_text_search(&mut self) {
        if self.editors.text.open_search() {
            self.layout();
            focus_control(self.editors.text.search_input_handle());
        }
    }

    pub(in crate::win32) fn close_text_search(&mut self) -> bool {
        let closed = self.editors.text.close_search(self.palette);
        if closed {
            self.layout();
        }
        closed
    }

    pub(in crate::win32) fn toggle_text_search(&mut self) {
        if self.editors.text.search_open() {
            let _ = self.close_text_search();
        } else {
            self.open_text_search();
        }
    }

    pub(in crate::win32) fn clear_text_search_query(&mut self) {
        self.editors.text.clear_search_query(self.palette);
        self.layout();
    }

    pub(in crate::win32) fn step_text_search(&mut self, forward: bool) {
        self.editors.text.step_search(forward, self.palette);
        let _ = self.sync_chrome();
    }
}
