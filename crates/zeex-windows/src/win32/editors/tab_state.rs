use std::collections::{BTreeSet, HashMap};

use zeex_core::{TabActiveView, TabId, VolumeId};
use zeex_ui::{NavigationAction, PersistedImageViewport, PersistedTextViewport, WorkspaceUiState};

use super::super::{App, Input};
use super::CloseTarget;
use crate::workspace_store::{load_workspace_ui_state, save_workspace_ui_state};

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
    workspace: WorkspaceUiState,
    text: HashMap<TabId, SavedTextViewport>,
    image: HashMap<TabId, SavedImageViewport>,
    pub pending_text_restore: Option<SavedTextViewport>,
    pub pending_image_restore: Option<SavedImageViewport>,
    pub pending_readonly_offset: Option<(String, u64)>,
    pub pending_close_dirty_tab: Option<TabId>,
}

impl PerTabEditorState {
    pub(super) fn load() -> Self {
        let workspace = load_workspace_ui_state();
        let mut text = HashMap::new();
        let mut image = HashMap::new();
        for (raw_id, entry) in &workspace.tabs {
            let Ok(tab_id) = TabId::new(raw_id.as_str()) else {
                continue;
            };
            if let Some(tv) = &entry.text {
                text.insert(
                    tab_id.clone(),
                    SavedTextViewport {
                        sel_start: tv.selection_start,
                        sel_end: tv.selection_end,
                        first_visible_line: tv.scroll_pos,
                        read_only_history: tv.read_only_history.clone(),
                    },
                );
            }
            if let Some(iv) = &entry.image {
                #[allow(clippy::cast_precision_loss)]
                let pan = (
                    iv.pan_x_milli as f32 / 1000.0,
                    iv.pan_y_milli as f32 / 1000.0,
                );
                image.insert(
                    tab_id,
                    SavedImageViewport {
                        path: iv.path.clone(),
                        zoom: (iv.zoom_permille / 10).clamp(100, 800),
                        pan,
                    },
                );
            }
        }
        Self {
            workspace,
            text,
            image,
            pending_text_restore: None,
            pending_image_restore: None,
            pending_readonly_offset: None,
            pending_close_dirty_tab: None,
        }
    }

    pub(super) const fn saved_dark_theme(&self) -> Option<bool> {
        self.workspace.dark_theme
    }

    pub(super) fn set_dark_theme(&mut self, dark: bool) {
        self.workspace.set_dark_theme(dark);
        save_workspace_ui_state(&self.workspace);
    }

    pub(super) fn saved_folder_scroll(
        &self,
        tab_id: &TabId,
        volume_id: &VolumeId,
        path: &str,
    ) -> Option<u32> {
        self.workspace
            .folder_scroll_for(tab_id.as_str(), volume_id.as_str(), path)
            .map(|(first, _)| first)
            .filter(|&first| first > 0)
    }

    pub(super) fn set_folder_scroll(
        &mut self,
        tab_id: &TabId,
        volume_id: &VolumeId,
        path: &str,
        first_visible: u32,
        persist: bool,
    ) {
        self.workspace.set_folder_scroll_for(
            tab_id.as_str(),
            volume_id.as_str(),
            path,
            first_visible,
            0,
        );
        if persist {
            save_workspace_ui_state(&self.workspace);
        }
    }

    pub(super) fn retain_live_tabs(&mut self, live_ids: &BTreeSet<String>) {
        self.text.retain(|id, _| live_ids.contains(id.as_str()));
        self.image.retain(|id, _| live_ids.contains(id.as_str()));
        let before = self.workspace.tabs.len();
        self.workspace.retain_tabs(live_ids);
        if self.workspace.tabs.len() != before {
            save_workspace_ui_state(&self.workspace);
        }
    }

    pub(super) fn clear_connected_session_state(&mut self) {
        self.text.clear();
        self.image.clear();
        self.pending_text_restore = None;
        self.pending_image_restore = None;
        self.pending_readonly_offset = None;
        self.pending_close_dirty_tab = None;
        self.workspace.clear_tabs();
        save_workspace_ui_state(&self.workspace);
    }

    pub(super) fn persist_now(&self) {
        save_workspace_ui_state(&self.workspace);
    }

    pub(super) fn save_text(&mut self, tab_id: TabId, viewport: SavedTextViewport) {
        self.workspace.set_text_viewport(
            tab_id.as_str(),
            PersistedTextViewport {
                selection_start: viewport.sel_start,
                selection_end: viewport.sel_end,
                scroll_pos: viewport.first_visible_line.max(0),
                read_only_history: viewport.read_only_history.clone(),
            },
        );
        self.text.insert(tab_id, viewport);
        save_workspace_ui_state(&self.workspace);
    }

