use std::collections::BTreeSet;

use crate::contracts::{ContextAction, SessionId, TabId, ZeexError};
use crate::fs::VolumeId;
use crate::fs::path::parse_non_root_segments;
use crate::session::manager::SessionManager;
use crate::session::state::{TabState, build_breadcrumbs, parent_of_relative_path};
use crate::session::types::{
    BackActionOutcome, ClipboardMode, ClosedTabRecord, NavigateUpOutcome, SelectionState,
    SessionClipboard, SessionEvent, SessionSnapshot, TabActiveView, TabSnapshot,
};
use crate::session::validation::{
    heal_directory_path, validate_existing_child_entry, validate_existing_directory,
    validate_tab_id,
};

impl SessionManager {
    pub fn open_tab(
        &mut self,
        session_id: &SessionId,
        relative_dir: &str,
    ) -> Result<TabSnapshot, ZeexError> {
        let volume_id = self.active_volume_id(session_id)?;
        self.open_tab_on_volume(session_id, &volume_id, relative_dir)
    }

    pub fn open_tab_on_volume(
        &mut self,
        session_id: &SessionId,
        volume_id: &VolumeId,
        relative_dir: &str,
    ) -> Result<TabSnapshot, ZeexError> {
        VolumeId::validate_str(volume_id.as_str())?;
        let _ = self.session(session_id)?;
        let root = self.volumes.require_root(volume_id)?;
        let validated_dir = validate_existing_directory(root, relative_dir)?;
        let tab_id = self.allocate_tab_id()?;
        let tab = TabState::new(tab_id.clone(), volume_id.clone(), validated_dir);
        let snapshot = tab.snapshot(&self.volumes);
        let session = self.session_mut(session_id)?;
        session.tabs.push(tab);
        session.active_tab_id = tab_id;
        Ok(snapshot)
    }

    pub fn switch_volume(
        &mut self,
        session_id: &SessionId,
        volume_id: &VolumeId,
    ) -> Result<TabSnapshot, ZeexError> {
        VolumeId::validate_str(volume_id.as_str())?;
        let _ = self.session(session_id)?;
        let root = self.volumes.require_root(volume_id)?;
        let validated_root = validate_existing_directory(root, "")?;
        let tab_id = self.session(session_id)?.active_tab_id.clone();
        self.listings.forget(session_id, Some(&tab_id));
        let volumes = self.volumes.clone();
        let session = self.session_mut(session_id)?;
        let active_tab = session.active_tab_mut()?;
        active_tab.volume_id = volume_id.clone();
        active_tab.current_path = validated_root;
        active_tab.selected_paths.clear();
        active_tab.active_view = TabActiveView::Folder;
        Ok(active_tab.snapshot(&volumes))
    }

    pub fn switch_tab(
        &mut self,
        session_id: &SessionId,
        tab_id: &TabId,
    ) -> Result<TabSnapshot, ZeexError> {
        validate_tab_id(tab_id)?;
        let volumes = self.volumes.clone();
        let session = self.session_mut(session_id)?;
        let target = session
            .tabs
            .iter()
            .find(|tab| tab.tab_id == *tab_id)
            .ok_or_else(|| ZeexError::NotFound {
                path: tab_id.as_str().to_owned(),
            })?;
        let snapshot = target.snapshot(&volumes);
        session.active_tab_id = tab_id.clone();
        Ok(snapshot)
    }

    pub fn switch_next_tab(&mut self, session_id: &SessionId) -> Result<TabSnapshot, ZeexError> {
        let volumes = self.volumes.clone();
        let session = self.session_mut(session_id)?;
        let current_index = session.active_tab_index()?;
        let count = session.tabs.len();
        let next_index = (current_index + 1) % count;
        let next_tab = session
            .tabs
            .get(next_index)
            .ok_or_else(|| ZeexError::Internal {
                detail: String::from("failed to resolve next tab"),
            })?;
        let next_id = next_tab.tab_id.clone();
        let snapshot = next_tab.snapshot(&volumes);
        session.active_tab_id = next_id;
        Ok(snapshot)
    }

