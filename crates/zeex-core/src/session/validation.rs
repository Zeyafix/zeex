use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::contracts::{SessionId, TabId, ZeexError};
use crate::fs::path::parse_non_root_segments;
use crate::fs::{StorageRoot, VolumeId, VolumeRegistry};
use crate::session::state::{
    ClientSession, PersistedClientSession, PersistedSessionManagerState, PersistedTabState,
    TabState,
};
use crate::session::types::{ClosedTabRecord, SessionClipboard, SessionEvent, TabActiveView};
use crate::session::{MAX_CLOSED_TABS, MAX_QUEUED_EVENTS};

pub(super) fn validate_session_id(session_id: &SessionId) -> Result<(), ZeexError> {
    let _ = SessionId::new(session_id.as_str())?;
    Ok(())
}

pub(super) fn validate_tab_id(tab_id: &TabId) -> Result<(), ZeexError> {
    let _ = TabId::new(tab_id.as_str())?;
    Ok(())
}

fn validate_optional_volume_id(volume_id: Option<&VolumeId>) -> Result<(), ZeexError> {
    if let Some(id) = volume_id {
        VolumeId::validate_str(id.as_str())?;
    }
    Ok(())
}

fn validate_unmounted_relative_path(path: &str) -> Result<String, ZeexError> {
    if path.is_empty() {
        return Ok(String::new());
    }
    let segments = parse_non_root_segments(path)?;
    Ok(segments.join("/"))
}

pub(super) fn validate_existing_directory(
    root: &StorageRoot,
    relative_dir: &str,
) -> Result<String, ZeexError> {
    root.validate_existing_directory(relative_dir)
}

pub(super) fn is_existing_directory(root: &StorageRoot, relative_dir: &str) -> bool {
    root.validate_existing_directory(relative_dir).is_ok()
}

pub(super) fn heal_directory_path(root: &StorageRoot, relative_dir: &str) -> String {
    let mut candidate = relative_dir;
    loop {
        if is_existing_directory(root, candidate) {
            return candidate.to_owned();
        }
        if candidate.is_empty() {
            return String::new();
        }
        candidate = match candidate.rsplit_once('/') {
            Some((parent, _)) => parent,
            None => "",
        };
    }
}

pub(super) fn validate_existing_child_entry(
    root: &StorageRoot,
    parent_dir: &str,
    relative_path: &str,
) -> Result<String, ZeexError> {
    let validated = root.resolve_non_root(relative_path)?;
    if validated.parent_relative_path() != Some(parent_dir) {
        return Err(ZeexError::InvalidPath {
            path: validated.relative_path().to_owned(),
            reason: String::from("selected entry is not in the active tab directory"),
        });
    }
    let _ = root.entry_metadata(validated.relative_path())?;
    Ok(validated.relative_path().to_owned())
}

pub(super) fn is_existing_child_entry(
    root: &StorageRoot,
    parent_dir: &str,
    relative_path: &str,
) -> bool {
    validate_existing_child_entry(root, parent_dir, relative_path).is_ok()
}

#[derive(Debug)]
pub(crate) struct ValidatedSessionManagerState {
    pub(super) sessions: BTreeMap<String, ClientSession>,
    pub(super) next_tab_sequence: u64,
    pub(super) next_event_sequence: u64,
}

impl ValidatedSessionManagerState {
    pub(crate) fn contains_session(&self, session_id: &SessionId) -> bool {
        self.sessions.contains_key(session_id.as_str())
    }
}

fn parse_tab_sequence(tab_id: &TabId) -> Option<u64> {
    tab_id.as_str().strip_prefix("tab-")?.parse::<u64>().ok()
}

fn validate_persisted_tab_view(root: &StorageRoot, view: TabActiveView) -> TabActiveView {
    match view {
        TabActiveView::Folder => TabActiveView::Folder,
        TabActiveView::TextEditor {
            path,
            document_id,
            read_only,
            window_offset_bytes,
            is_dirty,
        } => {
            let Ok(validated) = root.resolve_non_root(&path) else {
                return TabActiveView::Folder;
            };
            if let Some(id) = &document_id
                && id.trim().is_empty()
            {
                return TabActiveView::Folder;
            }
            TabActiveView::TextEditor {
                path: validated.relative_path().to_owned(),
                document_id,
                read_only,
                window_offset_bytes,
                is_dirty,
            }
        }
        TabActiveView::ImageViewer { path } => {
            let Ok(validated) = root.resolve_non_root(&path) else {
                return TabActiveView::Folder;
            };
            TabActiveView::ImageViewer {
                path: validated.relative_path().to_owned(),
            }
        }
    }
}

