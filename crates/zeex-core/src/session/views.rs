use std::collections::BTreeSet;

use crate::contracts::{SessionId, StorageEntryKind, TabId, ZeexError};
use crate::session::manager::SessionManager;
use crate::session::types::{TabActiveView, TabSnapshot};

impl SessionManager {
    pub fn open_image_view(
        &mut self,
        session_id: &SessionId,
        raw_path: &str,
    ) -> Result<TabSnapshot, ZeexError> {
        let volume_id = self.active_volume_id(session_id)?;
        let root = self.volumes.require_root(&volume_id)?;
        let validated = root.resolve_non_root(raw_path)?;
        let normalized = validated.relative_path().to_owned();
        let meta = root.entry_metadata(&normalized)?;
        if meta.kind != StorageEntryKind::File {
            return Err(ZeexError::InvalidPath {
                path: normalized,
                reason: String::from("image viewer target must be a file"),
            });
        }
        let volumes = self.volumes.clone();
        let active_tab = self.session_mut(session_id)?.active_tab_mut()?;
        active_tab.active_view = TabActiveView::ImageViewer { path: normalized };
        Ok(active_tab.snapshot(&volumes))
    }

    pub fn set_active_tab_view(
        &mut self,
        session_id: &SessionId,
        view: TabActiveView,
    ) -> Result<(), ZeexError> {
        let active_tab = self.session_mut(session_id)?.active_tab_mut()?;
        active_tab.active_view = view;
        Ok(())
    }

    pub fn return_to_folder(
        &mut self,
        session_id: &SessionId,
    ) -> Result<Option<String>, ZeexError> {
        let active_tab = self.session_mut(session_id)?.active_tab_mut()?;
        let closed_doc = match std::mem::replace(&mut active_tab.active_view, TabActiveView::Folder)
        {
            TabActiveView::TextEditor { document_id, .. } => document_id,
            TabActiveView::Folder | TabActiveView::ImageViewer { .. } => None,
        };
        Ok(closed_doc)
    }

    pub fn tab_open_document_id(
        &self,
        session_id: &SessionId,
        tab_id: &TabId,
    ) -> Result<Option<String>, ZeexError> {
        let session = self.session(session_id)?;
        let tab = session
            .tabs
            .iter()
            .find(|item| item.tab_id == *tab_id)
            .ok_or_else(|| ZeexError::NotFound {
                path: tab_id.as_str().to_owned(),
            })?;
        Ok(match &tab.active_view {
            TabActiveView::TextEditor { document_id, .. } => document_id.clone(),
            TabActiveView::Folder | TabActiveView::ImageViewer { .. } => None,
        })
    }

    #[must_use]
    pub fn any_tab_uses_document(&self, session_id: &SessionId, document_id: &str) -> bool {
        self.session(session_id).is_ok_and(|session| {
            session.tabs.iter().any(|tab| {
                matches!(
                    &tab.active_view,
                    TabActiveView::TextEditor {
                        document_id: Some(id),
                        ..
                    } if id == document_id
                )
            })
        })
    }

    #[must_use]
    pub fn find_tab_by_open_document(
        &self,
        session_id: &SessionId,
        document_id: &str,
    ) -> Option<TabId> {
        let session = self.session(session_id).ok()?;
        session
            .tabs
            .iter()
            .find(|tab| {
                matches!(
                    &tab.active_view,
                    TabActiveView::TextEditor {
                        document_id: Some(id),
                        ..
                    } if id == document_id
                )
            })
            .map(|tab| tab.tab_id.clone())
    }

    pub fn sync_text_document_dirty(
        &mut self,
        session_id: &SessionId,
        document_id: &str,
        dirty: bool,
    ) {
        if let Ok(session) = self.session_mut(session_id) {
            for tab in &mut session.tabs {
                if let TabActiveView::TextEditor {
                    document_id: Some(id),
                    is_dirty,
                    ..
                } = &mut tab.active_view
                    && id == document_id
                {
                    *is_dirty = dirty;
                }
            }
        }
    }

    pub fn clear_text_document_view(&mut self, session_id: &SessionId, document_id: &str) {
        if let Ok(session) = self.session_mut(session_id) {
            for tab in &mut session.tabs {
                if matches!(
                    &tab.active_view,
                    TabActiveView::TextEditor {
                        document_id: Some(id),
                        ..
                    } if id == document_id
                ) {
                    tab.active_view = TabActiveView::Folder;
                }
            }
        }
    }

    pub fn sync_text_window_offset(
        &mut self,
        session_id: &SessionId,
        path: &str,
        offset_bytes: u64,
    ) {
        if let Ok(session) = self.session_mut(session_id)
            && let Ok(active_tab) = session.active_tab_mut()
            && let TabActiveView::TextEditor {
                path: tab_path,
                read_only: true,
                window_offset_bytes,
                ..
            } = &mut active_tab.active_view
            && tab_path == path
        {
            *window_offset_bytes = offset_bytes;
        }
    }

    pub(crate) fn reconcile_open_text_documents(
        &mut self,
        valid_documents: &BTreeSet<(String, String)>,
    ) {
        for session in self.sessions.values_mut() {
            let sid = session.session_id.as_str().to_owned();
            for tab in &mut session.tabs {
                if let TabActiveView::TextEditor {
                    document_id: Some(doc_id),
                    ..
                } = &tab.active_view
                    && !valid_documents.contains(&(sid.clone(), doc_id.clone()))
                {
                    tab.active_view = TabActiveView::Folder;
                }
            }
        }
    }
}
