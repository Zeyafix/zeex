use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::mem;

use crate::contracts::{ConflictResolution, ContextAction, SessionId, TabId, ZeexError};
use crate::fs::listing::DirectoryCache;
use crate::fs::path::parse_non_root_segments;
use crate::fs::{StorageEntryMetadata, StorageRoot, validate_entry_name};
use crate::session::actions::compute_context_actions;
use crate::session::state::{
    ClientSession, PersistedClientSession, PersistedSessionManagerState, PersistedTabState,
    TabState, build_breadcrumbs, collect_parent_directories, join_relative_path,
    parent_of_relative_path,
};
use crate::session::types::{
    BackActionOutcome, ClientKind, ClipboardMode, ClosedTabRecord, FsChangeEvent, FsChangeKind,
    NavigateUpOutcome, SelectionState, SessionClipboard, SessionContextActions, SessionEvent,
    SessionSnapshot, TabSnapshot,
};
use crate::session::{MAX_CLOSED_TABS, MAX_QUEUED_EVENTS};
use crate::trash::{
    BatchTransferOutcome, ConflictActionInput, RestoreOutcome, TransferEntryOutcome, TransferItem,
    TrashItemId, TrashItemMetadata, TrashReason,
};

fn validate_session_id(session_id: &SessionId) -> Result<(), ZeexError> {
    let _ = SessionId::new(session_id.as_str())?;
    Ok(())
}

fn validate_tab_id(tab_id: &TabId) -> Result<(), ZeexError> {
    let _ = TabId::new(tab_id.as_str())?;
    Ok(())
}

fn validate_existing_directory(
    root: &StorageRoot,
    relative_dir: &str,
) -> Result<String, ZeexError> {
    root.validate_existing_directory(relative_dir)
}

fn is_existing_directory(root: &StorageRoot, relative_dir: &str) -> bool {
    root.validate_existing_directory(relative_dir).is_ok()
}