    pub fn switch_previous_tab(
        &mut self,
        session_id: &SessionId,
    ) -> Result<TabSnapshot, ZeexError> {
        let volumes = self.volumes.clone();
        let session = self.session_mut(session_id)?;
        let current_index = session.active_tab_index()?;
        let count = session.tabs.len();
        let previous_index = if current_index == 0 {
            count.saturating_sub(1)
        } else {
            current_index - 1
        };
        let previous_tab = session
            .tabs
            .get(previous_index)
            .ok_or_else(|| ZeexError::Internal {
                detail: String::from("failed to resolve previous tab"),
            })?;
        let previous_id = previous_tab.tab_id.clone();
        let snapshot = previous_tab.snapshot(&volumes);
        session.active_tab_id = previous_id;
        Ok(snapshot)
    }

    pub fn navigate_to(
        &mut self,
        session_id: &SessionId,
        relative_dir: &str,
    ) -> Result<TabSnapshot, ZeexError> {
        let (tab_id, volume_id) = {
            let session = self.session(session_id)?;
            let active = session.active_tab()?;
            (active.tab_id.clone(), active.volume_id.clone())
        };
        let root = self.volumes.require_root(&volume_id)?;
        let validated_dir = validate_existing_directory(root, relative_dir)?;
        self.listings.forget(session_id, Some(&tab_id));
        let volumes = self.volumes.clone();
        let session = self.session_mut(session_id)?;
        let active_tab = session.active_tab_mut()?;
        active_tab.current_path = validated_dir;
        active_tab.selected_paths.clear();
        active_tab.active_view = TabActiveView::Folder;
        Ok(active_tab.snapshot(&volumes))
    }

    pub fn navigate_up(&mut self, session_id: &SessionId) -> Result<NavigateUpOutcome, ZeexError> {
        let (tab_id, volume_id, current_path) = {
            let active = self.session(session_id)?.active_tab()?;
            (
                active.tab_id.clone(),
                active.volume_id.clone(),
                active.current_path.clone(),
            )
        };
        if current_path.is_empty() {
            return Ok(NavigateUpOutcome::AtRoot);
        }
        let root = self.volumes.require_root(&volume_id)?;
        let immediate_parent = parent_of_relative_path(&current_path);
        let target_dir = heal_directory_path(root, &immediate_parent);
        let validated_dir = validate_existing_directory(root, &target_dir)?;
        self.listings.forget(session_id, Some(&tab_id));
        let session = self.session_mut(session_id)?;
        let active_tab = session.active_tab_mut()?;
        active_tab.current_path.clone_from(&validated_dir);
        active_tab.selected_paths.clear();
        active_tab.active_view = TabActiveView::Folder;
        Ok(NavigateUpOutcome::Navigated {
            path: validated_dir,
        })
    }

    pub fn navigate_to_breadcrumb(
        &mut self,
        session_id: &SessionId,
        index: usize,
    ) -> Result<TabSnapshot, ZeexError> {
        let current_path = self.session(session_id)?.active_tab()?.current_path.clone();
        let breadcrumbs = build_breadcrumbs(&current_path);
        let target = breadcrumbs
            .get(index)
            .ok_or_else(|| ZeexError::InvalidPath {
                path: index.to_string(),
                reason: String::from("breadcrumb index is out of range"),
            })?;
        self.navigate_to(session_id, &target.relative_path)
    }

