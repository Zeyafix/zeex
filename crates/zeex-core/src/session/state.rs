use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::contracts::{SessionId, TabId, ZeexError};
use crate::fs::{PathProtection, VolumeId, VolumeRegistry};
use crate::session::types::{
    BreadcrumbSegment, ClientKind, ClosedTabRecord, SelectionState, SessionClipboard, SessionEvent,
    TabActiveView, TabSnapshot,
};
use crate::session::{MAX_CLOSED_TABS, MAX_QUEUED_EVENTS};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PersistedTabState {
    pub(crate) tab_id: TabId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) volume_id: Option<VolumeId>,
    pub(crate) current_path: String,
    pub(crate) selected_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "TabActiveView::is_folder")]
    pub(crate) active_view: TabActiveView,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PersistedClientSession {
    pub(crate) session_id: SessionId,
    pub(crate) client_kind: ClientKind,
    pub(crate) active_tab_id: TabId,
    pub(crate) tabs: Vec<PersistedTabState>,
    pub(crate) closed_tabs: Vec<ClosedTabRecord>,
    pub(crate) clipboard: Option<SessionClipboard>,
    pub(crate) events: Vec<SessionEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PersistedSessionManagerState {
    pub(crate) sessions: BTreeMap<String, PersistedClientSession>,
    pub(crate) next_tab_sequence: u64,
    pub(crate) next_event_sequence: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct TabState {
    pub(crate) tab_id: TabId,
    pub(crate) volume_id: VolumeId,
    pub(crate) current_path: String,
    pub(crate) selected_paths: BTreeSet<String>,
    pub(crate) active_view: TabActiveView,
}

impl TabState {
    pub(crate) fn new(tab_id: TabId, volume_id: VolumeId, current_path: String) -> Self {
        Self {
            tab_id,
            volume_id,
            current_path,
            selected_paths: BTreeSet::new(),
            active_view: TabActiveView::Folder,
        }
    }

    pub(crate) fn selection_state(&self) -> SelectionState {
        SelectionState {
            selected_paths: self.selected_paths.iter().cloned().collect(),
        }
    }

    pub(crate) fn snapshot(&self, volumes: &VolumeRegistry) -> TabSnapshot {
        let root = volumes
            .require_root(&self.volume_id)
            .unwrap_or_else(|_| volumes.primary_root());
        let protection = root.path_protection(&self.current_path);
        TabSnapshot {
            tab_id: self.tab_id.clone(),
            volume_id: self.volume_id.clone(),
            volume_label: volumes.label_for(&self.volume_id),
            current_path: self.current_path.clone(),
            breadcrumbs: build_breadcrumbs(&self.current_path),
            selection: self.selection_state(),
            readonly: protection != PathProtection::None,
            protection,
            active_view: self.active_view.clone(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct ClientSession {
    pub(crate) session_id: SessionId,
    pub(crate) client_kind: ClientKind,
    pub(crate) active_tab_id: TabId,
    pub(crate) tabs: Vec<TabState>,
    pub(crate) closed_tabs: VecDeque<ClosedTabRecord>,
    pub(crate) clipboard: Option<SessionClipboard>,
    pub(crate) events: VecDeque<SessionEvent>,
    pub(crate) event_cursor: u64,
}

impl ClientSession {
    pub(crate) fn new(
        session_id: SessionId,
        client_kind: ClientKind,
        initial_tab: TabState,
    ) -> Self {
        let active_tab_id = initial_tab.tab_id.clone();
        Self {
            session_id,
            client_kind,
            active_tab_id,
            tabs: vec![initial_tab],
            closed_tabs: VecDeque::new(),
            clipboard: None,
            events: VecDeque::new(),
            event_cursor: 0,
        }
    }

    pub(crate) fn active_tab(&self) -> Result<&TabState, ZeexError> {
        self.tabs
            .iter()
            .find(|tab| tab.tab_id == self.active_tab_id)
            .ok_or_else(|| ZeexError::Internal {
                detail: format!(
                    "active tab {} missing in session {}",
                    self.active_tab_id, self.session_id
                ),
            })
    }

    pub(crate) fn active_tab_mut(&mut self) -> Result<&mut TabState, ZeexError> {
        let active_id = self.active_tab_id.clone();
        let session_id = self.session_id.clone();
        self.tabs
            .iter_mut()
            .find(|tab| tab.tab_id == active_id)
            .ok_or_else(|| ZeexError::Internal {
                detail: format!("active tab {active_id} missing in session {session_id}"),
            })
    }

    pub(crate) fn active_tab_index(&self) -> Result<usize, ZeexError> {
        self.tabs
            .iter()
            .position(|tab| tab.tab_id == self.active_tab_id)
            .ok_or_else(|| ZeexError::Internal {
                detail: format!(
                    "active tab {} missing in session {}",
                    self.active_tab_id, self.session_id
                ),
            })
    }

    pub(crate) fn record_closed_tab(&mut self, record: ClosedTabRecord) {
        while self.closed_tabs.len() >= MAX_CLOSED_TABS {
            let _ = self.closed_tabs.pop_front();
        }
        self.closed_tabs.push_back(record);
    }

    pub(crate) fn push_event(&mut self, event: SessionEvent) {
        while self.events.len() >= MAX_QUEUED_EVENTS {
            let _ = self.events.pop_front();
        }
        self.events.push_back(event);
        self.event_cursor = self.event_cursor.saturating_add(1);
    }
}

pub(crate) fn build_breadcrumbs(relative_dir: &str) -> Vec<BreadcrumbSegment> {
    let mut segments = vec![BreadcrumbSegment {
        name: String::from("/"),
        relative_path: String::new(),
    }];
    if relative_dir.is_empty() {
        return segments;
    }

    let mut progressive = String::new();
    for part in relative_dir.split('/') {
        if !progressive.is_empty() {
            progressive.push('/');
        }
        progressive.push_str(part);
        segments.push(BreadcrumbSegment {
            name: part.to_owned(),
            relative_path: progressive.clone(),
        });
    }
    segments
}

pub(crate) fn join_relative_path(parent_dir: &str, entry_name: &str) -> String {
    if parent_dir.is_empty() {
        entry_name.to_owned()
    } else {
        format!("{parent_dir}/{entry_name}")
    }
}

pub(crate) fn parent_of_relative_path(relative_path: &str) -> String {
    match relative_path.rsplit_once('/') {
        Some((parent, _)) => parent.to_owned(),
        None => String::new(),
    }
}

pub(crate) fn collect_parent_directories(paths: &[String]) -> Vec<String> {
    let mut parents = BTreeSet::new();
    for path in paths {
        parents.insert(parent_of_relative_path(path));
    }
    parents.into_iter().collect()
}
