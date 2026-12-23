use serde::{Deserialize, Serialize};
use zeex_core::{CoreCommand, SessionAction, SessionId, SessionSnapshot, TabId};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Navigation {
    pub active: TabId,
    pub breadcrumbs: Vec<String>,
    pub tabs: Vec<TabTile>,
    pub can_restore: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TabTile {
    pub id: TabId,
    pub title: String,
    pub selected: usize,
}

impl Navigation {
    #[must_use]
    pub fn from_session(session: &SessionSnapshot) -> Option<Self> {
        let active = session.active_tab()?;
        Some(Self {
            active: active.tab_id.clone(),
            breadcrumbs: active
                .breadcrumbs
                .iter()
                .map(|part| {
                    if part.is_root() {
                        "Internal storage".into()
                    } else {
                        part.name.clone()
                    }
                })
                .collect(),
            tabs: session
                .tabs
                .iter()
                .map(|tab| TabTile {
                    id: tab.tab_id.clone(),
                    title: if tab.current_path.is_empty() {
                        "Internal storage".into()
                    } else {
                        tab.current_path.clone()
                    },
                    selected: tab.selection.len(),
                })
                .collect(),
            can_restore: !session.closed_tabs.is_empty(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum NavigationAction {
    New,
    Close { id: TabId },
    Switch { id: TabId },
    Restore,
    Previous,
    Next,
    Breadcrumb { index: u32 },
}

impl NavigationAction {
    #[must_use]
    pub fn command(self, session: &SessionId) -> CoreCommand {
        let session_id = session.clone();
        let action = match self {
            Self::New => {
                return CoreCommand::OpenTab {
                    session_id,
                    path: String::new(),
                };
            }
            Self::Close { id } => {
                return CoreCommand::CloseTab {
                    session_id,
                    tab_id: id,
                };
            }
            Self::Switch { id } => SessionAction::SwitchTab { tab_id: id },
            Self::Restore => SessionAction::ReopenLastClosedTab,
            Self::Previous => SessionAction::SwitchPreviousTab,
            Self::Next => SessionAction::SwitchNextTab,
            Self::Breadcrumb { index } => SessionAction::NavigateToBreadcrumb { index },
        };
        CoreCommand::Session { session_id, action }
    }
}
