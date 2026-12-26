use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contracts::{SessionId, TabId};
use crate::fs::{PathProtection, StorageVolumeInfo, VolumeId, default_primary_volume_label};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    Android,
    #[serde(alias = "pc_web")]
    PcNative,
    Cli,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BreadcrumbSegment {
    pub name: String,
    pub relative_path: String,
}

impl BreadcrumbSegment {
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.relative_path.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SelectionState {
    pub selected_paths: Vec<String>,
}

impl SelectionState {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.selected_paths.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.selected_paths.len()
    }

    #[must_use]
    pub fn contains(&self, relative_path: &str) -> bool {
        self.selected_paths.iter().any(|path| path == relative_path)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FolderContextAction {
    CreateFile,
    CreateDirectory,
    Paste,
    CancelClipboard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SelectionContextAction {
    Open,
    Copy,
    Cut,
    Rename,
    Delete,
    EditText,
    ViewText,
    EditImage,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionContextActions {
    pub folder_actions: Vec<FolderContextAction>,
    pub selection_actions: Vec<SelectionContextAction>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardMode {
    Copy,
    Cut,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionClipboard {
    pub mode: ClipboardMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_id: Option<VolumeId>,
    pub entries: Vec<String>,
}

impl SessionClipboard {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn effective_volume_id(&self, primary_id: &VolumeId) -> VolumeId {
        self.volume_id.clone().unwrap_or_else(|| primary_id.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClosedTabRecord {
    pub previous_tab_id: TabId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_id: Option<VolumeId>,
    pub relative_path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TabActiveView {
    #[default]
    Folder,
    #[serde(rename_all = "camelCase")]
    TextEditor {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        document_id: Option<String>,
        #[serde(default)]
        read_only: bool,
        #[serde(default)]
        window_offset_bytes: u64,
        #[serde(default)]
        is_dirty: bool,
    },
    #[serde(rename_all = "camelCase")]
    ImageViewer { path: String },
}

impl TabActiveView {
    #[must_use]
    pub const fn is_folder(&self) -> bool {
        matches!(self, Self::Folder)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TabSnapshot {
    pub tab_id: TabId,
    #[serde(default)]
    pub volume_id: VolumeId,
    #[serde(default = "default_primary_volume_label")]
    pub volume_label: String,
    pub current_path: String,
    pub breadcrumbs: Vec<BreadcrumbSegment>,
    pub selection: SelectionState,
    #[serde(default)]
    pub readonly: bool,
    #[serde(default)]
    pub protection: PathProtection,
    #[serde(default)]
    pub active_view: TabActiveView,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshot {
    pub session_id: SessionId,
    pub client_kind: ClientKind,
    pub active_tab_id: TabId,
    pub tabs: Vec<TabSnapshot>,
    pub closed_tabs: Vec<ClosedTabRecord>,
    pub clipboard: Option<SessionClipboard>,
    pub context_actions: SessionContextActions,
    pub pending_events_count: u32,
}

impl SessionSnapshot {
    #[must_use]
    pub fn active_tab(&self) -> Option<&TabSnapshot> {
        self.tabs
            .iter()
            .find(|tab| tab.tab_id == self.active_tab_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum NavigateUpOutcome {
    #[serde(rename_all = "camelCase")]
    Navigated {
        path: String,
    },
    AtRoot,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BackActionOutcome {
    SelectionCleared,
    #[serde(rename_all = "camelCase")]
    NavigatedUp {
        path: String,
    },
    AtRoot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FsChangeKind {
    Created,
    Modified,
    Renamed,
    Copied,
    Moved,
    MovedToTrash,
    RestoredFromTrash,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FsChangeEvent {
    pub sequence: u64,
    pub origin_session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_id: Option<VolumeId>,
    pub kind: FsChangeKind,
    pub affected_paths: Vec<String>,
    pub parent_directories: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEvent {
    FsChanged(FsChangeEvent),
    #[serde(rename_all = "camelCase")]
    TabPathHealed {
        tab_id: TabId,
        previous_path: String,
        current_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previous_volume_id: Option<VolumeId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        current_volume_id: Option<VolumeId>,
    },
    #[serde(rename_all = "camelCase")]
    VolumesChanged {
        volumes: Vec<StorageVolumeInfo>,
    },
}