fn validate_persisted_tabs(
    volumes: &VolumeRegistry,
    session_id: &SessionId,
    active_tab_id: &TabId,
    persisted_tabs: Vec<PersistedTabState>,
    max_tab_sequence: &mut u64,
) -> Result<Vec<TabState>, ZeexError> {
    if persisted_tabs.is_empty() {
        return Err(ZeexError::Internal {
            detail: format!("persisted session {session_id} has no open tabs"),
        });
    }

    let mut seen_tab_ids = BTreeSet::new();
    let mut tabs = Vec::with_capacity(persisted_tabs.len());
    for tab in persisted_tabs {
        validate_tab_id(&tab.tab_id)?;
        validate_optional_volume_id(tab.volume_id.as_ref())?;
        if !seen_tab_ids.insert(tab.tab_id.as_str().to_owned()) {
            return Err(ZeexError::Internal {
                detail: format!(
                    "persisted session {session_id} contains duplicate tab {}",
                    tab.tab_id
                ),
            });
        }
        if let Some(seq) = parse_tab_sequence(&tab.tab_id) {
            *max_tab_sequence = (*max_tab_sequence).max(seq);
        }
        let volume_id = volumes.resolve_volume_id(tab.volume_id.as_ref());
        let (current_path, selected_paths, active_view) =
            if let Ok(root) = volumes.require_root(&volume_id) {
                let validated_dir = root.resolve(&tab.current_path)?;
                let mut selected = BTreeSet::new();
                for item in tab.selected_paths {
                    let validated_selected = root.resolve_non_root(&item)?;
                    selected.insert(validated_selected.relative_path().to_owned());
                }
                let validated_view = validate_persisted_tab_view(root, tab.active_view);
                (
                    validated_dir.relative_path().to_owned(),
                    selected,
                    validated_view,
                )
            } else {
                let normalized = validate_unmounted_relative_path(&tab.current_path)?;
                (normalized, BTreeSet::new(), TabActiveView::Folder)
            };
        tabs.push(TabState {
            tab_id: tab.tab_id,
            volume_id,
            current_path,
            selected_paths,
            active_view,
        });
    }

    if !seen_tab_ids.contains(active_tab_id.as_str()) {
        return Err(ZeexError::Internal {
            detail: format!(
                "persisted session {session_id} active tab {active_tab_id} is not present"
            ),
        });
    }

    Ok(tabs)
}

fn validate_persisted_clipboard(
    volumes: &VolumeRegistry,
    session_id: &SessionId,
    clipboard: Option<SessionClipboard>,
) -> Result<Option<SessionClipboard>, ZeexError> {
    let Some(clip) = clipboard else {
        return Ok(None);
    };
    validate_optional_volume_id(clip.volume_id.as_ref())?;
    if clip.entries.is_empty() {
        return Err(ZeexError::Internal {
            detail: format!("persisted session {session_id} has an empty clipboard"),
        });
    }
    let volume_id = volumes.resolve_volume_id(clip.volume_id.as_ref());
    let Ok(root) = volumes.require_root(&volume_id) else {
        return Ok(None);
    };
    let mut validated_entries = Vec::with_capacity(clip.entries.len());
    let mut seen = BTreeSet::new();
    for entry in clip.entries {
        let validated = root.resolve_non_root(&entry)?;
        let normalized = validated.relative_path().to_owned();
        if seen.insert(normalized.clone()) {
            validated_entries.push(normalized);
        }
    }
    Ok(Some(SessionClipboard {
        mode: clip.mode,
        volume_id: volumes.persisted_volume_id(&volume_id),
        entries: validated_entries,
    }))
}

