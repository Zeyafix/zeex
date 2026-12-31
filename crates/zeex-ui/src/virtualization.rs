use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use zeex_core::{
    CoreCommand, CoreEvent, DirectoryEntryDetails, MAX_DIRECTORY_ROWS, SessionAction,
    SessionSnapshot, TabId, VolumeId, ZeexError,
};

use crate::{FolderSemantics, FolderView, FolderWindow, LayoutConfig, Row, RowFocusPart};

const MAX_STALE_RETRIES: u8 = 3;
pub const MAX_FOLDER_SCROLL_HISTORY_PER_TAB: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FolderScrollOffset {
    pub first: u32,
    pub top_px: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FolderScrollEntry {
    volume_id: VolumeId,
    path: String,
    offset: FolderScrollOffset,
}

fn is_strict_descendant_path(candidate: &str, ancestor: &str) -> bool {
    if candidate == ancestor {
        return false;
    }
    if ancestor.is_empty() {
        return true;
    }
    candidate
        .strip_prefix(ancestor)
        .is_some_and(|rest| rest.starts_with('/'))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FocusTarget {
    pub path: String,
    pub fallback_index: u32,
    pub part: RowFocusPart,
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FocusKey {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRequest {
    pub generation: u64,
    pub command: CoreCommand,
    pub first: u32,
    pub visible: u32,
    pub revision_pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceptOutcome {
    Accepted {
        revision_changed: bool,
        scroll_to: Option<u32>,
        follow_up: Option<PendingRequest>,
    },
    IgnoredStale,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryAction {
    Retry(PendingRequest),
    Failed,
}

#[must_use]
pub fn reconcile_focus(
    focus: &mut Option<FocusTarget>,
    window: &FolderWindow,
    path_changed: bool,
    first_visible: u32,
) -> Option<u32> {
    if window.total == 0 {
        *focus = None;
        return None;
    }
    if path_changed {
        let index = first_visible.clamp(
            window.offset,
            window.end_offset().saturating_sub(1).max(window.offset),
        );
        let first = window.row_at(index)?;
        *focus = Some(FocusTarget {
            path: first.path.clone(),
            fallback_index: index,
            part: RowFocusPart::Row,
        });
        return Some(index);
    }
    if let Some(target) = focus.as_mut() {
        if let Some(found_index) = window.index_of_path(&target.path) {
            let shifted = target.fallback_index != found_index;
            target.fallback_index = found_index;
            return shifted.then_some(found_index);
        }
        let in_materialized_slice =
            target.fallback_index >= window.offset && target.fallback_index < window.end_offset();
        if target.fallback_index >= window.total || in_materialized_slice {
            let clamped = target.fallback_index.min(window.total.saturating_sub(1));
            target.fallback_index = clamped;
            if let Some(replacement) = window.row_at(clamped) {
                target.path.clone_from(&replacement.path);
            }
            return Some(clamped);
        }
        return None;
    }
    let first = window.rows.first()?;
    *focus = Some(FocusTarget {
        path: first.path.clone(),
        fallback_index: window.offset,
        part: RowFocusPart::Row,
    });
    None
}

#[derive(Debug, Default, Clone)]
pub struct VirtualFolder {
    positions: HashMap<TabId, Vec<FolderScrollEntry>>,
    tab_id: Option<TabId>,
    volume_id: Option<VolumeId>,
    path: Option<String>,
    window: Option<FolderWindow>,
    first_visible: u32,
    top_px: i32,
    restored_scroll: bool,
    visible_rows: u32,
    focus: Option<FocusTarget>,
    generation: u64,
    in_flight: Option<PendingRequest>,
    pending_target_first: Option<u32>,
    stale_retries: u8,
    tz_offset_secs: i32,
}

impl VirtualFolder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn active_tab(&self) -> Option<&TabId> {
        self.tab_id.as_ref()
    }

    #[must_use]
    pub fn active_volume(&self) -> Option<&VolumeId> {
        self.volume_id.as_ref()
    }

    #[must_use]
    pub fn window(&self) -> Option<&FolderWindow> {
        self.window.as_ref()
    }

    pub fn window_mut(&mut self) -> Option<&mut FolderWindow> {
        self.window.as_mut()
    }

    pub fn set_tz_offset_secs(&mut self, tz_offset_secs: i32) {
        if self.tz_offset_secs != tz_offset_secs {
            self.tz_offset_secs = tz_offset_secs;
            if let Some(window) = self.window.as_mut() {
                window.apply_tz_offset(tz_offset_secs);
            }
        }
    }

    #[must_use]
    pub const fn tz_offset_secs(&self) -> i32 {
        self.tz_offset_secs
    }

    pub fn apply_entry_details(&mut self, details: &[DirectoryEntryDetails]) -> bool {
        self.window
            .as_mut()
            .is_some_and(|window| window.apply_entry_details(details, self.tz_offset_secs))
    }

    #[must_use]
    pub fn focus(&self) -> Option<&FocusTarget> {
        self.focus.as_ref()
    }

    #[must_use]
    pub const fn first_visible(&self) -> u32 {
        self.first_visible
    }

    #[must_use]
    pub const fn top_px(&self) -> i32 {
        self.top_px
    }

    #[must_use]
    pub const fn restored_scroll(&self) -> bool {
        self.restored_scroll
    }

    #[must_use]
    pub const fn visible_rows(&self) -> u32 {
        self.visible_rows
    }

    #[must_use]
    pub fn is_covered(&self, first: u32, visible: u32) -> bool {
        let Some(window) = &self.window else {
            return false;
        };
        let visible = visible.clamp(1, MAX_DIRECTORY_ROWS);
        let lookahead = visible / 2;
        window.covers(first, visible.saturating_add(lookahead))
    }

    fn issue(
        &mut self,
        view: FolderView<'_>,
        first: u32,
        visible: u32,
        revision: Option<String>,
    ) -> PendingRequest {
        self.generation = self.generation.saturating_add(1);
        let visible = visible.clamp(1, MAX_DIRECTORY_ROWS);
        self.visible_rows = visible;
        let revision_pinned = revision.is_some();
        let command = view.viewport(first, visible, revision);
        let pending = PendingRequest {
            generation: self.generation,
            command,
            first,
            visible,
            revision_pinned,
        };
        self.in_flight = Some(pending.clone());
        pending
    }

    pub fn remember_position(&mut self, first: u32) {
        self.remember_scroll(first, 0);
    }

    pub fn remember_scroll(&mut self, first: u32, top_px: i32) {
        if let (Some(id), Some(volume), Some(path)) = (&self.tab_id, &self.volume_id, &self.path) {
            self.first_visible = first;
            self.top_px = top_px;
            let history = self.positions.entry(id.clone()).or_default();
            history.retain(|entry| !(entry.volume_id == *volume && entry.path == *path));
            history.push(FolderScrollEntry {
                volume_id: volume.clone(),
                path: path.clone(),
                offset: FolderScrollOffset { first, top_px },
            });
            if history.len() > MAX_FOLDER_SCROLL_HISTORY_PER_TAB {
                let drop_count = history.len() - MAX_FOLDER_SCROLL_HISTORY_PER_TAB;
                history.drain(..drop_count);
            }
        }
    }

    #[must_use]
    pub fn remembered_history_len(&self, tab_id: &TabId) -> usize {
        self.positions.get(tab_id).map_or(0, Vec::len)
    }

    #[must_use]
    pub fn sync_session(
        &mut self,
        session: &SessionSnapshot,
        visible_rows: u32,
        force_reload: bool,
    ) -> Option<PendingRequest> {
        let view = FolderView::new(session)?;
        let open: HashSet<_> = session.tabs.iter().map(|tab| &tab.tab_id).collect();
        self.positions.retain(|id, _| open.contains(id));
        let tab_id = view.active_tab().tab_id.clone();
        let volume_id = view.active_tab().volume_id.clone();
        let current_path = view.current_path().to_owned();
        let same_tab = self.tab_id.as_ref() == Some(&tab_id);
        let volume_changed = self.volume_id.as_ref() != Some(&volume_id);
        let path_changed = self.path.as_deref() != Some(&current_path);
        let location_changed = !same_tab || volume_changed || path_changed;
        if location_changed {
            if same_tab && volume_changed {
                if let Some(history) = self.positions.get_mut(&tab_id) {
                    history.retain(|entry| entry.volume_id == volume_id);
                }
            } else if same_tab
                && let Some(prev) = self.path.as_deref()
                && is_strict_descendant_path(prev, &current_path)
                && let Some(history) = self.positions.get_mut(&tab_id)
            {
                history.retain(|entry| {
                    !(entry.volume_id == volume_id
                        && is_strict_descendant_path(&entry.path, &current_path))
                });
            }

            let remembered = self.positions.get_mut(&tab_id).and_then(|history| {
                let pos = history.iter().rposition(|entry| {
                    entry.volume_id == volume_id && entry.path == current_path
                })?;
                Some(history.remove(pos).offset)
            });

            let (first, top_px, restored) = match remembered {
                Some(offset) => (offset.first, offset.top_px, true),
                None => (0, 0, false),
            };
            self.tab_id = Some(tab_id);
            self.volume_id = Some(volume_id);
            self.path = Some(current_path);
            self.window = None;
            self.first_visible = first;
            self.top_px = top_px;
            self.restored_scroll = restored;
            self.focus = None;
            self.pending_target_first = None;
            self.stale_retries = 0;
            return Some(self.issue(view, first, visible_rows, None));
        }
        self.restored_scroll = false;
        self.stale_retries = 0;
        let revision = if force_reload {
            None
        } else {
            self.window.as_ref().map(|window| window.revision.clone())
        };
        Some(self.issue(view, self.first_visible, visible_rows, revision))
    }

    #[must_use]
    pub fn scroll_to(
        &mut self,
        session: &SessionSnapshot,
        first: u32,
        visible_rows: u32,
    ) -> Option<PendingRequest> {
        let view = FolderView::new(session)?;
        let visible = visible_rows.clamp(1, MAX_DIRECTORY_ROWS);
        let clamped_first = self.window.as_ref().map_or(first, |window| {
            if window.total == 0 {
                0
            } else {
                first.min(window.total.saturating_sub(1))
            }
        });
        if clamped_first != self.first_visible {
            self.top_px = 0;
        }
        self.first_visible = clamped_first;
        self.restored_scroll = false;
        self.visible_rows = visible;
        if self.is_covered(clamped_first, visible) {
            return None;
        }
        self.stale_retries = 0;
        let revision = self.window.as_ref().map(|window| window.revision.clone());
        Some(self.issue(view, clamped_first, visible, revision))
    }

    fn reconcile_viewport_bounds(
        &mut self,
        view: FolderView<'_>,
        window: &FolderWindow,
    ) -> Option<AcceptOutcome> {
        let visible = self.visible_rows.max(1);
        if window.total > 0 && window.rows.is_empty() {
            let clamped = window.total.saturating_sub(visible);
            self.first_visible = clamped;
            self.top_px = 0;
            self.pending_target_first = None;
            let follow_up = self.issue(
                view,
                clamped,
                self.visible_rows,
                Some(window.revision.clone()),
            );
            return Some(AcceptOutcome::Accepted {
                revision_changed: true,
                scroll_to: Some(clamped),
                follow_up: Some(follow_up),
            });
        }
        if let Some(target_first) = self.pending_target_first.take() {
            let clamped = if window.total == 0 {
                0
            } else if target_first >= window.total {
                window.total.saturating_sub(visible)
            } else {
                target_first
            };
            if clamped != target_first {
                self.top_px = 0;
            }
            self.first_visible = clamped;
            if window.total > 0 && !window.covers(clamped, visible) {
                let follow_up = self.issue(
                    view,
                    clamped,
                    self.visible_rows,
                    Some(window.revision.clone()),
                );
                return Some(AcceptOutcome::Accepted {
                    revision_changed: true,
                    scroll_to: Some(clamped),
                    follow_up: Some(follow_up),
                });
            }
        }
        if window.total == 0 {
            self.first_visible = 0;
            self.top_px = 0;
        } else if self.first_visible > window.total.saturating_sub(1) {
            let clamped = window.total.saturating_sub(visible);
            self.first_visible = clamped;
            self.top_px = 0;
            if !window.covers(clamped, visible) {
                let follow_up = self.issue(
                    view,
                    clamped,
                    self.visible_rows,
                    Some(window.revision.clone()),
                );
                return Some(AcceptOutcome::Accepted {
                    revision_changed: true,
                    scroll_to: Some(clamped),
                    follow_up: Some(follow_up),
                });
            }
        }
        None
    }

    #[must_use]
    pub fn accept_page(
        &mut self,
        generation: u64,
        request: &CoreCommand,
        session: &SessionSnapshot,
        response: &CoreEvent,
    ) -> AcceptOutcome {
        let Some(in_flight) = self.in_flight.as_ref() else {
            return AcceptOutcome::IgnoredStale;
        };
        if in_flight.generation != generation || &in_flight.command != request {
            return AcceptOutcome::IgnoredStale;
        }
        let Some(view) = FolderView::new(session) else {
            return AcceptOutcome::IgnoredStale;
        };
        let Some(page) = view.page(request, response) else {
            return AcceptOutcome::IgnoredStale;
        };
        let window = page.present_with_tz(self.tz_offset_secs);
        self.in_flight = None;
        self.stale_retries = 0;

        if let Some(follow_up) = self.reconcile_viewport_bounds(view, &window) {
            return follow_up;
        }

        let path_changed = self
            .window
            .as_ref()
            .is_none_or(|previous| previous.path != window.path);
        let revision_changed = self
            .window
            .as_ref()
            .is_none_or(|previous| previous.revision != window.revision);

        let mut scroll_to =
            reconcile_focus(&mut self.focus, &window, path_changed, self.first_visible);
        if let Some(target_index) = scroll_to
            && window.row_at(target_index).is_none()
            && window.total > 0
        {
            let target_first = target_index.min(window.total.saturating_sub(1));
            self.first_visible = target_first;
            let follow_up = self.issue(
                view,
                target_first,
                self.visible_rows,
                Some(window.revision.clone()),
            );
            self.window = Some(window);
            return AcceptOutcome::Accepted {
                revision_changed,
                scroll_to: Some(target_first),
                follow_up: Some(follow_up),
            };
        }

        if let Some(target_index) = scroll_to {
            let visible = self.visible_rows.max(1);
            let viewport_end = self.first_visible.saturating_add(visible);
            if target_index < self.first_visible {
                self.first_visible = target_index;
            } else if target_index >= viewport_end {
                self.first_visible = target_index.saturating_sub(visible.saturating_sub(1));
            } else {
                scroll_to = None;
            }
        }

        self.window = Some(window);
        AcceptOutcome::Accepted {
            revision_changed,
            scroll_to,
            follow_up: None,
        }
    }

    #[must_use]
    pub fn handle_error(
        &mut self,
        generation: u64,
        session: &SessionSnapshot,
        error: &ZeexError,
    ) -> Option<RecoveryAction> {
        let in_flight = self.in_flight.as_ref()?;
        if in_flight.generation != generation {
            return None;
        }
        let failed = self.in_flight.take()?;
        let Some(view) = FolderView::new(session) else {
            return Some(RecoveryAction::Failed);
        };
        match error {
            ZeexError::StaleDirectory { .. } => {
                if failed.revision_pinned {
                    self.stale_retries = 0;
                    Some(RecoveryAction::Retry(self.issue(
                        view,
                        self.first_visible,
                        failed.visible,
                        None,
                    )))
                } else if self.stale_retries < MAX_STALE_RETRIES {
                    self.stale_retries = self.stale_retries.saturating_add(1);
                    Some(RecoveryAction::Retry(self.issue(
                        view,
                        self.first_visible,
                        failed.visible,
                        None,
                    )))
                } else {
                    Some(RecoveryAction::Failed)
                }
            }
            ZeexError::InvalidDirectoryRange { offset, .. } if *offset > 0 => {
                self.pending_target_first = Some(self.first_visible);
                Some(RecoveryAction::Retry(self.issue(
                    view,
                    0,
                    failed.visible,
                    None,
                )))
            }
            _ => Some(RecoveryAction::Failed),
        }
    }

    #[must_use]
    pub fn move_focus(&mut self, key: FocusKey) -> Option<u32> {
        let window = self.window.as_ref()?;
        if window.total == 0 {
            self.focus = None;
            return None;
        }
        let last_index = window.total.saturating_sub(1);
        let page = self.visible_rows.max(1);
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
            FocusKey::PageUp => (current_index.saturating_sub(page), current_part),
            FocusKey::PageDown => (
                current_index.saturating_add(page).min(last_index),
                current_part,
            ),
            FocusKey::Home => (0, RowFocusPart::Row),
            FocusKey::End => (last_index, current_part),
        };

        let next_path = window.row_at(next_index).map_or_else(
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

        let viewport_end = self.first_visible.saturating_add(page);
        if next_index < self.first_visible {
            self.first_visible = next_index;
            Some(next_index)
        } else if next_index >= viewport_end {
            self.first_visible = next_index.saturating_sub(page.saturating_sub(1));
            Some(self.first_visible)
        } else {
            None
        }
    }

    pub fn set_focus_by_path(&mut self, path: &str, part: RowFocusPart) -> bool {
        let Some(window) = self.window.as_ref() else {
            return false;
        };
        let Some(index) = window.index_of_path(path) else {
            return false;
        };
        self.focus = Some(FocusTarget {
            path: path.to_owned(),
            fallback_index: index,
            part,
        });
        true
    }

    #[must_use]
    pub fn focused_row(&self) -> Option<(&Row, RowFocusPart)> {
        let window = self.window.as_ref()?;
        let target = self.focus.as_ref()?;
        let row = window
            .index_of_path(&target.path)
            .and_then(|idx| window.row_at(idx))
            .or_else(|| window.row_at(target.fallback_index))?;
        Some((row, target.part))
    }

    #[must_use]
    pub fn focused_activate_action(&self) -> Option<SessionAction> {
        let (row, part) = self.focused_row()?;
        Some(match part {
            RowFocusPart::Row => row.activate(),
            RowFocusPart::Toggle => row.toggle(),
        })
    }

    #[must_use]
    pub fn focused_toggle_action(&self) -> Option<SessionAction> {
        let (row, _) = self.focused_row()?;
        Some(row.toggle())
    }

    #[must_use]
    pub fn semantics(&self, config: LayoutConfig) -> Option<FolderSemantics> {
        let window = self.window.as_ref()?;
        Some(FolderSemantics::from_window(
            window,
            config,
            self.first_visible,
            self.focus.as_ref(),
        ))
    }
}
