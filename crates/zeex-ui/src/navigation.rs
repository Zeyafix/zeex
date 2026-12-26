use serde::{Deserialize, Serialize};
use zeex_core::{CoreCommand, SessionAction, SessionId, SessionSnapshot, TabId, VolumeId};

#[must_use]
pub fn format_tab_badge(count: usize) -> String {
    if count > 99 {
        "99+".to_owned()
    } else {
        count.to_string()
    }
}

#[must_use]
pub fn tabs_accessible_name(count: usize) -> String {
    format!("Tabs ({count})")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Navigation {
    pub active: TabId,
    pub volume_id: VolumeId,
    pub volume_label: String,
    pub breadcrumbs: Vec<String>,
    pub tabs: Vec<TabTile>,
    pub can_restore: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TabTile {
    pub id: TabId,
    pub volume_id: VolumeId,
    pub volume_label: String,
    pub title: String,
    pub selected: usize,
}

impl Navigation {
    #[must_use]
    pub fn from_session(session: &SessionSnapshot) -> Option<Self> {
        let active = session.active_tab()?;
        let active_label = active.volume_label.clone();
        Some(Self {
            active: active.tab_id.clone(),
            volume_id: active.volume_id.clone(),
            volume_label: active_label.clone(),
            breadcrumbs: active
                .breadcrumbs
                .iter()
                .map(|part| {
                    if part.is_root() {
                        active_label.clone()
                    } else {
                        part.name.clone()
                    }
                })
                .collect(),
            tabs: session
                .tabs
                .iter()
                .map(|tab| {
                    let title = if tab.current_path.is_empty() {
                        tab.volume_label.clone()
                    } else if tab.volume_id.is_primary_id() {
                        tab.current_path.clone()
                    } else {
                        format!("{} · {}", tab.volume_label, tab.current_path)
                    };
                    TabTile {
                        id: tab.tab_id.clone(),
                        volume_id: tab.volume_id.clone(),
                        volume_label: tab.volume_label.clone(),
                        title,
                        selected: tab.selection.len(),
                    }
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
    SwitchVolume { id: VolumeId },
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
            Self::SwitchVolume { id } => SessionAction::SwitchVolume { volume_id: id },
            Self::Restore => SessionAction::ReopenLastClosedTab,
            Self::Previous => SessionAction::SwitchPreviousTab,
            Self::Next => SessionAction::SwitchNextTab,
            Self::Breadcrumb { index } => SessionAction::NavigateToBreadcrumb { index },
        };
        CoreCommand::Session { session_id, action }
    }
}
