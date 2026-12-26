use serde::{Deserialize, Serialize};
use zeex_core::{
    CoreCommand, SessionAction, SessionId, SessionSnapshot, TabActiveView, TabId, VolumeId,
};

use crate::{entry_name, parent_dir};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabViewKind {
    Folder,
    Text,
    Image,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Navigation {
    pub active: TabId,
    pub active_view: TabActiveView,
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
    pub subtitle: String,
    pub view_kind: TabViewKind,
    pub active_view: TabActiveView,
    pub dirty: bool,
    pub selected: usize,
}

fn format_tab_location(volume_id: &VolumeId, volume_label: &str, relative_dir: &str) -> String {
    if relative_dir.is_empty() {
        volume_label.to_owned()
    } else if volume_id.is_primary_id() {
        relative_dir.to_owned()
    } else {
        format!("{volume_label} · {relative_dir}")
    }
}

fn build_tab_tile(tab: &zeex_core::TabSnapshot) -> TabTile {
    let (title, subtitle, view_kind, dirty) = match &tab.active_view {
        TabActiveView::Folder => {
            let folder_title =
                format_tab_location(&tab.volume_id, &tab.volume_label, &tab.current_path);
            let parent = parent_dir(&tab.current_path);
            let subtitle = if parent.is_empty() {
                String::new()
            } else {
                entry_name(parent).to_owned()
            };
            (folder_title, subtitle, TabViewKind::Folder, false)
        }
        TabActiveView::TextEditor {
            path,
            read_only,
            is_dirty,
            ..
        } => {
            let name = entry_name(path).to_owned();
            let loc = format_tab_location(&tab.volume_id, &tab.volume_label, parent_dir(path));
            let kind_label = if *is_dirty {
                "Unsaved text"
            } else if *read_only {
                "Read-only text"
            } else {
                "Text"
            };
            (
                name,
                format!("{kind_label} · {loc}"),
                TabViewKind::Text,
                *is_dirty,
            )
        }
        TabActiveView::ImageViewer { path } => {
            let name = entry_name(path).to_owned();
            let loc = format_tab_location(&tab.volume_id, &tab.volume_label, parent_dir(path));
            (name, format!("Image · {loc}"), TabViewKind::Image, false)
        }
    };
    TabTile {
        id: tab.tab_id.clone(),
        volume_id: tab.volume_id.clone(),
        volume_label: tab.volume_label.clone(),
        title,
        subtitle,
        view_kind,
        active_view: tab.active_view.clone(),
        dirty,
        selected: tab.selection.len(),
    }
}

impl Navigation {
    #[must_use]
    pub fn from_session(session: &SessionSnapshot) -> Option<Self> {
        let active = session.active_tab()?;
        let active_label = active.volume_label.clone();
        Some(Self {
            active: active.tab_id.clone(),
            active_view: active.active_view.clone(),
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
            tabs: session.tabs.iter().map(build_tab_tile).collect(),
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
    OpenImageView { path: String },
    ReturnToFolder,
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
            Self::OpenImageView { path } => SessionAction::OpenImageView { path },
            Self::ReturnToFolder => SessionAction::ReturnToFolder,
        };
        CoreCommand::Session { session_id, action }
    }
}
