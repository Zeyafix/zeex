use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::mem;

use crate::contracts::{ConflictResolution, ContextAction, SessionId, TabId, ZeexError};
use crate::fs::cross_volume::{copy_entries_across_volumes, move_entries_across_volumes};
use crate::fs::listing::DirectoryCache;
use crate::fs::path::parse_non_root_segments;
use crate::fs::{
    MountedVolumeSpec, StorageEntryMetadata, StorageRoot, StorageVolumeInfo, VolumeId,
    VolumeRegistry, VolumeSyncDiff, validate_entry_name,
};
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

struct TransferMutationPaths {
    source_paths: Vec<String>,
    source_parents: Vec<String>,
    destination_paths: Vec<String>,
    destination_parents: Vec<String>,
}

fn collect_transfer_mutation_paths_by_side(
    entries: &[TransferEntryOutcome],
) -> TransferMutationPaths {
    let mut source_paths = Vec::new();
    let mut source_parents = BTreeSet::new();
    let mut dest_paths = Vec::new();
    let mut dest_parents = BTreeSet::new();

    for entry in entries {
        match entry {
            TransferEntryOutcome::Copied { report, .. } => {
                dest_parents.insert(parent_of_relative_path(&report.destination_relative_path));
                dest_paths.push(report.destination_relative_path.clone());
            }
            TransferEntryOutcome::Moved { report, .. } => {
                source_parents.insert(parent_of_relative_path(&report.source_relative_path));
                source_paths.push(report.source_relative_path.clone());
                dest_parents.insert(parent_of_relative_path(&report.destination_relative_path));
                dest_paths.push(report.destination_relative_path.clone());
            }
            TransferEntryOutcome::Skipped { .. } => {}
        }
    }

    TransferMutationPaths {
        source_paths,
        source_parents: source_parents.into_iter().collect(),
        destination_paths: dest_paths,
        destination_parents: dest_parents.into_iter().collect(),
    }
}