    pub(super) fn get_text(&self, tab_id: &TabId) -> Option<SavedTextViewport> {
        self.text.get(tab_id).cloned()
    }

    pub(super) fn forget_text(&mut self, tab_id: &TabId) {
        self.text.remove(tab_id);
        self.workspace.clear_text_viewport(tab_id.as_str());
        save_workspace_ui_state(&self.workspace);
    }

    pub(super) fn save_image(&mut self, tab_id: TabId, viewport: SavedImageViewport) {
        #[allow(clippy::cast_possible_truncation)]
        let pan_x = (viewport.pan.0 * 1000.0).round() as i32;
        #[allow(clippy::cast_possible_truncation)]
        let pan_y = (viewport.pan.1 * 1000.0).round() as i32;
        self.workspace.set_image_viewport(
            tab_id.as_str(),
            PersistedImageViewport {
                path: viewport.path.clone(),
                zoom_permille: viewport.zoom.saturating_mul(10).clamp(1000, 8000),
                pan_x_milli: pan_x,
                pan_y_milli: pan_y,
            },
        );
        self.image.insert(tab_id, viewport);
        save_workspace_ui_state(&self.workspace);
    }

    pub(super) fn get_image(&self, tab_id: &TabId) -> Option<SavedImageViewport> {
        self.image.get(tab_id).cloned()
    }

    pub(super) fn forget_image(&mut self, tab_id: &TabId) {
        self.image.remove(tab_id);
        self.workspace.clear_image_viewport(tab_id.as_str());
        save_workspace_ui_state(&self.workspace);
    }

    pub(super) fn forget_tab(&mut self, tab_id: &TabId) {
        self.text.remove(tab_id);
        self.image.remove(tab_id);
        self.workspace.forget_tab(tab_id.as_str());
        save_workspace_ui_state(&self.workspace);
    }
}

impl App {
    pub(in crate::win32) fn active_tab_id(&self) -> Option<TabId> {
        self.tabs.data.as_ref().map(|nav| nav.active.clone())
    }

    pub(in crate::win32) fn persist_workspace_before_exit(&mut self) {
        if let Some(tab_id) = self.active_tab_id() {
            if let (Some(nav), Some(folder)) = (self.tabs.data.as_ref(), self.folder.as_ref()) {
                self.editors.tab_state.set_folder_scroll(
                    &tab_id,
                    &nav.volume_id,
                    &folder.path,
                    self.first_visible,
                    false,
                );
            }
            if self.editors.text.is_active() {
                self.flush_pending_text_sync(true);
                let viewport = self.editors.text.capture_viewport();
                self.editors.tab_state.save_text(tab_id, viewport);
                return;
            }
            if let Some(viewport) = self.editors.image.capture_viewport() {
                self.editors.tab_state.save_image(tab_id, viewport);
                return;
            }
        }
        self.editors.tab_state.persist_now();
    }

    pub(in crate::win32) fn save_active_tab_editor_viewport(&mut self) {
        let Some(tab_id) = self.active_tab_id() else {
            return;
        };
        if let (Some(nav), Some(folder)) = (self.tabs.data.as_ref(), self.folder.as_ref()) {
            self.editors.tab_state.set_folder_scroll(
                &tab_id,
                &nav.volume_id,
                &folder.path,
                self.first_visible,
                false,
            );
        }
        if self.editors.text.is_active() {
            self.flush_pending_text_sync(true);
            let viewport = self.editors.text.capture_viewport();
            self.editors.tab_state.save_text(tab_id, viewport);
        } else if let Some(viewport) = self.editors.image.capture_viewport() {
            self.editors.tab_state.save_image(tab_id, viewport);
        } else {
            self.editors.tab_state.persist_now();
        }
    }

    pub(in crate::win32) fn sync_workspace_on_folder_display(
        &mut self,
        initial: bool,
        path_changed: bool,
        update_first: u32,
        restored_scroll: bool,
    ) {
        if let (Some(nav), Some(folder)) = (self.tabs.data.as_ref(), self.folder.as_ref()) {
            let live_ids: BTreeSet<String> = nav
                .tabs
                .iter()
                .map(|tab| tab.id.as_str().to_owned())
                .collect();
            self.editors.tab_state.retain_live_tabs(&live_ids);
            if (initial || path_changed)
                && !restored_scroll
                && update_first == 0
                && let Some(saved_first) = self.editors.tab_state.saved_folder_scroll(
                    &nav.active,
                    &nav.volume_id,
                    &folder.path,
                )
            {
                self.first_visible = saved_first;
            }
            if path_changed {
                self.editors.tab_state.set_folder_scroll(
                    &nav.active,
                    &nav.volume_id,
                    &folder.path,
                    self.first_visible,
                    false,
                );
            }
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