    pub fn close_tab(
        &mut self,
        session_id: &SessionId,
        tab_id: &TabId,
    ) -> Result<SessionSnapshot, ZeexError> {
        validate_tab_id(tab_id)?;
        let tab_index = {
            let session = self.session(session_id)?;
            session
                .tabs
                .iter()
                .position(|tab| tab.tab_id == *tab_id)
                .ok_or_else(|| ZeexError::NotFound {
                    path: tab_id.as_str().to_owned(),
                })?
        };

        let needs_replacement_root = self.session(session_id)?.tabs.len() == 1;
        let replacement_tab_id = if needs_replacement_root {
            Some(self.allocate_tab_id()?)
        } else {
            None
        };
        let primary_id = self.volumes.primary_id().clone();
        let volumes = self.volumes.clone();

        let session = self.session_mut(session_id)?;
        let removed = session.tabs.remove(tab_index);
        let closed_was_active = session.active_tab_id == removed.tab_id;
        session.record_closed_tab(ClosedTabRecord {
            previous_tab_id: removed.tab_id,
            volume_id: volumes.persisted_volume_id(&removed.volume_id),
            relative_path: removed.current_path,
        });

        if let Some(fresh_id) = replacement_tab_id {
            session
                .tabs
                .push(TabState::new(fresh_id.clone(), primary_id, String::new()));
            session.active_tab_id = fresh_id;
        } else if closed_was_active {
            let next_index = tab_index.min(session.tabs.len().saturating_sub(1));
            let next_active_id = session
                .tabs
                .get(next_index)
                .map(|tab| tab.tab_id.clone())
                .ok_or_else(|| ZeexError::Internal {
                    detail: String::from("failed to activate replacement tab after close"),
                })?;
            session.active_tab_id = next_active_id;
        }

        self.listings.forget(session_id, Some(tab_id));
        self.session_snapshot(session_id)
    }

    pub fn reopen_last_closed_tab(
        &mut self,
        session_id: &SessionId,
    ) -> Result<TabSnapshot, ZeexError> {
        let record = {
            let session = self.session_mut(session_id)?;
            session
                .closed_tabs
                .pop_back()
                .ok_or_else(|| ZeexError::NotFound {
                    path: String::from("closed_tabs"),
                })?
        };

        let requested_volume_id = self.volumes.resolve_volume_id(record.volume_id.as_ref());
        let (target_volume_id, validated_dir) =
            if let Ok(root) = self.volumes.require_root(&requested_volume_id) {
                let healed_dir = heal_directory_path(root, &record.relative_path);
                let validated = validate_existing_directory(root, &healed_dir)?;
                (requested_volume_id.clone(), validated)
            } else {
                let primary_id = self.volumes.primary_id().clone();
                let validated = validate_existing_directory(self.volumes.primary_root(), "")?;
                (primary_id, validated)
            };

        let new_tab_id = self.allocate_tab_id()?;
        let new_tab = TabState::new(
            new_tab_id.clone(),
            target_volume_id.clone(),
            validated_dir.clone(),
        );
        let snapshot = new_tab.snapshot(&self.volumes);
        let previous_vol = self.volumes.persisted_volume_id(&requested_volume_id);
        let current_vol = self.volumes.persisted_volume_id(&target_volume_id);

        let session = self.session_mut(session_id)?;
        session.tabs.push(new_tab);
        session.active_tab_id = new_tab_id.clone();

        if validated_dir != record.relative_path || target_volume_id != requested_volume_id {
            session.push_event(SessionEvent::TabPathHealed {
                tab_id: new_tab_id,
                previous_path: record.relative_path,
                current_path: validated_dir,
                previous_volume_id: previous_vol,
                current_volume_id: current_vol,
            });
        }

        Ok(snapshot)
    }

    pub fn toggle_selection(
        &mut self,
        session_id: &SessionId,
        relative_path: &str,
    ) -> Result<SelectionState, ZeexError> {
        let (volume_id, current_dir) = {
            let active = self.session(session_id)?.active_tab()?;
            (active.volume_id.clone(), active.current_path.clone())
        };
        let root = self.volumes.require_root(&volume_id)?;
        let validated = root.resolve_non_root(relative_path)?;
        let normalized = validated.relative_path().to_owned();

        if validated.parent_relative_path() != Some(current_dir.as_str()) {
            return Err(ZeexError::InvalidPath {
                path: normalized,
                reason: String::from("selected entry is not in the active tab directory"),
            });
        }

        let already_selected = self
            .session(session_id)?
            .active_tab()?
            .selected_paths
            .contains(&normalized);

        if !already_selected {
            let _ = validate_existing_child_entry(root, &current_dir, &normalized)?;
        }

        let active_tab = self.session_mut(session_id)?.active_tab_mut()?;
        if already_selected {
            active_tab.selected_paths.remove(&normalized);
        } else {
            active_tab.selected_paths.insert(normalized);
        }
        Ok(active_tab.selection_state())
    }