fn collect_transfer_mutation_paths(entries: &[TransferEntryOutcome]) -> (Vec<String>, Vec<String>) {
    let mutations = collect_transfer_mutation_paths_by_side(entries);
    let mut affected_paths =
        Vec::with_capacity(mutations.source_paths.len() + mutations.destination_paths.len());
    affected_paths.extend(mutations.source_paths);
    affected_paths.extend(mutations.destination_paths);
    let mut parents = BTreeSet::new();
    parents.extend(mutations.source_parents);
    parents.extend(mutations.destination_parents);
    (affected_paths, parents.into_iter().collect())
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
        let (current_path, selected_paths) = if let Ok(root) = volumes.require_root(&volume_id) {
            let validated_dir = root.resolve(&tab.current_path)?;
            let mut selected = BTreeSet::new();
            for item in tab.selected_paths {
                let validated_selected = root.resolve_non_root(&item)?;
                selected.insert(validated_selected.relative_path().to_owned());
            }
            (validated_dir.relative_path().to_owned(), selected)
        } else {
            let normalized = validate_unmounted_relative_path(&tab.current_path)?;
            (normalized, BTreeSet::new())
        };
        tabs.push(TabState {
            tab_id: tab.tab_id,
            volume_id,
            current_path,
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

fn stamp_trash_volume(mut item: TrashItemMetadata, volume_id: &VolumeId) -> TrashItemMetadata {
    item.volume_id = volume_id.clone();
    item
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
    volumes: VolumeRegistry,
    sessions: BTreeMap<String, ClientSession>,
    next_tab_sequence: u64,
    next_event_sequence: u64,
}

impl SessionManager {
    #[must_use]
    pub fn new(root: StorageRoot) -> Self {
        Self::with_volumes(VolumeRegistry::single_root(root))
    }

    #[must_use]
    pub fn with_volumes(volumes: VolumeRegistry) -> Self {
        Self {
            volumes,
            sessions: BTreeMap::new(),
            listings: DirectoryCache::default(),
            next_tab_sequence: 0,
            next_event_sequence: 0,
        }
    }

    #[must_use]
    pub const fn root(&self) -> &StorageRoot {
        self.volumes.primary_root()
    }

    #[must_use]
    pub const fn volumes(&self) -> &VolumeRegistry {
        &self.volumes
    }

    #[must_use]
    pub fn list_volumes(&self) -> Vec<StorageVolumeInfo> {
        self.volumes.list_infos()
    }

    pub fn root_for_volume(&self, volume_id: &VolumeId) -> Result<&StorageRoot, ZeexError> {
        self.volumes.require_root(volume_id)
    }

    pub fn active_volume_id(&self, session_id: &SessionId) -> Result<VolumeId, ZeexError> {
        Ok(self.session(session_id)?.active_tab()?.volume_id.clone())
    }

    pub fn active_root(&self, session_id: &SessionId) -> Result<&StorageRoot, ZeexError> {
        let volume_id = self.active_volume_id(session_id)?;
        self.volumes.require_root(&volume_id)
    }

    pub fn tab_volume_id(
        &self,
        session_id: &SessionId,
        tab_id: &TabId,
    ) -> Result<VolumeId, ZeexError> {
        validate_tab_id(tab_id)?;
        let tab = self
            .session(session_id)?
            .tabs
            .iter()
            .find(|tab| tab.tab_id == *tab_id)
            .ok_or_else(|| ZeexError::NotFound {
                path: tab_id.as_str().to_owned(),
            })?;
        Ok(tab.volume_id.clone())
    }

    pub fn tab_root(
        &self,
        session_id: &SessionId,
        tab_id: &TabId,
    ) -> Result<&StorageRoot, ZeexError> {
        let volume_id = self.tab_volume_id(session_id, tab_id)?;
        self.volumes.require_root(&volume_id)
    }

    pub fn sync_volumes(
        &mut self,
        specs: Vec<MountedVolumeSpec>,
    ) -> Result<VolumeSyncDiff, ZeexError> {
        let diff = self.volumes.sync_specs(specs)?;
        for removed_id in &diff.removed_ids {
            self.listings.forget_volume(removed_id);
        }
        if !diff.removed_ids.is_empty() {
            let primary_id = self.volumes.primary_id().clone();
            for session in self.sessions.values_mut() {
                let clear_clip = session.clipboard.as_ref().is_some_and(|clip| {
                    let clip_volume = clip.effective_volume_id(&primary_id);
                    !self.volumes.contains(&clip_volume)
                });
                if clear_clip {
                    session.clipboard = None;
                }
            }
        }
        self.reconcile_all_sessions();
        if diff.changed {
            let volumes = self.volumes.list_infos();
            for session in self.sessions.values_mut() {
                session.push_event(SessionEvent::VolumesChanged {
                    volumes: volumes.clone(),
                });
            }
        }
        Ok(diff)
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
        let primary_id = self.volumes.primary_id().clone();
        let root_dir = validate_existing_directory(self.volumes.primary_root(), "")?;
        let initial_tab_id = self.allocate_tab_id()?;
        let initial_tab = TabState::new(initial_tab_id, primary_id, root_dir);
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
        let root = self.volumes.require_root(&active_tab.volume_id)?;
        Ok(compute_context_actions(root, session, active_tab))
    }

    pub fn list_active_tab_entries(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<StorageEntryMetadata>, ZeexError> {
        let session = self.session(session_id)?;
        let active_tab = session.active_tab()?;
        let root = self.volumes.require_root(&active_tab.volume_id)?;
        root.list_directory(&active_tab.current_path)
    }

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
        let (volume_id, current_path) = {
            let tab = self
                .session(&session_id)?
                .tabs
                .iter()
                .find(|tab| tab.tab_id == tab_id)
                .ok_or_else(|| ZeexError::NotFound {
                    path: tab_id.as_str().to_owned(),
                })?;
            (tab.volume_id.clone(), tab.current_path.clone())
        };
        if current_path != path {
            return Err(ZeexError::StaleDirectory { path });
        }
        let root = self.volumes.require_root(&volume_id)?.clone();
        self.listings
            .begin(&root, volume_id, session_id, tab_id, path, range)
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
        let _ = self.tab_volume_id(session_id, tab_id)?;
        Ok(())
    }

    pub(crate) fn publish_fs_change_in_volume(
        &mut self,
        origin_session_id: &SessionId,
        volume_id: &VolumeId,
        kind: FsChangeKind,
        affected_paths: Vec<String>,
        parent_directories: Vec<String>,
    ) {
        if affected_paths.is_empty() {
            return;
        }
        self.broadcast_fs_change_in_volume(
            origin_session_id,
            volume_id,
            kind,
            affected_paths,
            parent_directories,
        );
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
                            volume_id: self.volumes.persisted_volume_id(&tab.volume_id),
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
                &self.volumes,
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

    fn execute_clipboard_transfer(
        source_volume_id: &VolumeId,
        dest_volume_id: &VolumeId,
        source_root: &StorageRoot,
        dest_root: &StorageRoot,
        mode: ClipboardMode,
        items: &[TransferItem],
        conflict_input: ConflictActionInput,
    ) -> Result<BatchTransferOutcome, ZeexError> {
        if source_volume_id == dest_volume_id {
            match mode {
                ClipboardMode::Copy => dest_root.copy_entries_with_conflicts(items, conflict_input),
                ClipboardMode::Cut => dest_root.move_entries_with_conflicts(items, conflict_input),
            }
        } else {
            match mode {
                ClipboardMode::Copy => {
                    copy_entries_across_volumes(source_root, dest_root, items, conflict_input)
                }
                ClipboardMode::Cut => {
                    move_entries_across_volumes(source_root, dest_root, items, conflict_input)
                }
            }
        }
    }

    fn publish_clipboard_transfer_effects(
        &mut self,
        session_id: &SessionId,
        source_volume_id: &VolumeId,
        dest_volume_id: &VolumeId,
        mode: ClipboardMode,
        completed_entries: &[TransferEntryOutcome],
    ) {
        let change_kind = match mode {
            ClipboardMode::Copy => FsChangeKind::Copied,
            ClipboardMode::Cut => FsChangeKind::Moved,
        };
        if source_volume_id == dest_volume_id {
            let (affected_paths, parent_directories) =
                collect_transfer_mutation_paths(completed_entries);
            self.publish_fs_change_in_volume(
                session_id,
                dest_volume_id,
                change_kind,
                affected_paths,
                parent_directories,
            );
        } else {
            let mutations = collect_transfer_mutation_paths_by_side(completed_entries);
            self.publish_fs_change_in_volume(
                session_id,
                dest_volume_id,
                change_kind,
                mutations.destination_paths,
                mutations.destination_parents,
            );
            self.publish_fs_change_in_volume(
                session_id,
                source_volume_id,
                change_kind,
                mutations.source_paths,
                mutations.source_parents,
            );
        }
    }

    pub fn paste_into_active_tab(
        &mut self,
        session_id: &SessionId,
        conflict_input: ConflictActionInput,
    ) -> Result<BatchTransferOutcome, ZeexError> {
        let (dest_volume_id, dest_dir, clipboard) = {
            let session = self.session(session_id)?;
            let active_tab = session.active_tab()?;
            let clipboard = session
                .clipboard
                .clone()
                .filter(|clip| !clip.is_empty())
                .ok_or_else(|| ZeexError::NotFound {
                    path: String::from("clipboard"),
                })?;
            (
                active_tab.volume_id.clone(),
                active_tab.current_path.clone(),
                clipboard,
            )
        };

        let source_volume_id = clipboard.effective_volume_id(self.volumes.primary_id());
        let source_root = self.volumes.require_root(&source_volume_id)?.clone();
        let dest_root = self.volumes.require_root(&dest_volume_id)?.clone();
        let validated_dest_dir = validate_existing_directory(&dest_root, &dest_dir)?;
        let mut items = Vec::with_capacity(clipboard.entries.len());
        for source_path in &clipboard.entries {
            let validated_source = source_root.resolve_non_root(source_path)?;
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

        let outcome = Self::execute_clipboard_transfer(
            &source_volume_id,
            &dest_volume_id,
            &source_root,
            &dest_root,
            clipboard.mode,
            &items,
            conflict_input,
        )?;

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
                let clip_vol = self.volumes.persisted_volume_id(&source_volume_id);
                self.session_mut(session_id)?.clipboard = if remaining_sources.is_empty() {
                    None
                } else {
                    Some(SessionClipboard {
                        mode: clipboard.mode,
                        volume_id: clip_vol,
                        entries: remaining_sources,
                    })
                };
                completed.as_slice()
            }
        };

        self.publish_clipboard_transfer_effects(
            session_id,
            &source_volume_id,
            &dest_volume_id,
            clipboard.mode,
            completed_entries,
        );

        Ok(outcome)
    }

    pub fn create_file_in_active_tab(
        &mut self,
        session_id: &SessionId,
        name: &str,
    ) -> Result<StorageEntryMetadata, ZeexError> {
        validate_entry_name(name)?;
        let (volume_id, current_dir) = {
            let active = self.session(session_id)?.active_tab()?;
            (active.volume_id.clone(), active.current_path.clone())
        };
        let target_relative = join_relative_path(&current_dir, name);
        let metadata = self
            .volumes
            .require_root(&volume_id)?
            .create_file(&target_relative)?;
        let affected_paths = vec![metadata.relative_path.clone()];
        let parent_directories = collect_parent_directories(&affected_paths);
        self.broadcast_fs_change_in_volume(
            session_id,
            &volume_id,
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
        let (volume_id, current_dir) = {
            let active = self.session(session_id)?.active_tab()?;
            (active.volume_id.clone(), active.current_path.clone())
        };
        let target_relative = join_relative_path(&current_dir, name);
        let metadata = self
            .volumes
            .require_root(&volume_id)?
            .create_directory(&target_relative)?;
        let affected_paths = vec![metadata.relative_path.clone()];
        let parent_directories = collect_parent_directories(&affected_paths);
        self.broadcast_fs_change_in_volume(
            session_id,
            &volume_id,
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
        let (volume_id, current_dir, from_relative) = {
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
            (
                active_tab.volume_id.clone(),
                active_tab.current_path.clone(),
                selected,
            )
        };

        validate_entry_name(new_name)?;
        let to_relative = join_relative_path(&current_dir, new_name);
        let metadata = self
            .volumes
            .require_root(&volume_id)?
            .rename_entry(&from_relative, &to_relative)?;

        let affected_paths = vec![from_relative, metadata.relative_path.clone()];
        let parent_directories = collect_parent_directories(&affected_paths);
        self.publish_fs_change_in_volume(
            session_id,
            &volume_id,
            FsChangeKind::Renamed,
            affected_paths,
            parent_directories,
        );
        Ok(metadata)
    }

    pub fn delete_selected_to_trash(
        &mut self,
        session_id: &SessionId,
    ) -> Result<Vec<TrashItemMetadata>, ZeexError> {
        let (volume_id, selected): (VolumeId, Vec<String>) = {
            let active_tab = self.session(session_id)?.active_tab()?;
            if active_tab.selected_paths.is_empty() {
                return Err(ZeexError::UnsupportedAction {
                    action: ContextAction::Delete,
                });
            }
            (
                active_tab.volume_id.clone(),
                active_tab.selected_paths.iter().cloned().collect(),
            )
        };

        let selected_refs: Vec<&str> = selected.iter().map(String::as_str).collect();
        let trashed_items: Vec<TrashItemMetadata> = self
            .volumes
            .require_root(&volume_id)?
            .move_many_to_trash(&selected_refs, TrashReason::Deleted)?
            .into_iter()
            .map(|item| stamp_trash_volume(item, &volume_id))
            .collect();

        self.session_mut(session_id)?
            .active_tab_mut()?
            .selected_paths
            .clear();

        let affected_paths: Vec<String> = trashed_items
            .iter()
            .map(|item| item.original_relative_path.clone())
            .collect();
        let parent_directories = collect_parent_directories(&affected_paths);
        self.publish_fs_change_in_volume(
            session_id,
            &volume_id,
            FsChangeKind::MovedToTrash,
            affected_paths,
            parent_directories,
        );
        Ok(trashed_items)
    }

    pub fn find_trash_item_volume(&self, item_id: &TrashItemId) -> Result<VolumeId, ZeexError> {
        for volume_id in self.volumes.volume_ids() {
            let root = self.volumes.require_root(&volume_id)?;
            match root.get_trash_item(item_id) {
                Ok(_) => return Ok(volume_id),
                Err(ZeexError::NotFound { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        Err(ZeexError::NotFound {
            path: item_id.as_str().to_owned(),
        })
    }

    pub fn restore_from_trash(
        &mut self,
        session_id: &SessionId,
        item_id: &TrashItemId,
        resolution: Option<ConflictResolution>,
    ) -> Result<RestoreOutcome, ZeexError> {
        let _ = self.session(session_id)?;
        let volume_id = self.find_trash_item_volume(item_id)?;
        let root = self.volumes.require_root(&volume_id)?;
        let extra_parents = root.get_trash_item(item_id).map_or_else(
            |_| Vec::new(),
            |item| missing_ancestor_parents_for_restore(root, &item.original_relative_path),
        );

        let outcome = match root.restore_from_trash(item_id, resolution)? {
            RestoreOutcome::Restored {
                item,
                restored_relative_path,
                applied_policy,
                overwritten_trash_item_id,
            } => RestoreOutcome::Restored {
                item: stamp_trash_volume(item, &volume_id),
                restored_relative_path,
                applied_policy,
                overwritten_trash_item_id,
            },
            RestoreOutcome::Skipped {
                item,
                existing_relative_path,
            } => RestoreOutcome::Skipped {
                item: stamp_trash_volume(item, &volume_id),
                existing_relative_path,
            },
            RestoreOutcome::Conflict { prompt } => RestoreOutcome::Conflict { prompt },
        };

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
            self.publish_fs_change_in_volume(
                session_id,
                &volume_id,
                FsChangeKind::RestoredFromTrash,
                affected_paths,
                parent_dirs.into_iter().collect(),
            );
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
        let active_root = self
            .volumes
            .require_root(&active_tab.volume_id)
            .unwrap_or_else(|_| self.volumes.primary_root());
        let context_actions = compute_context_actions(active_root, session, active_tab);
        Ok(SessionSnapshot {
            session_id: session.session_id.clone(),
            client_kind: session.client_kind,
            active_tab_id: session.active_tab_id.clone(),
            tabs: session
                .tabs
                .iter()
                .map(|tab| tab.snapshot(&self.volumes))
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

    fn broadcast_fs_change_in_volume(
        &mut self,
        origin_session_id: &SessionId,
        volume_id: &VolumeId,
        kind: FsChangeKind,
        affected_paths: Vec<String>,
        parent_directories: Vec<String>,
    ) {
        self.listings
            .invalidate(volume_id, &affected_paths, &parent_directories);
        self.next_event_sequence = self.next_event_sequence.saturating_add(1);
        let event = FsChangeEvent {
            sequence: self.next_event_sequence,
            origin_session_id: origin_session_id.clone(),
            volume_id: self.volumes.persisted_volume_id(volume_id),
            kind,
            affected_paths,
            parent_directories,
        };
        for session in self.sessions.values_mut() {
            if let (FsChangeKind::Renamed, [from, to]) =
                (event.kind, event.affected_paths.as_slice())
            {
                for tab in &mut session.tabs {
                    if tab.volume_id == *volume_id && tab.selected_paths.remove(from) {
                        tab.selected_paths.insert(to.clone());
                    }
                }
            }
            if matches!(
                event.kind,
                FsChangeKind::Copied | FsChangeKind::Moved | FsChangeKind::RestoredFromTrash
            ) {
                for tab in &mut session.tabs {
                    if tab.volume_id == *volume_id {
                        for path in &event.affected_paths {
                            tab.selected_paths.remove(path);
                        }
                    }
                }
            }
            session.push_event(SessionEvent::FsChanged(event.clone()));
        }
    }

    fn reconcile_all_sessions(&mut self) {
        let volumes = &self.volumes;
        let primary_id = volumes.primary_id().clone();
        for session in self.sessions.values_mut() {
            let mut healed_events = Vec::new();
            for tab in &mut session.tabs {
                if let Ok(root) = volumes.require_root(&tab.volume_id) {
                    let healed_path = heal_directory_path(root, &tab.current_path);
                    if healed_path == tab.current_path {
                        let current_dir = tab.current_path.as_str();
                        tab.selected_paths
                            .retain(|path| is_existing_child_entry(root, current_dir, path));
                    } else {
                        self.listings.forget(&session.session_id, Some(&tab.tab_id));
                        let previous_path =
                            mem::replace(&mut tab.current_path, healed_path.clone());
                        tab.selected_paths.clear();
                        let persisted_vol = volumes.persisted_volume_id(&tab.volume_id);
                        healed_events.push(SessionEvent::TabPathHealed {
                            tab_id: tab.tab_id.clone(),
                            previous_path,
                            current_path: healed_path,
                            previous_volume_id: persisted_vol.clone(),
                            current_volume_id: persisted_vol,
                        });
                    }
                } else {
                    self.listings.forget(&session.session_id, Some(&tab.tab_id));
                    let previous_volume = mem::replace(&mut tab.volume_id, primary_id.clone());
                    let previous_path = mem::take(&mut tab.current_path);
                    tab.selected_paths.clear();
                    healed_events.push(SessionEvent::TabPathHealed {
                        tab_id: tab.tab_id.clone(),
                        previous_path,
                        current_path: String::new(),
                        previous_volume_id: Some(previous_volume),
                        current_volume_id: None,
                    });
                }
            }
            for event in healed_events {
                session.push_event(event);
            }
        }
    }
}