fn heal_directory_path(root: &StorageRoot, relative_dir: &str) -> String {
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

fn validate_existing_child_entry(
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

fn is_existing_child_entry(root: &StorageRoot, parent_dir: &str, relative_path: &str) -> bool {
    validate_existing_child_entry(root, parent_dir, relative_path).is_ok()
}

fn collect_transfer_mutation_paths(entries: &[TransferEntryOutcome]) -> (Vec<String>, Vec<String>) {
    let mut affected_paths = Vec::new();
    let mut parent_dirs = BTreeSet::new();

    for entry in entries {
        match entry {
            TransferEntryOutcome::Copied { report, .. } => {
                parent_dirs.insert(parent_of_relative_path(&report.destination_relative_path));
                affected_paths.push(report.destination_relative_path.clone());
            }
            TransferEntryOutcome::Moved { report, .. } => {
                parent_dirs.insert(parent_of_relative_path(&report.source_relative_path));
                parent_dirs.insert(parent_of_relative_path(&report.destination_relative_path));
                affected_paths.push(report.source_relative_path.clone());
                affected_paths.push(report.destination_relative_path.clone());
            }
            TransferEntryOutcome::Skipped { .. } => {}
        }
    }

    (affected_paths, parent_dirs.into_iter().collect())
}

fn missing_ancestor_parents_for_restore(
    root: &StorageRoot,
    original_relative_path: &str,
) -> Vec<String> {
    let mut extra_parents = Vec::new();
    let parent_part = parent_of_relative_path(original_relative_path);
    if parent_part.is_empty() {
        return extra_parents;
    }

    let mut progressive = String::new();
    for segment in parent_part.split('/') {
        let parent_of_segment = progressive.clone();
        if !progressive.is_empty() {
            progressive.push('/');
        }
        progressive.push_str(segment);
        if !is_existing_directory(root, &progressive) {
            extra_parents.push(parent_of_segment);
        }
    }
    extra_parents
}

#[derive(Debug)]
pub(crate) struct ValidatedSessionManagerState {
    sessions: BTreeMap<String, ClientSession>,
    next_tab_sequence: u64,
    next_event_sequence: u64,
}

impl ValidatedSessionManagerState {
    pub(crate) fn contains_session(&self, session_id: &SessionId) -> bool {
        self.sessions.contains_key(session_id.as_str())
    }
}

fn parse_tab_sequence(tab_id: &TabId) -> Option<u64> {
    tab_id.as_str().strip_prefix("tab-")?.parse::<u64>().ok()
}

fn validate_persisted_tabs(
    root: &StorageRoot,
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
        let validated_dir = root.resolve(&tab.current_path)?;
        let mut selected_paths = BTreeSet::new();
        for selected in tab.selected_paths {
            let validated_selected = root.resolve_non_root(&selected)?;
            selected_paths.insert(validated_selected.relative_path().to_owned());
        }
        tabs.push(TabState {
            tab_id: tab.tab_id,
            current_path: validated_dir.relative_path().to_owned(),
            selected_paths,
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
    root: &StorageRoot,
    session_id: &SessionId,
    clipboard: Option<SessionClipboard>,
) -> Result<Option<SessionClipboard>, ZeexError> {
    let Some(clip) = clipboard else {
        return Ok(None);
    };
    if clip.entries.is_empty() {
        return Err(ZeexError::Internal {
            detail: format!("persisted session {session_id} has an empty clipboard"),
        });
    }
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
        entries: validated_entries,
    }))
}

fn validate_persisted_session(
    root: &StorageRoot,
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
        root,
        &persisted.session_id,
        &persisted.active_tab_id,
        persisted.tabs,
        max_tab_sequence,
    )?;

    let mut closed_tabs = VecDeque::new();
    for record in persisted.closed_tabs {
        validate_tab_id(&record.previous_tab_id)?;
        if let Some(seq) = parse_tab_sequence(&record.previous_tab_id) {
            *max_tab_sequence = (*max_tab_sequence).max(seq);
        }
        let validated_path = root.resolve(&record.relative_path)?;
        while closed_tabs.len() >= MAX_CLOSED_TABS {
            let _ = closed_tabs.pop_front();
        }
        closed_tabs.push_back(ClosedTabRecord {
            previous_tab_id: record.previous_tab_id,
            relative_path: validated_path.relative_path().to_owned(),
        });
    }

    let clipboard = validate_persisted_clipboard(root, &persisted.session_id, persisted.clipboard)?;

    let mut events = VecDeque::new();
    for event in persisted.events {
        match &event {
            SessionEvent::FsChanged(change) => {
                validate_session_id(&change.origin_session_id)?;
                *max_event_sequence = (*max_event_sequence).max(change.sequence);
            }
            SessionEvent::TabPathHealed { tab_id, .. } => {
                validate_tab_id(tab_id)?;
            }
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

#[derive(Debug, PartialEq, Eq)]
pub enum EventRead<'a> {
    Current,
    Next {
        cursor: u64,
        event: &'a SessionEvent,
    },
    ResyncRequired {
        cursor: u64,
    },
}

#[derive(Debug)]
pub struct SessionManager {
    listings: DirectoryCache,
    root: StorageRoot,
    sessions: BTreeMap<String, ClientSession>,
    next_tab_sequence: u64,
    next_event_sequence: u64,
}

impl SessionManager {
    #[must_use]
    pub fn new(root: StorageRoot) -> Self {
        Self {
            root,
            sessions: BTreeMap::new(),
            listings: DirectoryCache::default(),
            next_tab_sequence: 0,
            next_event_sequence: 0,
        }
    }

    #[must_use]
    pub fn root(&self) -> &StorageRoot {
        &self.root
    }

    pub fn create_session(
        &mut self,
        session_id: SessionId,
        client_kind: ClientKind,
    ) -> Result<SessionSnapshot, ZeexError> {
        validate_session_id(&session_id)?;
        let session_key = session_id.as_str().to_owned();
        if self.sessions.contains_key(&session_key) {
            return Err(ZeexError::AlreadyExists { path: session_key });
        }
        let root_dir = validate_existing_directory(&self.root, "")?;
        let initial_tab_id = self.allocate_tab_id()?;
        let initial_tab = TabState::new(initial_tab_id, root_dir);
        let session = ClientSession::new(session_id, client_kind, initial_tab);
        let snapshot = self.build_session_snapshot(&session)?;
        self.sessions.insert(session_key, session);
        Ok(snapshot)
    }

    pub fn ensure_session(
        &mut self,
        session_id: &SessionId,
        client_kind: ClientKind,
    ) -> Result<(), ZeexError> {
        validate_session_id(session_id)?;
        if self.sessions.contains_key(session_id.as_str()) {
            return Ok(());
        }
        let _ = self.create_session(session_id.clone(), client_kind)?;
        Ok(())
    }

    pub fn destroy_session(&mut self, session_id: &SessionId) -> Result<(), ZeexError> {
        validate_session_id(session_id)?;
        self.listings.forget(session_id, None);
        if self.sessions.remove(session_id.as_str()).is_none() {
            return Err(ZeexError::NotFound {
                path: session_id.as_str().to_owned(),
            });
        }
        Ok(())
    }

    #[must_use]
    pub fn list_session_ids(&self) -> Vec<SessionId> {
        self.sessions
            .values()
            .map(|session| session.session_id.clone())
            .collect()
    }

    #[must_use]
    pub fn list_session_ids_by_kind(&self, client_kind: ClientKind) -> Vec<SessionId> {
        self.sessions
            .values()
            .filter(|session| session.client_kind == client_kind)
            .map(|session| session.session_id.clone())
            .collect()
    }

    pub fn client_kind(&self, session_id: &SessionId) -> Result<ClientKind, ZeexError> {
        Ok(self.session(session_id)?.client_kind)
    }

    pub fn session_snapshot(&self, session_id: &SessionId) -> Result<SessionSnapshot, ZeexError> {
        let session = self.session(session_id)?;
        self.build_session_snapshot(session)
    }

    pub fn context_actions(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionContextActions, ZeexError> {
        let session = self.session(session_id)?;
        let active_tab = session.active_tab()?;
        Ok(compute_context_actions(&self.root, session, active_tab))
    }

    pub fn list_active_tab_entries(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<StorageEntryMetadata>, ZeexError> {
        let session = self.session(session_id)?;
        let active_tab = session.active_tab()?;
        self.root.list_directory(&active_tab.current_path)
    }

    pub fn open_tab(
        &mut self,
        session_id: &SessionId,
        relative_dir: &str,
    ) -> Result<TabSnapshot, ZeexError> {
        let _ = self.session(session_id)?;
        let validated_dir = validate_existing_directory(&self.root, relative_dir)?;
        let tab_id = self.allocate_tab_id()?;
        let tab = TabState::new(tab_id.clone(), validated_dir);
        let snapshot = tab.snapshot(&self.root);
        let session = self.session_mut(session_id)?;
        session.tabs.push(tab);
        session.active_tab_id = tab_id;
        Ok(snapshot)
    }

    pub fn switch_tab(
        &mut self,
        session_id: &SessionId,
        tab_id: &TabId,
    ) -> Result<TabSnapshot, ZeexError> {
        validate_tab_id(tab_id)?;
        let root = self.root.clone();
        let session = self.session_mut(session_id)?;
        let target = session
            .tabs
            .iter()
            .find(|tab| tab.tab_id == *tab_id)
            .ok_or_else(|| ZeexError::NotFound {
                path: tab_id.as_str().to_owned(),
            })?;
        let snapshot = target.snapshot(&root);
        session.active_tab_id = tab_id.clone();
        Ok(snapshot)
    }

    pub fn switch_next_tab(&mut self, session_id: &SessionId) -> Result<TabSnapshot, ZeexError> {
        let root = self.root.clone();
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
        let snapshot = next_tab.snapshot(&root);
        session.active_tab_id = next_id;
        Ok(snapshot)
    }

    pub fn switch_previous_tab(
        &mut self,
        session_id: &SessionId,
    ) -> Result<TabSnapshot, ZeexError> {
        let root = self.root.clone();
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
        let snapshot = previous_tab.snapshot(&root);
        session.active_tab_id = previous_id;
        Ok(snapshot)
    }

    pub fn navigate_to(
        &mut self,
        session_id: &SessionId,
        relative_dir: &str,
    ) -> Result<TabSnapshot, ZeexError> {
        let _ = self.session(session_id)?;
        let validated_dir = validate_existing_directory(&self.root, relative_dir)?;
        let tab_id = self.session(session_id)?.active_tab_id.clone();
        self.listings.forget(session_id, Some(&tab_id));
        let root = self.root.clone();
        let session = self.session_mut(session_id)?;
        let active_tab = session.active_tab_mut()?;
        active_tab.current_path = validated_dir;
        active_tab.selected_paths.clear();
        Ok(active_tab.snapshot(&root))
    }

    pub fn navigate_up(&mut self, session_id: &SessionId) -> Result<NavigateUpOutcome, ZeexError> {
        let current_path = self.session(session_id)?.active_tab()?.current_path.clone();
        if current_path.is_empty() {
            return Ok(NavigateUpOutcome::AtRoot);
        }
        let immediate_parent = parent_of_relative_path(&current_path);
        let target_dir = heal_directory_path(&self.root, &immediate_parent);
        let validated_dir = validate_existing_directory(&self.root, &target_dir)?;
        let tab_id = self.session(session_id)?.active_tab_id.clone();
        self.listings.forget(session_id, Some(&tab_id));
        let session = self.session_mut(session_id)?;
        let active_tab = session.active_tab_mut()?;
        active_tab.current_path.clone_from(&validated_dir);
        active_tab.selected_paths.clear();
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

        let session = self.session_mut(session_id)?;
        let removed = session.tabs.remove(tab_index);
        let closed_was_active = session.active_tab_id == removed.tab_id;
        session.record_closed_tab(ClosedTabRecord {
            previous_tab_id: removed.tab_id,
            relative_path: removed.current_path,
        });

        if let Some(fresh_id) = replacement_tab_id {
            session
                .tabs
                .push(TabState::new(fresh_id.clone(), String::new()));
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

        let healed_dir = heal_directory_path(&self.root, &record.relative_path);
        let validated_dir = validate_existing_directory(&self.root, &healed_dir)?;
        let new_tab_id = self.allocate_tab_id()?;
        let new_tab = TabState::new(new_tab_id.clone(), validated_dir.clone());
        let snapshot = new_tab.snapshot(&self.root);

        let session = self.session_mut(session_id)?;
        session.tabs.push(new_tab);
        session.active_tab_id = new_tab_id.clone();

        if validated_dir != record.relative_path {
            session.push_event(SessionEvent::TabPathHealed {
                tab_id: new_tab_id,
                previous_path: record.relative_path,
                current_path: validated_dir,
            });
        }

        Ok(snapshot)
    }

    pub fn toggle_selection(
        &mut self,
        session_id: &SessionId,
        relative_path: &str,
    ) -> Result<SelectionState, ZeexError> {
        let validated = self.root.resolve_non_root(relative_path)?;
        let normalized = validated.relative_path().to_owned();
        let current_dir = self.session(session_id)?.active_tab()?.current_path.clone();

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
            let _ = validate_existing_child_entry(&self.root, &current_dir, &normalized)?;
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
        let current_dir = self.session(session_id)?.active_tab()?.current_path.clone();
        let validated = validate_existing_child_entry(&self.root, &current_dir, relative_path)?;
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
        let current_dir = self.session(session_id)?.active_tab()?.current_path.clone();
        let mut validated_set = BTreeSet::new();
        for candidate in relative_paths {
            let validated =
                validate_existing_child_entry(&self.root, &current_dir, candidate.as_ref())?;
            validated_set.insert(validated);
        }
        let active_tab = self.session_mut(session_id)?.active_tab_mut()?;
        active_tab.selected_paths = validated_set;
        Ok(active_tab.selection_state())
    }

    pub fn select_all(&mut self, session_id: &SessionId) -> Result<SelectionState, ZeexError> {
        let current_dir = self.session(session_id)?.active_tab()?.current_path.clone();
        let selected_set = self.root.directory_paths(&current_dir)?;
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

    pub fn set_clipboard(
        &mut self,
        session_id: &SessionId,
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

        let mut validated_entries = Vec::with_capacity(paths.len());
        let mut seen = BTreeSet::new();
        for raw_path in paths {
            let validated = self.root.resolve_non_root(raw_path)?;
            let _ = self.root.entry_metadata(validated.relative_path())?;
            if mode == ClipboardMode::Cut {
                let segments = parse_non_root_segments(validated.relative_path())?;
                self.root.ensure_writable_existing_entry(
                    &segments,
                    validated.relative_path(),
                    "cut",
                )?;
            }
            let normalized = validated.relative_path().to_owned();
            if seen.insert(normalized.clone()) {
                validated_entries.push(normalized);
            }
        }

        let clipboard = SessionClipboard {
            mode,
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

    #[must_use]
    pub const fn directory_listing_stats(&self) -> crate::DirectoryListingStats {
        self.listings.stats
    }

    pub fn begin_directory_read(
        &mut self,
        session_id: SessionId,
        tab_id: TabId,
        path: String,
        range: crate::DirectoryRange,
    ) -> Result<crate::DirectoryRead, ZeexError> {
        validate_tab_id(&tab_id)?;
        let tab = self
            .session(&session_id)?
            .tabs
            .iter()
            .find(|tab| tab.tab_id == tab_id)
            .ok_or_else(|| ZeexError::NotFound {
                path: tab_id.as_str().to_owned(),
            })?;
        if tab.current_path != path {
            return Err(ZeexError::StaleDirectory { path });
        }
        self.listings
            .begin(&self.root, session_id, tab_id, path, range)
    }

    pub fn finish_directory_read(
        &mut self,
        result: crate::DirectoryReadResult,
    ) -> Result<crate::CoreEvent, ZeexError> {
        self.listings.finish(result)
    }

    pub(crate) fn verify_tab_in_session(
        &self,
        session_id: &SessionId,
        tab_id: &TabId,
    ) -> Result<(), ZeexError> {
        validate_tab_id(tab_id)?;
        let session = self.session(session_id)?;
        if session.tabs.iter().any(|tab| tab.tab_id == *tab_id) {
            Ok(())
        } else {
            Err(ZeexError::NotFound {
                path: tab_id.as_str().to_owned(),
            })
        }
    }

    pub(crate) fn publish_fs_change(
        &mut self,
        origin_session_id: &SessionId,
        kind: FsChangeKind,
        affected_paths: Vec<String>,
        parent_directories: Vec<String>,
    ) {
        if affected_paths.is_empty() {
            return;
        }
        self.broadcast_fs_change(origin_session_id, kind, affected_paths, parent_directories);
        self.reconcile_all_sessions();
    }

    pub(crate) fn export_persisted_state(&self) -> PersistedSessionManagerState {
        let sessions = self
            .sessions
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
                            current_path: tab.current_path.clone(),
                            selected_paths: tab.selected_paths.iter().cloned().collect(),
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
            sessions,
            next_tab_sequence: self.next_tab_sequence,
            next_event_sequence: self.next_event_sequence,
        }
    }

    pub(crate) fn validate_persisted_state(
        &self,
        state: PersistedSessionManagerState,
    ) -> Result<ValidatedSessionManagerState, ZeexError> {
        let mut max_tab_sequence = state.next_tab_sequence;
        let mut max_event_sequence = state.next_event_sequence;
        let mut restored_sessions = BTreeMap::new();

        for (key, persisted_session) in state.sessions {
            let validated_session = validate_persisted_session(
                &self.root,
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

    pub(crate) fn apply_validated_state(&mut self, state: ValidatedSessionManagerState) {
        self.listings = DirectoryCache::default();
        self.sessions = state.sessions;
        self.next_tab_sequence = state.next_tab_sequence;
        self.next_event_sequence = state.next_event_sequence;
        self.reconcile_all_sessions();
    }

    pub fn paste_into_active_tab(
        &mut self,
        session_id: &SessionId,
        conflict_input: ConflictActionInput,
    ) -> Result<BatchTransferOutcome, ZeexError> {
        let (dest_dir, clipboard) = {
            let session = self.session(session_id)?;
            let active_tab = session.active_tab()?;
            let clipboard = session
                .clipboard
                .clone()
                .filter(|clip| !clip.is_empty())
                .ok_or_else(|| ZeexError::NotFound {
                    path: String::from("clipboard"),
                })?;
            (active_tab.current_path.clone(), clipboard)
        };

        let validated_dest_dir = validate_existing_directory(&self.root, &dest_dir)?;
        let mut items = Vec::with_capacity(clipboard.entries.len());
        for source_path in &clipboard.entries {
            let validated_source = self.root.resolve_non_root(source_path)?;
            let entry_name =
                validated_source
                    .file_name()
                    .ok_or_else(|| ZeexError::InvalidPath {
                        path: source_path.clone(),
                        reason: String::from("clipboard entry does not have an entry name"),
                    })?;
            let destination_relative = join_relative_path(&validated_dest_dir, entry_name);
            items.push(TransferItem::new(
                validated_source.relative_path().to_owned(),
                destination_relative,
            ));
        }

        let outcome = match clipboard.mode {
            ClipboardMode::Copy => self
                .root
                .copy_entries_with_conflicts(&items, conflict_input)?,
            ClipboardMode::Cut => self
                .root
                .move_entries_with_conflicts(&items, conflict_input)?,
        };

        let completed_entries = match &outcome {
            BatchTransferOutcome::Completed(report) => {
                if clipboard.mode == ClipboardMode::Cut {
                    self.session_mut(session_id)?.clipboard = None;
                }
                report.entries.as_slice()
            }
            BatchTransferOutcome::PendingConflict {
                completed,
                remaining,
                ..
            } => {
                let remaining_sources: Vec<String> = remaining
                    .iter()
                    .map(|item| item.source_relative_path.clone())
                    .collect();
                self.session_mut(session_id)?.clipboard = if remaining_sources.is_empty() {
                    None
                } else {
                    Some(SessionClipboard {
                        mode: clipboard.mode,
                        entries: remaining_sources,
                    })
                };
                completed.as_slice()
            }
        };

        let (affected_paths, parent_directories) =
            collect_transfer_mutation_paths(completed_entries);
        if !affected_paths.is_empty() {
            let change_kind = match clipboard.mode {
                ClipboardMode::Copy => FsChangeKind::Copied,
                ClipboardMode::Cut => FsChangeKind::Moved,
            };
            self.broadcast_fs_change(session_id, change_kind, affected_paths, parent_directories);
            self.reconcile_all_sessions();
        }

        Ok(outcome)
    }

    pub fn create_file_in_active_tab(
        &mut self,
        session_id: &SessionId,
        name: &str,
    ) -> Result<StorageEntryMetadata, ZeexError> {
        validate_entry_name(name)?;
        let current_dir = self.session(session_id)?.active_tab()?.current_path.clone();
        let target_relative = join_relative_path(&current_dir, name);
        let metadata = self.root.create_file(&target_relative)?;
        let affected_paths = vec![metadata.relative_path.clone()];
        let parent_directories = collect_parent_directories(&affected_paths);
        self.broadcast_fs_change(
            session_id,
            FsChangeKind::Created,
            affected_paths,
            parent_directories,
        );
        Ok(metadata)
    }

    pub fn create_directory_in_active_tab(
        &mut self,
        session_id: &SessionId,
        name: &str,
    ) -> Result<StorageEntryMetadata, ZeexError> {
        validate_entry_name(name)?;
        let current_dir = self.session(session_id)?.active_tab()?.current_path.clone();
        let target_relative = join_relative_path(&current_dir, name);
        let metadata = self.root.create_directory(&target_relative)?;
        let affected_paths = vec![metadata.relative_path.clone()];
        let parent_directories = collect_parent_directories(&affected_paths);
        self.broadcast_fs_change(
            session_id,
            FsChangeKind::Created,
            affected_paths,
            parent_directories,
        );
        Ok(metadata)
    }

    pub fn rename_selected_in_active_tab(
        &mut self,
        session_id: &SessionId,
        new_name: &str,
    ) -> Result<StorageEntryMetadata, ZeexError> {
        let (current_dir, from_relative) = {
            let active_tab = self.session(session_id)?.active_tab()?;
            if active_tab.selected_paths.len() != 1 {
                return Err(ZeexError::UnsupportedAction {
                    action: ContextAction::Rename,
                });
            }
            let selected = active_tab.selected_paths.iter().next().cloned().ok_or(
                ZeexError::UnsupportedAction {
                    action: ContextAction::Rename,
                },
            )?;
            (active_tab.current_path.clone(), selected)
        };

        validate_entry_name(new_name)?;
        let to_relative = join_relative_path(&current_dir, new_name);
        let metadata = self.root.rename_entry(&from_relative, &to_relative)?;

        let affected_paths = vec![from_relative, metadata.relative_path.clone()];
        let parent_directories = collect_parent_directories(&affected_paths);
        self.broadcast_fs_change(
            session_id,
            FsChangeKind::Renamed,
            affected_paths,
            parent_directories,
        );
        self.reconcile_all_sessions();
        Ok(metadata)
    }

    pub fn delete_selected_to_trash(
        &mut self,
        session_id: &SessionId,
    ) -> Result<Vec<TrashItemMetadata>, ZeexError> {
        let selected: Vec<String> = {
            let active_tab = self.session(session_id)?.active_tab()?;
            if active_tab.selected_paths.is_empty() {
                return Err(ZeexError::UnsupportedAction {
                    action: ContextAction::Delete,
                });
            }
            active_tab.selected_paths.iter().cloned().collect()
        };

        let selected_refs: Vec<&str> = selected.iter().map(String::as_str).collect();
        let trashed_items = self
            .root
            .move_many_to_trash(&selected_refs, TrashReason::Deleted)?;

        self.session_mut(session_id)?
            .active_tab_mut()?
            .selected_paths
            .clear();

        let affected_paths: Vec<String> = trashed_items
            .iter()
            .map(|item| item.original_relative_path.clone())
            .collect();
        let parent_directories = collect_parent_directories(&affected_paths);
        self.broadcast_fs_change(
            session_id,
            FsChangeKind::MovedToTrash,
            affected_paths,
            parent_directories,
        );
        self.reconcile_all_sessions();
        Ok(trashed_items)
    }

    pub fn restore_from_trash(
        &mut self,
        session_id: &SessionId,
        item_id: &TrashItemId,
        resolution: Option<ConflictResolution>,
    ) -> Result<RestoreOutcome, ZeexError> {
        let _ = self.session(session_id)?;
        let extra_parents = self.root.get_trash_item(item_id).map_or_else(
            |_| Vec::new(),
            |item| missing_ancestor_parents_for_restore(&self.root, &item.original_relative_path),
        );

        let outcome = self.root.restore_from_trash(item_id, resolution)?;
        if let RestoreOutcome::Restored {
            restored_relative_path,
            ..
        } = &outcome
        {
            let affected_paths = vec![restored_relative_path.clone()];
            let mut parent_dirs: BTreeSet<String> = collect_parent_directories(&affected_paths)
                .into_iter()
                .collect();
            for parent in extra_parents {
                parent_dirs.insert(parent);
            }
            self.broadcast_fs_change(
                session_id,
                FsChangeKind::RestoredFromTrash,
                affected_paths,
                parent_dirs.into_iter().collect(),
            );
            self.reconcile_all_sessions();
        }
        Ok(outcome)
    }

    pub fn event_after(
        &self,
        session_id: &SessionId,
        after: u64,
    ) -> Result<EventRead<'_>, ZeexError> {
        let session = self.session(session_id)?;
        let cursor = session.event_cursor;
        if cursor == after {
            return Ok(EventRead::Current);
        }
        let oldest = cursor - session.events.len() as u64;
        let event = after
            .checked_sub(oldest)
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| session.events.get(index));
        Ok(match event {
            Some(event) => EventRead::Next {
                cursor: after + 1,
                event,
            },
            None => EventRead::ResyncRequired { cursor },
        })
    }

    pub fn drain_events(&mut self, session_id: &SessionId) -> Result<Vec<SessionEvent>, ZeexError> {
        let session = self.session_mut(session_id)?;
        Ok(session.events.drain(..).collect())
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
        let (current_dir, selected): (String, Vec<String>) = {
            let active_tab = self.session(session_id)?.active_tab()?;
            if active_tab.selected_paths.is_empty() {
                return Err(ZeexError::UnsupportedAction { action });
            }
            (
                active_tab.current_path.clone(),
                active_tab.selected_paths.iter().cloned().collect(),
            )
        };

        let mut validated_entries = Vec::with_capacity(selected.len());
        for entry in &selected {
            let validated = validate_existing_child_entry(&self.root, &current_dir, entry)?;
            if mode == ClipboardMode::Cut {
                let segments = parse_non_root_segments(&validated)?;
                self.root
                    .ensure_writable_existing_entry(&segments, &validated, "cut")?;
            }
            validated_entries.push(validated);
        }

        let clipboard = SessionClipboard {
            mode,
            entries: validated_entries,
        };
        self.session_mut(session_id)?.clipboard = Some(clipboard.clone());
        Ok(clipboard)
    }

    fn session(&self, session_id: &SessionId) -> Result<&ClientSession, ZeexError> {
        validate_session_id(session_id)?;
        self.sessions
            .get(session_id.as_str())
            .ok_or_else(|| ZeexError::NotFound {
                path: session_id.as_str().to_owned(),
            })
    }

    fn session_mut(&mut self, session_id: &SessionId) -> Result<&mut ClientSession, ZeexError> {
        validate_session_id(session_id)?;
        self.sessions
            .get_mut(session_id.as_str())
            .ok_or_else(|| ZeexError::NotFound {
                path: session_id.as_str().to_owned(),
            })
    }

    fn allocate_tab_id(&mut self) -> Result<TabId, ZeexError> {
        self.next_tab_sequence = self.next_tab_sequence.saturating_add(1);
        TabId::new(format!("tab-{}", self.next_tab_sequence))
    }

    fn build_session_snapshot(
        &self,
        session: &ClientSession,
    ) -> Result<SessionSnapshot, ZeexError> {
        let active_tab = session.active_tab()?;
        let context_actions = compute_context_actions(&self.root, session, active_tab);
        Ok(SessionSnapshot {
            session_id: session.session_id.clone(),
            client_kind: session.client_kind,
            active_tab_id: session.active_tab_id.clone(),
            tabs: session
                .tabs
                .iter()
                .map(|tab| tab.snapshot(&self.root))
                .collect(),
            closed_tabs: session.closed_tabs.iter().cloned().collect(),
            clipboard: session.clipboard.clone(),
            context_actions,
            pending_events_count: u32::try_from(session.events.len()).map_err(|_| {
                ZeexError::Internal {
                    detail: String::from("session event count exceeds u32"),
                }
            })?,
        })
    }

    fn broadcast_fs_change(
        &mut self,
        origin_session_id: &SessionId,
        kind: FsChangeKind,
        affected_paths: Vec<String>,
        parent_directories: Vec<String>,
    ) {
        self.listings
            .invalidate(&affected_paths, &parent_directories);
        self.next_event_sequence = self.next_event_sequence.saturating_add(1);
        let event = FsChangeEvent {
            sequence: self.next_event_sequence,
            origin_session_id: origin_session_id.clone(),
            kind,
            affected_paths,
            parent_directories,
        };
        for session in self.sessions.values_mut() {
            if let (FsChangeKind::Renamed, [from, to]) =
                (event.kind, event.affected_paths.as_slice())
            {
                for tab in &mut session.tabs {
                    if tab.selected_paths.remove(from) {
                        tab.selected_paths.insert(to.clone());
                    }
                }
            }
            if matches!(
                event.kind,
                FsChangeKind::Copied | FsChangeKind::Moved | FsChangeKind::RestoredFromTrash
            ) {
                for tab in &mut session.tabs {
                    for path in &event.affected_paths {
                        tab.selected_paths.remove(path);
                    }
                }
            }
            session.push_event(SessionEvent::FsChanged(event.clone()));
        }
    }

    fn reconcile_all_sessions(&mut self) {
        let root = &self.root;
        for session in self.sessions.values_mut() {
            let mut healed_events = Vec::new();
            for tab in &mut session.tabs {
                let healed_path = heal_directory_path(root, &tab.current_path);
                if healed_path == tab.current_path {
                    let current_dir = tab.current_path.as_str();
                    tab.selected_paths
                        .retain(|path| is_existing_child_entry(root, current_dir, path));
                } else {
                    self.listings.forget(&session.session_id, Some(&tab.tab_id));
                    let previous_path = mem::replace(&mut tab.current_path, healed_path.clone());
                    tab.selected_paths.clear();
                    healed_events.push(SessionEvent::TabPathHealed {
                        tab_id: tab.tab_id.clone(),
                        previous_path,
                        current_path: healed_path,
                    });
                }
            }
            for event in healed_events {
                session.push_event(event);
            }
        }
    }
}
