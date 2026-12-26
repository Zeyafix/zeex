use super::CoreRuntime;
use crate::{CoreEvent, SessionAction, SessionId, ZeexError};

impl CoreRuntime {
    pub(super) fn execute_session_action(
        &mut self,
        id: &SessionId,
        action: SessionAction,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(id)?;
        let sessions = &mut self.sessions;
        match action {
            SessionAction::GetSnapshot => {}
            SessionAction::SwitchTab { tab_id } => {
                sessions.switch_tab(id, &tab_id)?;
            }
            SessionAction::SwitchVolume { volume_id } => {
                sessions.switch_volume(id, &volume_id)?;
            }
            SessionAction::SwitchNextTab => {
                sessions.switch_next_tab(id)?;
            }
            SessionAction::SwitchPreviousTab => {
                sessions.switch_previous_tab(id)?;
            }
            SessionAction::ReopenLastClosedTab => {
                sessions.reopen_last_closed_tab(id)?;
            }
            SessionAction::NavigateTo { path } => {
                sessions.navigate_to(id, &path)?;
            }
            SessionAction::NavigateToBreadcrumb { index } => {
                let index = usize::try_from(index).map_err(|_| ZeexError::InvalidPath {
                    path: index.to_string(),
                    reason: String::from("breadcrumb index is out of range"),
                })?;
                sessions.navigate_to_breadcrumb(id, index)?;
            }
            SessionAction::NavigateUp => {
                return Ok(CoreEvent::NavigateUpHandled {
                    outcome: sessions.navigate_up(id)?,
                    snapshot: sessions.session_snapshot(id)?,
                });
            }
            SessionAction::Back => {
                return Ok(CoreEvent::BackHandled {
                    outcome: sessions.handle_back_action(id)?,
                    snapshot: sessions.session_snapshot(id)?,
                });
            }
            SessionAction::ToggleSelection { path } => {
                sessions.toggle_selection(id, &path)?;
            }
            SessionAction::SelectOnly { path } => {
                sessions.select_only(id, &path)?;
            }
            SessionAction::SelectMany { paths } => {
                sessions.select_many(id, paths)?;
            }
            SessionAction::SelectAll => {
                sessions.select_all(id)?;
            }
            SessionAction::ClearSelection => {
                sessions.clear_selection(id)?;
            }
            SessionAction::CopySelected => {
                sessions.copy_selected(id)?;
            }
            SessionAction::CutSelected => {
                sessions.cut_selected(id)?;
            }
        }
        Ok(CoreEvent::SessionState {
            snapshot: sessions.session_snapshot(id)?,
        })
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
