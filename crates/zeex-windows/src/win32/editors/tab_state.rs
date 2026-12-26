use std::collections::HashMap;

use zeex_core::{TabActiveView, TabId};
use zeex_ui::NavigationAction;

use super::super::{App, Input};
use super::CloseTarget;

#[derive(Clone, Default)]
pub(super) struct SavedTextViewport {
    pub sel_start: u32,
    pub sel_end: u32,
    pub first_visible_line: i32,
    pub read_only_history: Vec<u64>,
}

#[derive(Clone)]
pub(super) struct SavedImageViewport {
    pub path: String,
    pub zoom: u32,
    pub pan: (f32, f32),
}

#[derive(Default)]
pub(super) struct PerTabEditorState {
    text: HashMap<TabId, SavedTextViewport>,
    image: HashMap<TabId, SavedImageViewport>,
    pub pending_text_restore: Option<SavedTextViewport>,
    pub pending_image_restore: Option<SavedImageViewport>,
    pub pending_readonly_offset: Option<(String, u64)>,
    pub pending_close_dirty_tab: Option<TabId>,
}

impl PerTabEditorState {
    pub(super) fn clear(&mut self) {
        self.text.clear();
        self.image.clear();
        self.pending_text_restore = None;
        self.pending_image_restore = None;
        self.pending_readonly_offset = None;
        self.pending_close_dirty_tab = None;
    }

    pub(super) fn save_text(&mut self, tab_id: TabId, viewport: SavedTextViewport) {
        self.text.insert(tab_id, viewport);
    }

    pub(super) fn get_text(&self, tab_id: &TabId) -> Option<SavedTextViewport> {
        self.text.get(tab_id).cloned()
    }

    pub(super) fn forget_text(&mut self, tab_id: &TabId) {
        self.text.remove(tab_id);
    }

    pub(super) fn save_image(&mut self, tab_id: TabId, viewport: SavedImageViewport) {
        self.image.insert(tab_id, viewport);
    }

    pub(super) fn get_image(&self, tab_id: &TabId) -> Option<SavedImageViewport> {
        self.image.get(tab_id).cloned()
    }

    pub(super) fn forget_image(&mut self, tab_id: &TabId) {
        self.image.remove(tab_id);
    }

    pub(super) fn forget_tab(&mut self, tab_id: &TabId) {
        self.text.remove(tab_id);
        self.image.remove(tab_id);
    }
}

impl App {
    pub(in crate::win32) fn active_tab_id(&self) -> Option<TabId> {
        self.tabs.data.as_ref().map(|nav| nav.active.clone())
    }

    pub(in crate::win32) fn save_active_tab_editor_viewport(&mut self) {
        let Some(tab_id) = self.active_tab_id() else {
            return;
        };
        if self.editors.text.is_active() {
            self.flush_pending_text_sync(true);
            let viewport = self.editors.text.capture_viewport();
            self.editors.tab_state.save_text(tab_id, viewport);
        } else if let Some(viewport) = self.editors.image.capture_viewport() {
            self.editors.tab_state.save_image(tab_id, viewport);
        }
    }

    pub(in crate::win32) fn request_close_tab_safely(&mut self, tab_id: TabId) {
        let is_active = self.active_tab_id().as_ref() == Some(&tab_id);
        let tab_dirty = self.tabs.data.as_ref().is_some_and(|nav| {
            nav.tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .is_some_and(|tab| tab.dirty)
        });
        let active_dirty = is_active && self.editors.has_unsaved_text();
        if active_dirty || (is_active && tab_dirty) {
            self.tabs.open = false;
            self.request_close_text_editor(CloseTarget::CloseTab(tab_id));
            return;
        }
        if tab_dirty {
            self.save_active_tab_editor_viewport();
            self.editors.tab_state.pending_close_dirty_tab = Some(tab_id.clone());
            self.tabs.open = false;
            self.send_input(Input::Navigate(
                NavigationAction::Switch { id: tab_id },
                self.first_visible,
            ));
            return;
        }
        self.save_active_tab_editor_viewport();
        self.editors.tab_state.forget_tab(&tab_id);
        self.send_input(Input::Navigate(
            NavigationAction::Close { id: tab_id },
            self.first_visible,
        ));
    }

    pub(in crate::win32) fn sync_active_tab_view(&mut self, switched: bool) {
        if !switched {
            return;
        }
        let Some((active_tab, active_view)) = self
            .tabs
            .data
            .as_ref()
            .map(|nav| (nav.active.clone(), nav.active_view.clone()))
        else {
            return;
        };
        match active_view {
            TabActiveView::Folder => {
                if self.editors.text.is_active() || self.editors.image.is_active() {
                    self.editors.text.reset();
                    self.editors.image.reset();
                    self.layout();
                    if !self.tabs.open && !self.editors.settings_open() {
                        self.restore_list_focus();
                    }
                }
            }
            TabActiveView::TextEditor {
                path,
                document_id: Some(doc_id),
                ..
            } => {
                if !self.editors.text.matches_document(&doc_id) {
                    self.editors.image.reset();
                    self.editors.tab_state.pending_text_restore =
                        self.editors.tab_state.get_text(&active_tab);
                    self.editors.tab_state.pending_readonly_offset = None;
                    self.editors.text.begin_loading(&path);
                    self.send_input(Input::GetOpenText(doc_id));
                    self.layout();
                } else if self.editors.tab_state.pending_close_dirty_tab.as_ref()
                    == Some(&active_tab)
                {
                    let target = self.editors.tab_state.pending_close_dirty_tab.take();
                    if let Some(id) = target {
                        self.request_close_text_editor(CloseTarget::CloseTab(id));
                    }
                }
            }
            TabActiveView::TextEditor {
                path,
                document_id: None,
                read_only: true,
                window_offset_bytes,
                ..
            } => {
                if !self
                    .editors
                    .text
                    .matches_read_only(&path, window_offset_bytes)
                {
                    self.editors.image.reset();
                    self.editors.tab_state.pending_text_restore =
                        self.editors.tab_state.get_text(&active_tab);
                    self.editors.tab_state.pending_readonly_offset =
                        (window_offset_bytes > 0).then(|| (path.clone(), window_offset_bytes));
                    self.editors.text.begin_loading(&path);
                    self.send_input(Input::OpenText(path));
                    self.layout();
                }
            }
            TabActiveView::TextEditor { path, .. } => {
                if !self.editors.text.is_active() {
                    self.editors.image.reset();
                    self.editors.text.begin_loading(&path);
                    self.send_input(Input::OpenText(path));
                    self.layout();
                }
            }
            TabActiveView::ImageViewer { path } => {
                if (switched || !self.editors.image.is_active())
                    && !self.editors.image.matches_path(&path)
                {
                    self.editors.text.reset();
                    let saved = self
                        .editors
                        .tab_state
                        .get_image(&active_tab)
                        .filter(|vp| vp.path == path);
                    self.editors.tab_state.pending_image_restore = saved;
                    let request_id = self.editors.image.begin_loading(&path);
                    let (max_w, max_h) = self.image_preview_dimensions();
                    self.send_input(Input::OpenImage {
                        request_id,
                        path,
                        max_width: max_w,
                        max_height: max_h,
                        reduced_motion: self.reduced_motion,
                    });
                    self.layout();
                }
            }
        }
    }
}
