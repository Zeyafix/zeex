use super::CoreRuntime;
use crate::{CoreEvent, SessionAction, SessionId, TabId, ZeexError};

impl CoreRuntime {
    pub(super) fn execute_session_action(
        &mut self,
        id: &SessionId,
        action: SessionAction,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(id)?;
        match action {
            SessionAction::GetSnapshot => {}
            SessionAction::SwitchTab { tab_id } => {
                self.sessions.switch_tab(id, &tab_id)?;
            }
            SessionAction::SwitchVolume { volume_id } => {
                self.sessions.switch_volume(id, &volume_id)?;
            }
            SessionAction::SwitchNextTab => {
                self.sessions.switch_next_tab(id)?;
            }
            SessionAction::SwitchPreviousTab => {
                self.sessions.switch_previous_tab(id)?;
            }
            SessionAction::ReopenLastClosedTab => {
                self.sessions.reopen_last_closed_tab(id)?;
            }
            SessionAction::NavigateTo { path } => {
                self.sessions.navigate_to(id, &path)?;
            }
            SessionAction::NavigateToBreadcrumb { index } => {
                let index = usize::try_from(index).map_err(|_| ZeexError::InvalidPath {
                    path: index.to_string(),
                    reason: String::from("breadcrumb index is out of range"),
                })?;
                self.sessions.navigate_to_breadcrumb(id, index)?;
            }
            SessionAction::NavigateUp => {
                return Ok(CoreEvent::NavigateUpHandled {
                    outcome: self.sessions.navigate_up(id)?,
                    snapshot: self.sessions.session_snapshot(id)?,
                });
            }
            SessionAction::Back => {
                return Ok(CoreEvent::BackHandled {
                    outcome: self.sessions.handle_back_action(id)?,
                    snapshot: self.sessions.session_snapshot(id)?,
                });
            }
            SessionAction::ToggleSelection { path } => {
                self.sessions.toggle_selection(id, &path)?;
            }
            SessionAction::SelectOnly { path } => {
                self.sessions.select_only(id, &path)?;
            }
            SessionAction::SelectMany { paths } => {
                self.sessions.select_many(id, paths)?;
            }
            SessionAction::SelectAll => {
                self.sessions.select_all(id)?;
            }
            SessionAction::ClearSelection => {
                self.sessions.clear_selection(id)?;
            }
            SessionAction::CopySelected => {
                self.sessions.copy_selected(id)?;
            }
            SessionAction::CutSelected => {
                self.sessions.cut_selected(id)?;
            }
            SessionAction::OpenImageView { path } => {
                self.sessions.open_image_view(id, &path)?;
            }
            SessionAction::ReturnToFolder => {
                if let Some(doc_id) = self.sessions.return_to_folder(id)?
                    && !self.sessions.any_tab_uses_document(id, &doc_id)
                {
                    let _ = self.open_text_documents.remove(&doc_id);
                }
            }
        }
        Ok(CoreEvent::SessionState {
            snapshot: self.sessions.session_snapshot(id)?,
        })
    }

    pub(super) fn handle_close_tab_action(
        &mut self,
        session_id: SessionId,
        tab_id: TabId,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let open_doc = self.sessions.tab_open_document_id(&session_id, &tab_id)?;
        let _ = self.sessions.close_tab(&session_id, &tab_id)?;
        if let Some(doc_id) = open_doc
            && !self.sessions.any_tab_uses_document(&session_id, &doc_id)
        {
            let _ = self.open_text_documents.remove(&doc_id);
        }
        Ok(CoreEvent::TabClosed { session_id, tab_id })
    }

    pub(super) fn handle_get_clipboard(
        &mut self,
        session_id: SessionId,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let clipboard = self.sessions.clipboard(&session_id)?;
        Ok(CoreEvent::ClipboardUpdated {
            session_id,
            clipboard,
        })
    }

    pub(super) fn handle_remove_clipboard_entry(
        &mut self,
        session_id: SessionId,
        path: &str,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let clipboard = self.sessions.remove_clipboard_entry(&session_id, path)?;
        Ok(CoreEvent::ClipboardUpdated {
            session_id,
            clipboard,
        })
    }
}
