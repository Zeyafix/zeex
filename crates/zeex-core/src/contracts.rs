use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::fs::{DirectoryEntryDetails, StorageEntryMetadata, StorageVolumeInfo, VolumeId};
use crate::image::{
    EntryThumbnail, ImageAnimation, ImageMetadata, ImageNavigationDirection, ImagePreview,
    ImageRotationReport, ImageSiblings, PreviewRequest, RotationDirection,
};
use crate::session::{
    BackActionOutcome, ClipboardMode, NavigateUpOutcome, SessionClipboard, SessionEvent,
    SessionSnapshot,
};
use crate::text::{
    ConflictActualState, OpenedTextDocument, TextDocumentSaveMode, TextEditorSnapshot,
    TextRevision, TextSaveReport, TextWindow,
};
use crate::trash::{
    ConflictOperation, ConflictPrompt, RestoreEntryOutcome, TransferEntryOutcome, TrashItemId,
    TrashItemMetadata,
};

pub const MAX_DIRECTORY_ROWS: u32 = 256;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryRange {
    pub offset: u32,
    #[schemars(range(min = 1, max = MAX_DIRECTORY_ROWS))]
    pub limit: u32,
    pub revision: Option<String>,
}

impl DirectoryRange {
    pub(crate) fn is_valid(&self) -> bool {
        (1..=MAX_DIRECTORY_ROWS).contains(&self.limit)
            && (self.offset == 0 || self.revision.is_some())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryPage {
    pub offset: u32,
    pub total: u32,
    pub revision: String,
    pub next_offset: Option<u32>,
    #[schemars(length(max = MAX_DIRECTORY_ROWS))]
    pub entries: Vec<StorageEntryMetadata>,
}

pub const CURRENT_CONTRACT_VERSION: ContractVersion = ContractVersion {
    major: 0,
    minor: 4,
    patch: 0,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContractVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl ContractVersion {
    #[must_use]
    pub const fn current() -> Self {
        CURRENT_CONTRACT_VERSION
    }
}

impl fmt::Display for ContractVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct SessionId(String);

impl SessionId {
    pub fn new(value: impl Into<String>) -> Result<Self, ZeexError> {
        let candidate = value.into();
        if candidate.trim().is_empty() {
            return Err(ZeexError::InvalidIdentifier {
                field: String::from("sessionId"),
                reason: String::from("identifier must not be empty"),
            });
        }
        Ok(Self(candidate))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct TabId(String);

impl TabId {
    pub fn new(value: impl Into<String>) -> Result<Self, ZeexError> {
        let candidate = value.into();
        if candidate.trim().is_empty() {
            return Err(ZeexError::InvalidIdentifier {
                field: String::from("tabId"),
                reason: String::from("identifier must not be empty"),
            });
        }
        Ok(Self(candidate))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl fmt::Display for TabId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StorageEntryKind {
    File,
    Directory,
    Symlink,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    Overwrite,
    Skip,
    Rename,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConflictResolution {
    pub policy: ConflictPolicy,
    pub apply_to_all: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TransportSecurityMode {
    Tls,
    HttpTrustedNetwork,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PcAccessTransportSettings {
    pub security_mode: TransportSecurityMode,
    pub bind_host: String,
    pub port: u16,
    pub allow_http_override_acknowledged: bool,
    pub auto_reset_http_to_tls_on_disable: bool,
    pub auto_reset_http_to_tls_on_network_change: bool,
}

impl PcAccessTransportSettings {
    #[must_use]
    pub fn secure_default() -> Self {
        Self {
            security_mode: TransportSecurityMode::Tls,
            bind_host: String::from("127.0.0.1"),
            port: 8443,
            allow_http_override_acknowledged: false,
            auto_reset_http_to_tls_on_disable: true,
            auto_reset_http_to_tls_on_network_change: true,
        }
    }

    pub fn validate(&self) -> Result<(), ZeexError> {
        if self.bind_host.trim().is_empty() {
            return Err(ZeexError::TransportSecurityViolation {
                mode: self.security_mode,
                reason: String::from("bindHost must not be empty"),
            });
        }
        if self.port == 0 {
            return Err(ZeexError::TransportSecurityViolation {
                mode: self.security_mode,
                reason: String::from("port must be greater than zero"),
            });
        }
        if self.security_mode == TransportSecurityMode::HttpTrustedNetwork
            && !self.allow_http_override_acknowledged
        {
            return Err(ZeexError::TransportSecurityViolation {
                mode: self.security_mode,
                reason: String::from(
                    "plain HTTP in a trusted network requires explicit acknowledgement",
                ),
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContextAction {
    Open,
    CreateDirectory,
    CreateFile,
    Copy,
    Move,
    Rename,
    Delete,
    EditText,
    EditImage,
    OpenInNewTab,
    CloseTab,
    Restore,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ZeexError {
    #[error("invalid identifier for {field}: {reason}")]
    #[serde(rename_all = "camelCase")]
    InvalidIdentifier { field: String, reason: String },

    #[error("invalid path {path}: {reason}")]
    #[serde(rename_all = "camelCase")]
    InvalidPath { path: String, reason: String },

    #[error("path not found: {path}")]
    #[serde(rename_all = "camelCase")]
    NotFound { path: String },

    #[error("path already exists: {path}")]
    #[serde(rename_all = "camelCase")]
    AlreadyExists { path: String },

    #[error("permission denied: {path}")]
    #[serde(rename_all = "camelCase")]
    PermissionDenied { path: String },

    #[error("path is read-only ({reason}): {path}")]
    #[serde(rename_all = "camelCase")]
    ReadOnlyPath { path: String, reason: String },

    #[error("conflict at {path} with policy {policy:?}")]
    #[serde(rename_all = "camelCase")]
    Conflict {
        path: String,
        policy: ConflictPolicy,
    },

    #[error("unsupported context action: {action:?}")]
    #[serde(rename_all = "camelCase")]
    UnsupportedAction { action: ContextAction },

    #[error("unsupported image format at {path}: {reason}")]
    #[serde(rename_all = "camelCase")]
    UnsupportedImageFormat { path: String, reason: String },

    #[error("invalid image data at {path}: {reason}")]
    #[serde(rename_all = "camelCase")]
    InvalidImageData { path: String, reason: String },

    #[error(
        "image memory limit exceeded at {path}: required {required_bytes} bytes, limit {limit_bytes} bytes"
    )]
    #[serde(rename_all = "camelCase")]
    ImageMemoryLimitExceeded {
        path: String,
        required_bytes: u64,
        limit_bytes: u64,
    },

    #[error("unsupported text file extension at {path}: only .txt files are supported")]
    #[serde(rename_all = "camelCase")]
    UnsupportedTextExtension { path: String },

    #[error("binary content detected in {path}: {reason}")]
    #[serde(rename_all = "camelCase")]
    BinaryTextFile { path: String, reason: String },

    #[error("invalid UTF-8 encoding in {path} at byte offset {valid_up_to}")]
    #[serde(rename_all = "camelCase")]
    InvalidTextEncoding { path: String, valid_up_to: u64 },

    #[error("invalid text window request for {path}: {reason}")]
    #[serde(rename_all = "camelCase")]
    InvalidTextWindow { path: String, reason: String },

    #[error("resource limit exceeded for {resource}: {reason}")]
    #[serde(rename_all = "camelCase")]
    ResourceLimitExceeded {
        resource: String,
        limit_bytes: u64,
        reason: String,
    },

    #[error("transport security violation for {mode:?}: {reason}")]
    #[serde(rename_all = "camelCase")]
    TransportSecurityViolation {
        mode: TransportSecurityMode,
        reason: String,
    },

    #[error("directory listing expired for {path}")]
    StaleDirectory { path: String },

    #[error("invalid directory range: offset {offset}, limit {limit}")]
    InvalidDirectoryRange { offset: u32, limit: u32 },

    #[error("internal error: {detail}")]
    #[serde(rename_all = "camelCase")]
    Internal { detail: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionAction {
    GetSnapshot,
    SwitchTab {
        #[serde(rename = "tabId")]
        tab_id: TabId,
    },
    SwitchVolume {
        #[serde(rename = "volumeId")]
        volume_id: VolumeId,
    },
    SwitchNextTab,
    SwitchPreviousTab,
    ReopenLastClosedTab,
    NavigateTo {
        path: String,
    },
    NavigateToBreadcrumb {
        index: u32,
    },
    NavigateUp,
    Back,
    ToggleSelection {
        path: String,
    },
    SelectOnly {
        path: String,
    },
    SelectMany {
        paths: Vec<String>,
    },
    SelectAll,
    ClearSelection,
    CopySelected,
    CutSelected,
    OpenImageView {
        path: String,
    },
    ReturnToFolder,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CoreCommand {
    GetContractVersion,

    #[serde(rename_all = "camelCase")]
    ListVolumes {
        session_id: SessionId,
    },

    #[serde(rename_all = "camelCase")]
    OpenTab {
        session_id: SessionId,
        path: String,
    },

    #[serde(rename_all = "camelCase")]
    CloseTab {
        session_id: SessionId,
        tab_id: TabId,
    },

    #[serde(rename_all = "camelCase")]
    ListDirectory {
        session_id: SessionId,
        tab_id: TabId,
        path: String,
    },

    #[serde(rename_all = "camelCase")]
    CreateFile {
        session_id: SessionId,
        path: String,
    },

    #[serde(rename_all = "camelCase")]
    CreateDirectory {
        session_id: SessionId,
        path: String,
    },

    #[serde(rename_all = "camelCase")]
    RenameEntry {
        session_id: SessionId,
        from_path: String,
        to_path: String,
    },

    #[serde(rename_all = "camelCase")]
    SetClipboard {
        session_id: SessionId,
        mode: ClipboardMode,
        paths: Vec<String>,
    },

    #[serde(rename_all = "camelCase")]
    GetClipboard {
        session_id: SessionId,
    },

    #[serde(rename_all = "camelCase")]
    RemoveClipboardEntry {
        session_id: SessionId,
        path: String,
    },

    #[serde(rename_all = "camelCase")]
    ClearClipboard {
        session_id: SessionId,
    },

    #[serde(rename_all = "camelCase")]
    CopyEntries {
        session_id: SessionId,
        sources: Vec<String>,
        destination_dir: String,
        conflict_resolution: Option<ConflictResolution>,
    },

    #[serde(rename_all = "camelCase")]
    MoveEntries {
        session_id: SessionId,
        sources: Vec<String>,
        destination_dir: String,
        conflict_resolution: Option<ConflictResolution>,
    },

    #[serde(rename_all = "camelCase")]
    PasteClipboard {
        session_id: SessionId,
        destination_dir: String,
        conflict_resolution: Option<ConflictResolution>,
    },

    #[serde(rename_all = "camelCase")]
    MoveToTrash {
        session_id: SessionId,
        paths: Vec<String>,
    },

    #[serde(rename_all = "camelCase")]
    ListTrash {
        session_id: SessionId,
    },

    #[serde(rename_all = "camelCase")]
    RestoreFromTrash {
        session_id: SessionId,
        item_ids: Vec<TrashItemId>,
        conflict_resolution: Option<ConflictResolution>,
    },

    #[serde(rename_all = "camelCase")]
    DeleteTrashItemPermanently {
        session_id: SessionId,
        item_id: TrashItemId,
    },

    #[serde(rename_all = "camelCase")]
    EmptyTrash {
        session_id: SessionId,
    },

    #[serde(rename_all = "camelCase")]
    ResolveConflict {
        session_id: SessionId,
        conflict_id: String,
        resolution: ConflictResolution,
    },

    #[serde(rename_all = "camelCase")]
    CancelConflict {
        session_id: SessionId,
        conflict_id: String,
    },

    #[serde(rename_all = "camelCase")]
    InspectImage {
        session_id: SessionId,
        path: String,
    },

    #[serde(rename_all = "camelCase")]
    LoadImagePreview {
        session_id: SessionId,
        path: String,
        request: PreviewRequest,
    },

    #[serde(rename_all = "camelCase")]
    LoadImageAnimation {
        session_id: SessionId,
        path: String,
        request: PreviewRequest,
        #[serde(default)]
        reduced_motion: bool,
    },

    #[serde(rename_all = "camelCase")]
    RotateImage {
        session_id: SessionId,
        path: String,
        direction: RotationDirection,
    },

    #[serde(rename_all = "camelCase")]
    ResolveImageSiblings {
        session_id: SessionId,
        path: String,
    },

    #[serde(rename_all = "camelCase")]
    StepImageSibling {
        session_id: SessionId,
        current_path: String,
        direction: ImageNavigationDirection,
    },

    #[serde(rename_all = "camelCase")]
    OpenTextDocument {
        session_id: SessionId,
        path: String,
        max_editable_bytes: Option<u64>,
        window_bytes: Option<u64>,
    },

    #[serde(rename_all = "camelCase")]
    ReadTextWindow {
        session_id: SessionId,
        path: String,
        offset_bytes: u64,
        max_bytes: Option<u64>,
    },

    #[serde(rename_all = "camelCase")]
    GetTextDocument {
        session_id: SessionId,
        document_id: String,
    },

    #[serde(rename_all = "camelCase")]
    UpdateTextDocument {
        session_id: SessionId,
        document_id: String,
        content: String,
    },

    #[serde(rename_all = "camelCase")]
    UndoTextDocument {
        session_id: SessionId,
        document_id: String,
    },

    #[serde(rename_all = "camelCase")]
    RedoTextDocument {
        session_id: SessionId,
        document_id: String,
    },

    #[serde(rename_all = "camelCase")]
    SaveTextDocument {
        session_id: SessionId,
        document_id: String,
        mode: TextDocumentSaveMode,
    },

    #[serde(rename_all = "camelCase")]
    CloseTextDocument {
        session_id: SessionId,
        document_id: String,
    },

    #[serde(rename_all = "camelCase")]
    UpdatePcAccessTransport {
        session_id: SessionId,
        settings: PcAccessTransportSettings,
    },

    #[serde(rename_all = "camelCase")]
    ResetPcAccessTransport {
        session_id: SessionId,
    },

    #[serde(rename_all = "camelCase")]
    ListPendingPcPairings {
        session_id: SessionId,
    },

    #[serde(rename_all = "camelCase")]
    ApprovePcPairing {
        session_id: SessionId,
        challenge_id: String,
        #[serde(default)]
        verification_nonce: Option<String>,
        #[serde(default)]
        observed_cert_sha256: Option<String>,
        #[serde(default)]
        client_label: Option<String>,
    },

    #[serde(rename_all = "camelCase")]
    RejectPcPairing {
        session_id: SessionId,
        challenge_id: String,
    },

    #[serde(rename_all = "camelCase")]
    ListPcSessions {
        session_id: SessionId,
    },

    #[serde(rename_all = "camelCase")]
    RevokePcSession {
        session_id: SessionId,
        target_session_id: SessionId,
    },

    #[serde(rename_all = "camelCase")]
    RevokeAllPcSessions {
        session_id: SessionId,
    },

    #[serde(rename_all = "camelCase")]
    Session {
        session_id: SessionId,
        action: SessionAction,
    },

    #[serde(rename_all = "camelCase")]
    DrainSessionEvents {
        session_id: SessionId,
    },

    #[serde(rename_all = "camelCase")]
    ListDirectoryRange {
        session_id: SessionId,
        tab_id: TabId,
        path: String,
        range: DirectoryRange,
    },

    #[serde(rename_all = "camelCase")]
    InspectDirectoryEntries {
        session_id: SessionId,
        tab_id: TabId,
        paths: Vec<String>,
    },

    #[serde(rename_all = "camelCase")]
    LoadEntryThumbnail {
        session_id: SessionId,
        tab_id: TabId,
        path: String,
        max_size: u32,
    },
}

impl CoreCommand {
    #[must_use]
    pub fn directory_page<'a>(&self, event: &'a CoreEvent) -> Option<&'a DirectoryPage> {
        let Self::ListDirectoryRange {
            session_id,
            tab_id,
            path,
            range,
        } = self
        else {
            return None;
        };
        let CoreEvent::DirectoryRangeListed {
            session_id: owner,
            tab_id: tab,
            path: folder,
            page,
        } = event
        else {
            return None;
        };
        let end = range.offset.saturating_add(range.limit).min(page.total);
        (owner == session_id
            && tab == tab_id
            && folder == path
            && range.is_valid()
            && page.offset == range.offset
            && range.offset <= page.total
            && page.entries.len() == (end - range.offset) as usize
            && page.next_offset == (end < page.total).then_some(end)
            && !page.revision.is_empty()
            && range
                .revision
                .as_ref()
                .is_none_or(|rev| *rev == page.revision))
        .then_some(page)
    }

    #[must_use]
    pub const fn session_id(&self) -> Option<&SessionId> {
        match self {
            Self::GetContractVersion => None,
            Self::Session { session_id, .. }
            | Self::ListVolumes { session_id }
            | Self::DrainSessionEvents { session_id }
            | Self::OpenTab { session_id, .. }
            | Self::CloseTab { session_id, .. }
            | Self::ListDirectory { session_id, .. }
            | Self::ListDirectoryRange { session_id, .. }
            | Self::InspectDirectoryEntries { session_id, .. }
            | Self::LoadEntryThumbnail { session_id, .. }
            | Self::CreateFile { session_id, .. }
            | Self::CreateDirectory { session_id, .. }
            | Self::RenameEntry { session_id, .. }
            | Self::SetClipboard { session_id, .. }
            | Self::GetClipboard { session_id }
            | Self::RemoveClipboardEntry { session_id, .. }
            | Self::ClearClipboard { session_id }
            | Self::CopyEntries { session_id, .. }
            | Self::MoveEntries { session_id, .. }
            | Self::PasteClipboard { session_id, .. }
            | Self::MoveToTrash { session_id, .. }
            | Self::ListTrash { session_id }
            | Self::RestoreFromTrash { session_id, .. }
            | Self::DeleteTrashItemPermanently { session_id, .. }
            | Self::EmptyTrash { session_id }
            | Self::ResolveConflict { session_id, .. }
            | Self::CancelConflict { session_id, .. }
            | Self::InspectImage { session_id, .. }
            | Self::LoadImagePreview { session_id, .. }
            | Self::LoadImageAnimation { session_id, .. }
            | Self::RotateImage { session_id, .. }
            | Self::ResolveImageSiblings { session_id, .. }
            | Self::StepImageSibling { session_id, .. }
            | Self::OpenTextDocument { session_id, .. }
            | Self::GetTextDocument { session_id, .. }
            | Self::ReadTextWindow { session_id, .. }
            | Self::UpdateTextDocument { session_id, .. }
            | Self::UndoTextDocument { session_id, .. }
            | Self::RedoTextDocument { session_id, .. }
            | Self::SaveTextDocument { session_id, .. }
            | Self::CloseTextDocument { session_id, .. }
            | Self::UpdatePcAccessTransport { session_id, .. }
            | Self::ResetPcAccessTransport { session_id }
            | Self::ListPendingPcPairings { session_id }
            | Self::ApprovePcPairing { session_id, .. }
            | Self::RejectPcPairing { session_id, .. }
            | Self::ListPcSessions { session_id }
            | Self::RevokePcSession { session_id, .. }
            | Self::RevokeAllPcSessions { session_id } => Some(session_id),
        }
    }

    #[must_use]
    pub const fn is_phone_pc_management(&self) -> bool {
        matches!(
            self,
            Self::ListPendingPcPairings { .. }
                | Self::ApprovePcPairing { .. }
                | Self::RejectPcPairing { .. }
                | Self::ListPcSessions { .. }
                | Self::RevokePcSession { .. }
                | Self::RevokeAllPcSessions { .. }
        )
    }

    #[must_use]
    pub const fn is_state_mutating(&self) -> bool {
        match self {
            Self::GetContractVersion
            | Self::ListVolumes { .. }
            | Self::DrainSessionEvents { .. }
            | Self::ListDirectory { .. }
            | Self::ListDirectoryRange { .. }
            | Self::InspectDirectoryEntries { .. }
            | Self::LoadEntryThumbnail { .. }
            | Self::GetClipboard { .. }
            | Self::ListTrash { .. }
            | Self::InspectImage { .. }
            | Self::LoadImagePreview { .. }
            | Self::LoadImageAnimation { .. }
            | Self::ResolveImageSiblings { .. }
            | Self::GetTextDocument { .. }
            | Self::ListPendingPcPairings { .. }
            | Self::ListPcSessions { .. } => false,
            Self::Session { action, .. } => !matches!(action, SessionAction::GetSnapshot),
            _ => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PendingPcPairingInfo {
    pub challenge_id: String,
    pub client_label: String,
    pub transport_mode: TransportSecurityMode,
    pub verification_code: Option<String>,
    pub created_at_unix_secs: u64,
    pub expires_at_unix_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PcSessionInfo {
    pub session_id: SessionId,
    pub client_label: String,
    pub transport_mode: TransportSecurityMode,
    pub created_at_unix_secs: u64,
    pub last_heartbeat_unix_secs: u64,
    pub ws_connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CoreEvent {
    #[serde(rename_all = "camelCase")]
    ContractVersionReported {
        version: ContractVersion,
    },

    #[serde(rename_all = "camelCase")]
    VolumesListed {
        session_id: SessionId,
        volumes: Vec<StorageVolumeInfo>,
        active_volume_id: VolumeId,
    },

    #[serde(rename_all = "camelCase")]
    TabOpened {
        session_id: SessionId,
        tab_id: TabId,
        path: String,
    },

    #[serde(rename_all = "camelCase")]
    TabClosed {
        session_id: SessionId,
        tab_id: TabId,
    },

    #[serde(rename_all = "camelCase")]
    DirectoryListed {
        session_id: SessionId,
        tab_id: TabId,
        path: String,
        entries: Vec<StorageEntryMetadata>,
    },

    #[serde(rename_all = "camelCase")]
    EntryCreated {
        session_id: SessionId,
        entry: StorageEntryMetadata,
    },

    #[serde(rename_all = "camelCase")]
    EntryRenamed {
        session_id: SessionId,
        from_path: String,
        entry: StorageEntryMetadata,
    },

    #[serde(rename_all = "camelCase")]
    ClipboardUpdated {
        session_id: SessionId,
        clipboard: Option<SessionClipboard>,
    },

    #[serde(rename_all = "camelCase")]
    TransferCompleted {
        session_id: SessionId,
        operation: ConflictOperation,
        entries: Vec<TransferEntryOutcome>,
        applied_to_all_policy: Option<ConflictPolicy>,
    },

    #[serde(rename_all = "camelCase")]
    TrashItemsMoved {
        session_id: SessionId,
        items: Vec<TrashItemMetadata>,
    },

    #[serde(rename_all = "camelCase")]
    TrashListed {
        session_id: SessionId,
        items: Vec<TrashItemMetadata>,
    },

    #[serde(rename_all = "camelCase")]
    TrashRestored {
        session_id: SessionId,
        entries: Vec<RestoreEntryOutcome>,
        applied_to_all_policy: Option<ConflictPolicy>,
    },

    #[serde(rename_all = "camelCase")]
    TrashItemDeletedPermanently {
        session_id: SessionId,
        item_id: TrashItemId,
    },

    #[serde(rename_all = "camelCase")]
    TrashEmptied {
        session_id: SessionId,
        removed_count: u64,
    },

    #[serde(rename_all = "camelCase")]
    ConflictRequired {
        session_id: SessionId,
        conflict_id: String,
        prompt: ConflictPrompt,
        completed_count: u64,
        remaining_items: u64,
    },

    #[serde(rename_all = "camelCase")]
    ConflictCancelled {
        session_id: SessionId,
        conflict_id: String,
        operation: ConflictOperation,
        completed_count: u64,
        cancelled_items: u64,
    },

    #[serde(rename_all = "camelCase")]
    ImageInspected {
        session_id: SessionId,
        metadata: ImageMetadata,
    },

    #[serde(rename_all = "camelCase")]
    ImagePreviewLoaded {
        session_id: SessionId,
        relative_path: String,
        preview: ImagePreview,
        cache_hit: bool,
    },

    #[serde(rename_all = "camelCase")]
    ImageAnimationLoaded {
        session_id: SessionId,
        relative_path: String,
        animation: ImageAnimation,
    },

    #[serde(rename_all = "camelCase")]
    ImageRotated {
        session_id: SessionId,
        report: ImageRotationReport,
    },

    #[serde(rename_all = "camelCase")]
    ImageSiblingsResolved {
        session_id: SessionId,
        siblings: ImageSiblings,
    },

    #[serde(rename_all = "camelCase")]
    ImageSiblingStepped {
        session_id: SessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_path: Option<String>,
        siblings: ImageSiblings,
    },

    #[serde(rename_all = "camelCase")]
    TextDocumentOpened {
        session_id: SessionId,
        outcome: OpenedTextDocument,
    },

    #[serde(rename_all = "camelCase")]
    TextWindowRead {
        session_id: SessionId,
        window: TextWindow,
    },

    #[serde(rename_all = "camelCase")]
    TextDocumentUpdated {
        session_id: SessionId,
        document_id: String,
        snapshot: TextEditorSnapshot,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_conflict: Option<ConflictActualState>,
    },

    #[serde(rename_all = "camelCase")]
    TextDocumentSaved {
        session_id: SessionId,
        document_id: String,
        report: TextSaveReport,
        snapshot: TextEditorSnapshot,
    },

    #[serde(rename_all = "camelCase")]
    TextDocumentExternalConflict {
        session_id: SessionId,
        document_id: String,
        relative_path: String,
        expected_revision: TextRevision,
        actual_state: ConflictActualState,
    },

    #[serde(rename_all = "camelCase")]
    TextDocumentClosed {
        session_id: SessionId,
        document_id: String,
    },

    #[serde(rename_all = "camelCase")]
    PcAccessTransportUpdated {
        session_id: SessionId,
        settings: PcAccessTransportSettings,
    },

    #[serde(rename_all = "camelCase")]
    CommandFailed {
        session_id: Option<SessionId>,
        error: ZeexError,
    },

    #[serde(rename_all = "camelCase")]
    PendingPcPairingsListed {
        session_id: SessionId,
        requests: Vec<PendingPcPairingInfo>,
    },

    #[serde(rename_all = "camelCase")]
    PcPairingApproved {
        session_id: SessionId,
        challenge_id: String,
        client_label: String,
        transport_mode: TransportSecurityMode,
    },

    #[serde(rename_all = "camelCase")]
    PcPairingRejected {
        session_id: SessionId,
        challenge_id: String,
    },

    #[serde(rename_all = "camelCase")]
    PcSessionsListed {
        session_id: SessionId,
        sessions: Vec<PcSessionInfo>,
    },

    #[serde(rename_all = "camelCase")]
    PcSessionRevoked {
        session_id: SessionId,
        target_session_id: SessionId,
        revoked: bool,
    },

    #[serde(rename_all = "camelCase")]
    AllPcSessionsRevoked {
        session_id: SessionId,
        revoked_session_ids: Vec<SessionId>,
    },

    SessionState {
        snapshot: SessionSnapshot,
    },

    BackHandled {
        snapshot: SessionSnapshot,
        outcome: BackActionOutcome,
    },

    NavigateUpHandled {
        snapshot: SessionSnapshot,
        outcome: NavigateUpOutcome,
    },

    #[serde(rename_all = "camelCase")]
    SessionEvents {
        session_id: SessionId,
        events: Vec<SessionEvent>,
    },

    #[serde(rename_all = "camelCase")]
    DirectoryRangeListed {
        session_id: SessionId,
        tab_id: TabId,
        path: String,
        page: DirectoryPage,
    },

    #[serde(rename_all = "camelCase")]
    DirectoryEntriesInspected {
        session_id: SessionId,
        tab_id: TabId,
        entries: Vec<DirectoryEntryDetails>,
    },

    #[serde(rename_all = "camelCase")]
    EntryThumbnailLoaded {
        session_id: SessionId,
        tab_id: TabId,
        thumbnail: EntryThumbnail,
        cache_hit: bool,
    },
}

fn validate_non_empty_path(path: &str) -> Result<(), ZeexError> {
    if path.trim().is_empty() {
        return Err(ZeexError::InvalidPath {
            path: path.to_owned(),
            reason: String::from("path must not be empty"),
        });
    }
    Ok(())
}

pub fn execute_seed_command(command: CoreCommand) -> Result<CoreEvent, ZeexError> {
    match command {
        CoreCommand::GetContractVersion => Ok(CoreEvent::ContractVersionReported {
            version: ContractVersion::current(),
        }),
        CoreCommand::OpenTab { session_id, path } => {
            SessionId::new(session_id.as_str())?;
            validate_non_empty_path(&path)?;
            let tab_id = TabId::new(format!("tab-{}", session_id.as_str()))?;
            Ok(CoreEvent::TabOpened {
                session_id,
                tab_id,
                path,
            })
        }
        CoreCommand::CloseTab { session_id, tab_id } => {
            SessionId::new(session_id.as_str())?;
            TabId::new(tab_id.as_str())?;
            Ok(CoreEvent::TabClosed { session_id, tab_id })
        }
        CoreCommand::ListDirectory {
            session_id,
            tab_id,
            path,
        } => {
            SessionId::new(session_id.as_str())?;
            TabId::new(tab_id.as_str())?;
            validate_non_empty_path(&path)?;
            Ok(CoreEvent::DirectoryListed {
                session_id,
                tab_id,
                path,
                entries: Vec::new(),
            })
        }
        CoreCommand::UpdatePcAccessTransport {
            session_id,
            settings,
        } => {
            SessionId::new(session_id.as_str())?;
            settings.validate()?;
            Ok(CoreEvent::PcAccessTransportUpdated {
                session_id,
                settings,
            })
        }
        CoreCommand::ResetPcAccessTransport { session_id } => {
            SessionId::new(session_id.as_str())?;
            Ok(CoreEvent::PcAccessTransportUpdated {
                session_id,
                settings: PcAccessTransportSettings::secure_default(),
            })
        }
        CoreCommand::Session { .. }
        | CoreCommand::ListVolumes { .. }
        | CoreCommand::DrainSessionEvents { .. }
        | CoreCommand::ListDirectoryRange { .. }
        | CoreCommand::InspectDirectoryEntries { .. }
        | CoreCommand::LoadEntryThumbnail { .. }
        | CoreCommand::CreateFile { .. }
        | CoreCommand::CreateDirectory { .. }
        | CoreCommand::RenameEntry { .. }
        | CoreCommand::SetClipboard { .. }
        | CoreCommand::GetClipboard { .. }
        | CoreCommand::RemoveClipboardEntry { .. }
        | CoreCommand::ClearClipboard { .. }
        | CoreCommand::CopyEntries { .. }
        | CoreCommand::MoveEntries { .. }
        | CoreCommand::PasteClipboard { .. }
        | CoreCommand::MoveToTrash { .. }
        | CoreCommand::ListTrash { .. }
        | CoreCommand::RestoreFromTrash { .. }
        | CoreCommand::DeleteTrashItemPermanently { .. }
        | CoreCommand::EmptyTrash { .. }
        | CoreCommand::ResolveConflict { .. }
        | CoreCommand::CancelConflict { .. }
        | CoreCommand::InspectImage { .. }
        | CoreCommand::LoadImagePreview { .. }
        | CoreCommand::LoadImageAnimation { .. }
        | CoreCommand::RotateImage { .. }
        | CoreCommand::ResolveImageSiblings { .. }
        | CoreCommand::StepImageSibling { .. }
        | CoreCommand::OpenTextDocument { .. }
        | CoreCommand::GetTextDocument { .. }
        | CoreCommand::ReadTextWindow { .. }
        | CoreCommand::UpdateTextDocument { .. }
        | CoreCommand::UndoTextDocument { .. }
        | CoreCommand::RedoTextDocument { .. }
        | CoreCommand::SaveTextDocument { .. }
        | CoreCommand::CloseTextDocument { .. } => Err(ZeexError::Internal {
            detail: String::from("command requires a stateful CoreRuntime bound to a StorageRoot"),
        }),
        CoreCommand::ListPendingPcPairings { .. }
        | CoreCommand::ApprovePcPairing { .. }
        | CoreCommand::RejectPcPairing { .. }
        | CoreCommand::ListPcSessions { .. }
        | CoreCommand::RevokePcSession { .. }
        | CoreCommand::RevokeAllPcSessions { .. } => Err(ZeexError::Internal {
            detail: String::from("PC access session command requires PcAccessServer"),
        }),
    }
}