    pub fn select_only(
        &mut self,
        session_id: &SessionId,
        relative_path: &str,
    ) -> Result<SelectionState, ZeexError> {
        let (volume_id, current_dir) = {
            let active = self.session(session_id)?.active_tab()?;
            (active.volume_id.clone(), active.current_path.clone())
        };
        let root = self.volumes.require_root(&volume_id)?;
        let validated = validate_existing_child_entry(root, &current_dir, relative_path)?;
        let active_tab = self.session_mut(session_id)?.active_tab_mut()?;
        active_tab.selected_paths.clear();
        active_tab.selected_paths.insert(validated);
        Ok(active_tab.selection_state())
    }

    pub fn select_many<I, S>(
        &mut self,
        session_id: &SessionId,
        relative_paths: I,
    ) -> Result<SelectionState, ZeexError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let (volume_id, current_dir) = {
            let active = self.session(session_id)?.active_tab()?;
            (active.volume_id.clone(), active.current_path.clone())
        };
        let root = self.volumes.require_root(&volume_id)?;
        let mut validated_set = BTreeSet::new();
        for candidate in relative_paths {
            let validated = validate_existing_child_entry(root, &current_dir, candidate.as_ref())?;
            validated_set.insert(validated);
        }
        let active_tab = self.session_mut(session_id)?.active_tab_mut()?;
        active_tab.selected_paths = validated_set;
        Ok(active_tab.selection_state())
    }

    pub fn select_all(&mut self, session_id: &SessionId) -> Result<SelectionState, ZeexError> {
        let (volume_id, current_dir) = {
            let active = self.session(session_id)?.active_tab()?;
            (active.volume_id.clone(), active.current_path.clone())
        };
        let root = self.volumes.require_root(&volume_id)?;
        let selected_set = root.directory_paths(&current_dir)?;
        let active_tab = self.session_mut(session_id)?.active_tab_mut()?;
        active_tab.selected_paths = selected_set;
        Ok(active_tab.selection_state())
    }

    pub fn clear_selection(&mut self, session_id: &SessionId) -> Result<SelectionState, ZeexError> {
        let active_tab = self.session_mut(session_id)?.active_tab_mut()?;
        active_tab.selected_paths.clear();
        Ok(active_tab.selection_state())
    }

    pub fn handle_back_action(
        &mut self,
        session_id: &SessionId,
    ) -> Result<BackActionOutcome, ZeexError> {
        let has_selection = !self
            .session(session_id)?
            .active_tab()?
            .selected_paths
            .is_empty();
        if has_selection {
            let _ = self.clear_selection(session_id)?;
            return Ok(BackActionOutcome::SelectionCleared);
        }

        match self.navigate_up(session_id)? {
            NavigateUpOutcome::Navigated { path } => Ok(BackActionOutcome::NavigatedUp { path }),
            NavigateUpOutcome::AtRoot => Ok(BackActionOutcome::AtRoot),
        }
    }

    pub fn copy_selected(&mut self, session_id: &SessionId) -> Result<SessionClipboard, ZeexError> {
        self.snapshot_selection_to_clipboard(session_id, ClipboardMode::Copy)
    }

    pub fn cut_selected(&mut self, session_id: &SessionId) -> Result<SessionClipboard, ZeexError> {
        self.snapshot_selection_to_clipboard(session_id, ClipboardMode::Cut)
    }

    pub fn clear_clipboard(&mut self, session_id: &SessionId) -> Result<(), ZeexError> {
        let session = self.session_mut(session_id)?;
        session.clipboard = None;
        Ok(())
    }

    pub fn remove_clipboard_entry(
        &mut self,
        session_id: &SessionId,
        raw_path: &str,
    ) -> Result<Option<SessionClipboard>, ZeexError> {
        let segments = parse_non_root_segments(raw_path)?;
        let normalized = segments.join("/");
        let session = self.session_mut(session_id)?;
        let Some(clip) = session.clipboard.as_mut() else {
            return Err(ZeexError::NotFound { path: normalized });
        };
        let before = clip.entries.len();
        clip.entries.retain(|entry| entry != &normalized);
        if clip.entries.len() == before {
            return Err(ZeexError::NotFound { path: normalized });
        }
        if clip.entries.is_empty() {
            session.clipboard = None;
        }
        Ok(session.clipboard.clone())
    }

    pub fn set_clipboard(
        &mut self,
        session_id: &SessionId,
        mode: ClipboardMode,
        paths: &[String],
    ) -> Result<SessionClipboard, ZeexError> {
        let volume_id = self.active_volume_id(session_id)?;
        self.set_clipboard_in_volume(session_id, &volume_id, mode, paths)
    }

    pub fn set_clipboard_in_volume(
        &mut self,
        session_id: &SessionId,
        volume_id: &VolumeId,
        mode: ClipboardMode,
        paths: &[String],
    ) -> Result<SessionClipboard, ZeexError> {
        let action = match mode {
            ClipboardMode::Copy => ContextAction::Copy,
            ClipboardMode::Cut => ContextAction::Move,
        };
        let _ = self.session(session_id)?;
        if paths.is_empty() {
            return Err(ZeexError::UnsupportedAction { action });
        }

        let root = self.volumes.require_root(volume_id)?;
        let mut validated_entries = Vec::with_capacity(paths.len());
        let mut seen = BTreeSet::new();
        for raw_path in paths {
            let validated = root.resolve_non_root(raw_path)?;
            let _ = root.entry_metadata(validated.relative_path())?;
            if mode == ClipboardMode::Cut {
                let segments = parse_non_root_segments(validated.relative_path())?;
                root.ensure_writable_existing_entry(&segments, validated.relative_path(), "cut")?;
            }
            let normalized = validated.relative_path().to_owned();
            if seen.insert(normalized.clone()) {
                validated_entries.push(normalized);
            }
        }

        let clipboard = SessionClipboard {
            mode,
            volume_id: self.volumes.persisted_volume_id(volume_id),
            entries: validated_entries,
        };
        self.session_mut(session_id)?.clipboard = Some(clipboard.clone());
        Ok(clipboard)
    }

    pub fn clipboard(&self, session_id: &SessionId) -> Result<Option<SessionClipboard>, ZeexError> {
        Ok(self.session(session_id)?.clipboard.clone())
    }

    pub(crate) fn replace_clipboard_raw(
        &mut self,
        session_id: &SessionId,
        clipboard: Option<SessionClipboard>,
    ) -> Result<(), ZeexError> {
        self.session_mut(session_id)?.clipboard = clipboard;
        Ok(())
    }

    fn snapshot_selection_to_clipboard(
        &mut self,
        session_id: &SessionId,
        mode: ClipboardMode,
    ) -> Result<SessionClipboard, ZeexError> {
        let action = match mode {
            ClipboardMode::Copy => ContextAction::Copy,
            ClipboardMode::Cut => ContextAction::Move,
        };
        let (volume_id, current_dir, selected): (VolumeId, String, Vec<String>) = {
            let active_tab = self.session(session_id)?.active_tab()?;
            if active_tab.selected_paths.is_empty() {
                return Err(ZeexError::UnsupportedAction { action });
            }
            (
                active_tab.volume_id.clone(),
                active_tab.current_path.clone(),
                active_tab.selected_paths.iter().cloned().collect(),
            )
        };

        let root = self.volumes.require_root(&volume_id)?;
        let mut validated_entries = Vec::with_capacity(selected.len());
        for entry in &selected {
            let validated = validate_existing_child_entry(root, &current_dir, entry)?;
            if mode == ClipboardMode::Cut {
                let segments = parse_non_root_segments(&validated)?;
                root.ensure_writable_existing_entry(&segments, &validated, "cut")?;
            }
            validated_entries.push(validated);
        }

        let clipboard = SessionClipboard {
            mode,
            volume_id: self.volumes.persisted_volume_id(&volume_id),
            entries: validated_entries,
        };
        self.session_mut(session_id)?.clipboard = Some(clipboard.clone());
        Ok(clipboard)
    }
}