fn validate_persisted_session(
    volumes: &VolumeRegistry,
    key: &str,
    persisted: PersistedClientSession,
    max_tab_sequence: &mut u64,
    max_event_sequence: &mut u64,
) -> Result<ClientSession, ZeexError> {
    validate_session_id(&persisted.session_id)?;
    if key != persisted.session_id.as_str() {
        return Err(ZeexError::Internal {
            detail: format!(
                "persisted session key {key} does not match session id {}",
                persisted.session_id
            ),
        });
    }
    validate_tab_id(&persisted.active_tab_id)?;

    let tabs = validate_persisted_tabs(
        volumes,
        &persisted.session_id,
        &persisted.active_tab_id,
        persisted.tabs,
        max_tab_sequence,
    )?;

    let mut closed_tabs = VecDeque::new();
    for record in persisted.closed_tabs {
        validate_tab_id(&record.previous_tab_id)?;
        validate_optional_volume_id(record.volume_id.as_ref())?;
        if let Some(seq) = parse_tab_sequence(&record.previous_tab_id) {
            *max_tab_sequence = (*max_tab_sequence).max(seq);
        }
        let volume_id = volumes.resolve_volume_id(record.volume_id.as_ref());
        let relative_path = if let Ok(root) = volumes.require_root(&volume_id) {
            root.resolve(&record.relative_path)?
                .relative_path()
                .to_owned()
        } else {
            validate_unmounted_relative_path(&record.relative_path)?
        };
        while closed_tabs.len() >= MAX_CLOSED_TABS {
            let _ = closed_tabs.pop_front();
        }
        closed_tabs.push_back(ClosedTabRecord {
            previous_tab_id: record.previous_tab_id,
            volume_id: volumes.persisted_volume_id(&volume_id),
            relative_path,
        });
    }

    let clipboard =
        validate_persisted_clipboard(volumes, &persisted.session_id, persisted.clipboard)?;

    let mut events = VecDeque::new();
    for event in persisted.events {
        match &event {
            SessionEvent::FsChanged(change) => {
                validate_session_id(&change.origin_session_id)?;
                validate_optional_volume_id(change.volume_id.as_ref())?;
                *max_event_sequence = (*max_event_sequence).max(change.sequence);
            }
            SessionEvent::TabPathHealed {
                tab_id,
                previous_volume_id,
                current_volume_id,
                ..
            } => {
                validate_tab_id(tab_id)?;
                validate_optional_volume_id(previous_volume_id.as_ref())?;
                validate_optional_volume_id(current_volume_id.as_ref())?;
            }
            SessionEvent::VolumesChanged { .. } => {}
        }
        while events.len() >= MAX_QUEUED_EVENTS {
            let _ = events.pop_front();
        }
        events.push_back(event);
    }

    Ok(ClientSession {
        session_id: persisted.session_id,
        client_kind: persisted.client_kind,
        active_tab_id: persisted.active_tab_id,
        tabs,
        closed_tabs,
        clipboard,
        event_cursor: events.len() as u64,
        events,
    })
}

pub(super) fn export_persisted_sessions(
    volumes: &VolumeRegistry,
    sessions: &BTreeMap<String, ClientSession>,
    next_tab_sequence: u64,
    next_event_sequence: u64,
) -> PersistedSessionManagerState {
    let exported = sessions
        .iter()
        .map(|(key, session)| {
            let persisted = PersistedClientSession {
                session_id: session.session_id.clone(),
                client_kind: session.client_kind,
                active_tab_id: session.active_tab_id.clone(),
                tabs: session
                    .tabs
                    .iter()
                    .map(|tab| PersistedTabState {
                        tab_id: tab.tab_id.clone(),
                        volume_id: volumes.persisted_volume_id(&tab.volume_id),
                        current_path: tab.current_path.clone(),
                        selected_paths: tab.selected_paths.iter().cloned().collect(),
                        active_view: tab.active_view.clone(),
                    })
                    .collect(),
                closed_tabs: session.closed_tabs.iter().cloned().collect(),
                clipboard: session.clipboard.clone(),
                events: session.events.iter().cloned().collect(),
            };
            (key.clone(), persisted)
        })
        .collect();
    PersistedSessionManagerState {
        sessions: exported,
        next_tab_sequence,
        next_event_sequence,
    }
}

pub(super) fn validate_persisted_sessions(
    volumes: &VolumeRegistry,
    state: PersistedSessionManagerState,
) -> Result<ValidatedSessionManagerState, ZeexError> {
    let mut max_tab_sequence = state.next_tab_sequence;
    let mut max_event_sequence = state.next_event_sequence;
    let mut restored_sessions = BTreeMap::new();

    for (key, persisted_session) in state.sessions {
        let validated_session = validate_persisted_session(
            volumes,
            &key,
            persisted_session,
            &mut max_tab_sequence,
            &mut max_event_sequence,
        )?;
        restored_sessions.insert(key, validated_session);
    }

    Ok(ValidatedSessionManagerState {
        sessions: restored_sessions,
        next_tab_sequence: max_tab_sequence,
        next_event_sequence: max_event_sequence,
    })
}
