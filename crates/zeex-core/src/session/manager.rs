use std::collections::BTreeMap;

use crate::contracts::{SessionId, TabId, ZeexError};
use crate::fs::listing::DirectoryCache;
use crate::fs::{StorageEntryMetadata, StorageRoot, StorageVolumeInfo, VolumeId, VolumeRegistry};
use crate::session::actions::compute_context_actions;
use crate::session::state::{ClientSession, PersistedSessionManagerState, TabState};
use crate::session::types::{ClientKind, SessionContextActions, SessionEvent, SessionSnapshot};
use crate::session::validation::{
    ValidatedSessionManagerState, export_persisted_sessions, validate_existing_directory,
    validate_persisted_sessions, validate_session_id, validate_tab_id,
};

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
    pub(super) listings: DirectoryCache,
    pub(super) volumes: VolumeRegistry,
    pub(super) sessions: BTreeMap<String, ClientSession>,
    pub(super) next_tab_sequence: u64,
    pub(super) next_event_sequence: u64,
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

    pub(crate) fn export_persisted_state(&self) -> PersistedSessionManagerState {
        export_persisted_sessions(
            &self.volumes,
            &self.sessions,
            self.next_tab_sequence,
            self.next_event_sequence,
        )
    }

    pub(crate) fn validate_persisted_state(
        &self,
        state: PersistedSessionManagerState,
    ) -> Result<ValidatedSessionManagerState, ZeexError> {
        validate_persisted_sessions(&self.volumes, state)
    }

    pub(crate) fn apply_validated_state(&mut self, state: ValidatedSessionManagerState) {
        self.listings = DirectoryCache::default();
        self.sessions = state.sessions;
        self.next_tab_sequence = state.next_tab_sequence;
        self.next_event_sequence = state.next_event_sequence;
        self.reconcile_all_sessions();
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

    pub(super) fn session(&self, session_id: &SessionId) -> Result<&ClientSession, ZeexError> {
        validate_session_id(session_id)?;
        self.sessions
            .get(session_id.as_str())
            .ok_or_else(|| ZeexError::NotFound {
                path: session_id.as_str().to_owned(),
            })
    }

    pub(super) fn session_mut(
        &mut self,
        session_id: &SessionId,
    ) -> Result<&mut ClientSession, ZeexError> {
        validate_session_id(session_id)?;
        self.sessions
            .get_mut(session_id.as_str())
            .ok_or_else(|| ZeexError::NotFound {
                path: session_id.as_str().to_owned(),
            })
    }

    pub(super) fn allocate_tab_id(&mut self) -> Result<TabId, ZeexError> {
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
}
