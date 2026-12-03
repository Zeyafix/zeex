#![forbid(unsafe_code)]

use thiserror::Error;

#[cfg(not(target_os = "android"))]
pub mod bindgen;

uniffi::setup_scaffolding!();

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Record)]
pub struct ContractVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl From<zeex_core::ContractVersion> for ContractVersion {
    fn from(value: zeex_core::ContractVersion) -> Self {
        let zeex_core::ContractVersion {
            major,
            minor,
            patch,
        } = value;
        Self {
            major,
            minor,
            patch,
        }
    }
}

impl From<ContractVersion> for zeex_core::ContractVersion {
    fn from(value: ContractVersion) -> Self {
        let ContractVersion {
            major,
            minor,
            patch,
        } = value;
        Self {
            major,
            minor,
            patch,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct SessionId {
    pub value: String,
}

impl From<zeex_core::SessionId> for SessionId {
    fn from(id: zeex_core::SessionId) -> Self {
        Self {
            value: id.into_inner(),
        }
    }
}

impl TryFrom<SessionId> for zeex_core::SessionId {
    type Error = ZeexError;

    fn try_from(id: SessionId) -> Result<Self, Self::Error> {
        zeex_core::SessionId::new(id.value).map_err(ZeexError::from)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct TabId {
    pub value: String,
}

impl From<zeex_core::TabId> for TabId {
    fn from(id: zeex_core::TabId) -> Self {
        Self {
            value: id.into_inner(),
        }
    }
}

impl TryFrom<TabId> for zeex_core::TabId {
    type Error = ZeexError;

    fn try_from(id: TabId) -> Result<Self, Self::Error> {
        zeex_core::TabId::new(id.value).map_err(ZeexError::from)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum StorageEntryKind {
    File,
    Directory,
    Symlink,
}

impl From<zeex_core::StorageEntryKind> for StorageEntryKind {
    fn from(value: zeex_core::StorageEntryKind) -> Self {
        match value {
            zeex_core::StorageEntryKind::File => Self::File,
            zeex_core::StorageEntryKind::Directory => Self::Directory,
            zeex_core::StorageEntryKind::Symlink => Self::Symlink,
        }
    }
}

impl From<StorageEntryKind> for zeex_core::StorageEntryKind {
    fn from(value: StorageEntryKind) -> Self {
        match value {
            StorageEntryKind::File => Self::File,
            StorageEntryKind::Directory => Self::Directory,
            StorageEntryKind::Symlink => Self::Symlink,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum ConflictPolicy {
    Overwrite,
    Skip,
    Rename,
}

impl From<zeex_core::ConflictPolicy> for ConflictPolicy {
    fn from(value: zeex_core::ConflictPolicy) -> Self {
        match value {
            zeex_core::ConflictPolicy::Overwrite => Self::Overwrite,
            zeex_core::ConflictPolicy::Skip => Self::Skip,
            zeex_core::ConflictPolicy::Rename => Self::Rename,
        }
    }
}

impl From<ConflictPolicy> for zeex_core::ConflictPolicy {
    fn from(value: ConflictPolicy) -> Self {
        match value {
            ConflictPolicy::Overwrite => Self::Overwrite,
            ConflictPolicy::Skip => Self::Skip,
            ConflictPolicy::Rename => Self::Rename,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Record)]
pub struct ConflictResolution {
    pub policy: ConflictPolicy,
    pub apply_to_all: bool,
}

impl From<zeex_core::ConflictResolution> for ConflictResolution {
    fn from(value: zeex_core::ConflictResolution) -> Self {
        let zeex_core::ConflictResolution {
            policy,
            apply_to_all,
        } = value;
        Self {
            policy: ConflictPolicy::from(policy),
            apply_to_all,
        }
    }
}

impl From<ConflictResolution> for zeex_core::ConflictResolution {
    fn from(value: ConflictResolution) -> Self {
        let ConflictResolution {
            policy,
            apply_to_all,
        } = value;
        Self {
            policy: zeex_core::ConflictPolicy::from(policy),
            apply_to_all,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum TransportSecurityMode {
    Tls,
    HttpTrustedNetwork,
}

impl From<zeex_core::TransportSecurityMode> for TransportSecurityMode {
    fn from(value: zeex_core::TransportSecurityMode) -> Self {
        match value {
            zeex_core::TransportSecurityMode::Tls => Self::Tls,
            zeex_core::TransportSecurityMode::HttpTrustedNetwork => Self::HttpTrustedNetwork,
        }
    }
}

impl From<TransportSecurityMode> for zeex_core::TransportSecurityMode {
    fn from(value: TransportSecurityMode) -> Self {
        match value {
            TransportSecurityMode::Tls => Self::Tls,
            TransportSecurityMode::HttpTrustedNetwork => Self::HttpTrustedNetwork,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct PcAccessTransportSettings {
    pub security_mode: TransportSecurityMode,
    pub bind_host: String,
    pub port: u16,
    pub allow_http_override_acknowledged: bool,
    pub auto_reset_http_to_tls_on_disable: bool,
    pub auto_reset_http_to_tls_on_network_change: bool,
}

impl From<zeex_core::PcAccessTransportSettings> for PcAccessTransportSettings {
    fn from(value: zeex_core::PcAccessTransportSettings) -> Self {
        let zeex_core::PcAccessTransportSettings {
            security_mode,
            bind_host,
            port,
            allow_http_override_acknowledged,
            auto_reset_http_to_tls_on_disable,
            auto_reset_http_to_tls_on_network_change,
        } = value;
        Self {
            security_mode: TransportSecurityMode::from(security_mode),
            bind_host,
            port,
            allow_http_override_acknowledged,
            auto_reset_http_to_tls_on_disable,
            auto_reset_http_to_tls_on_network_change,
        }
    }
}

impl From<PcAccessTransportSettings> for zeex_core::PcAccessTransportSettings {
    fn from(value: PcAccessTransportSettings) -> Self {
        let PcAccessTransportSettings {
            security_mode,
            bind_host,
            port,
            allow_http_override_acknowledged,
            auto_reset_http_to_tls_on_disable,
            auto_reset_http_to_tls_on_network_change,
        } = value;
        Self {
            security_mode: zeex_core::TransportSecurityMode::from(security_mode),
            bind_host,
            port,
            allow_http_override_acknowledged,
            auto_reset_http_to_tls_on_disable,
            auto_reset_http_to_tls_on_network_change,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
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

impl From<zeex_core::ContextAction> for ContextAction {
    fn from(value: zeex_core::ContextAction) -> Self {
        match value {
            zeex_core::ContextAction::Open => Self::Open,
            zeex_core::ContextAction::CreateDirectory => Self::CreateDirectory,
            zeex_core::ContextAction::CreateFile => Self::CreateFile,
            zeex_core::ContextAction::Copy => Self::Copy,
            zeex_core::ContextAction::Move => Self::Move,
            zeex_core::ContextAction::Rename => Self::Rename,
            zeex_core::ContextAction::Delete => Self::Delete,
            zeex_core::ContextAction::EditText => Self::EditText,
            zeex_core::ContextAction::EditImage => Self::EditImage,
            zeex_core::ContextAction::OpenInNewTab => Self::OpenInNewTab,
            zeex_core::ContextAction::CloseTab => Self::CloseTab,
            zeex_core::ContextAction::Restore => Self::Restore,
        }
    }
}

impl From<ContextAction> for zeex_core::ContextAction {
    fn from(value: ContextAction) -> Self {
        match value {
            ContextAction::Open => Self::Open,
            ContextAction::CreateDirectory => Self::CreateDirectory,
            ContextAction::CreateFile => Self::CreateFile,
            ContextAction::Copy => Self::Copy,
            ContextAction::Move => Self::Move,
            ContextAction::Rename => Self::Rename,
            ContextAction::Delete => Self::Delete,
            ContextAction::EditText => Self::EditText,
            ContextAction::EditImage => Self::EditImage,
            ContextAction::OpenInNewTab => Self::OpenInNewTab,
            ContextAction::CloseTab => Self::CloseTab,
            ContextAction::Restore => Self::Restore,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Error, uniffi::Error)]
pub enum ZeexError {
    #[error("invalid identifier for {field}: {reason}")]
    InvalidIdentifier { field: String, reason: String },

    #[error("invalid path {path}: {reason}")]
    InvalidPath { path: String, reason: String },

    #[error("path not found: {path}")]
    NotFound { path: String },

    #[error("path already exists: {path}")]
    AlreadyExists { path: String },

    #[error("permission denied: {path}")]
    PermissionDenied { path: String },

    #[error("conflict at {path} with policy {policy:?}")]
    Conflict {
        path: String,
        policy: ConflictPolicy,
    },

    #[error("unsupported context action: {action:?}")]
    UnsupportedAction { action: ContextAction },

    #[error("transport security violation for {mode:?}: {reason}")]
    TransportSecurityViolation {
        mode: TransportSecurityMode,
        reason: String,
    },

    #[error("internal error: {detail}")]
    Internal { detail: String },
}

impl From<zeex_core::ZeexError> for ZeexError {
    fn from(value: zeex_core::ZeexError) -> Self {
        match value {
            zeex_core::ZeexError::InvalidIdentifier { field, reason } => {
                Self::InvalidIdentifier { field, reason }
            }
            zeex_core::ZeexError::InvalidPath { path, reason } => {
                Self::InvalidPath { path, reason }
            }
            zeex_core::ZeexError::NotFound { path } => Self::NotFound { path },
            zeex_core::ZeexError::AlreadyExists { path } => Self::AlreadyExists { path },
            zeex_core::ZeexError::PermissionDenied { path } => Self::PermissionDenied { path },
            zeex_core::ZeexError::Conflict { path, policy } => Self::Conflict {
                path,
                policy: ConflictPolicy::from(policy),
            },
            zeex_core::ZeexError::UnsupportedAction { action } => Self::UnsupportedAction {
                action: ContextAction::from(action),
            },
            zeex_core::ZeexError::TransportSecurityViolation { mode, reason } => {
                Self::TransportSecurityViolation {
                    mode: TransportSecurityMode::from(mode),
                    reason,
                }
            }
            zeex_core::ZeexError::Internal { detail } => Self::Internal { detail },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CoreCommand {
    GetContractVersion,
    OpenTab {
        session_id: SessionId,
        path: String,
    },
    CloseTab {
        session_id: SessionId,
        tab_id: TabId,
    },
    ListDirectory {
        session_id: SessionId,
        tab_id: TabId,
        path: String,
    },
    ResolveConflict {
        session_id: SessionId,
        resolution: ConflictResolution,
    },
    UpdatePcAccessTransport {
        session_id: SessionId,
        settings: PcAccessTransportSettings,
    },
    ResetPcAccessTransport {
        session_id: SessionId,
    },
}

impl TryFrom<CoreCommand> for zeex_core::CoreCommand {
    type Error = ZeexError;

    fn try_from(value: CoreCommand) -> Result<Self, Self::Error> {
        match value {
            CoreCommand::GetContractVersion => Ok(Self::GetContractVersion),
            CoreCommand::OpenTab { session_id, path } => Ok(Self::OpenTab {
                session_id: zeex_core::SessionId::try_from(session_id)?,
                path,
            }),
            CoreCommand::CloseTab { session_id, tab_id } => Ok(Self::CloseTab {
                session_id: zeex_core::SessionId::try_from(session_id)?,
                tab_id: zeex_core::TabId::try_from(tab_id)?,
            }),
            CoreCommand::ListDirectory {
                session_id,
                tab_id,
                path,
            } => Ok(Self::ListDirectory {
                session_id: zeex_core::SessionId::try_from(session_id)?,
                tab_id: zeex_core::TabId::try_from(tab_id)?,
                path,
            }),
            CoreCommand::ResolveConflict {
                session_id,
                resolution,
            } => Ok(Self::ResolveConflict {
                session_id: zeex_core::SessionId::try_from(session_id)?,
                resolution: zeex_core::ConflictResolution::from(resolution),
            }),
            CoreCommand::UpdatePcAccessTransport {
                session_id,
                settings,
            } => Ok(Self::UpdatePcAccessTransport {
                session_id: zeex_core::SessionId::try_from(session_id)?,
                settings: zeex_core::PcAccessTransportSettings::from(settings),
            }),
            CoreCommand::ResetPcAccessTransport { session_id } => {
                Ok(Self::ResetPcAccessTransport {
                    session_id: zeex_core::SessionId::try_from(session_id)?,
                })
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CoreEvent {
    ContractVersionReported {
        version: ContractVersion,
    },
    TabOpened {
        session_id: SessionId,
        tab_id: TabId,
        path: String,
    },
    TabClosed {
        session_id: SessionId,
        tab_id: TabId,
    },
    DirectoryListed {
        session_id: SessionId,
        tab_id: TabId,
        path: String,
        entry_kinds: Vec<StorageEntryKind>,
    },
    ConflictResolved {
        session_id: SessionId,
        resolution: ConflictResolution,
    },
    PcAccessTransportUpdated {
        session_id: SessionId,
        settings: PcAccessTransportSettings,
    },
    CommandFailed {
        session_id: Option<SessionId>,
        error: ZeexError,
    },
}

impl From<zeex_core::CoreEvent> for CoreEvent {
    fn from(value: zeex_core::CoreEvent) -> Self {
        match value {
            zeex_core::CoreEvent::ContractVersionReported { version } => {
                Self::ContractVersionReported {
                    version: ContractVersion::from(version),
                }
            }
            zeex_core::CoreEvent::TabOpened {
                session_id,
                tab_id,
                path,
            } => Self::TabOpened {
                session_id: SessionId::from(session_id),
                tab_id: TabId::from(tab_id),
                path,
            },
            zeex_core::CoreEvent::TabClosed { session_id, tab_id } => Self::TabClosed {
                session_id: SessionId::from(session_id),
                tab_id: TabId::from(tab_id),
            },
            zeex_core::CoreEvent::DirectoryListed {
                session_id,
                tab_id,
                path,
                entry_kinds,
            } => Self::DirectoryListed {
                session_id: SessionId::from(session_id),
                tab_id: TabId::from(tab_id),
                path,
                entry_kinds: entry_kinds
                    .into_iter()
                    .map(StorageEntryKind::from)
                    .collect(),
            },
            zeex_core::CoreEvent::ConflictResolved {
                session_id,
                resolution,
            } => Self::ConflictResolved {
                session_id: SessionId::from(session_id),
                resolution: ConflictResolution::from(resolution),
            },
            zeex_core::CoreEvent::PcAccessTransportUpdated {
                session_id,
                settings,
            } => Self::PcAccessTransportUpdated {
                session_id: SessionId::from(session_id),
                settings: PcAccessTransportSettings::from(settings),
            },
            zeex_core::CoreEvent::CommandFailed { session_id, error } => Self::CommandFailed {
                session_id: session_id.map(SessionId::from),
                error: ZeexError::from(error),
            },
        }
    }
}

#[must_use]
#[uniffi::export]
pub fn contract_version() -> ContractVersion {
    ContractVersion::from(zeex_core::ContractVersion::current())
}

#[must_use]
#[uniffi::export]
pub fn default_pc_access_transport_settings() -> PcAccessTransportSettings {
    PcAccessTransportSettings::from(zeex_core::PcAccessTransportSettings::secure_default())
}

#[uniffi::export]
pub fn validate_pc_access_transport_settings(
    settings: PcAccessTransportSettings,
) -> Result<(), ZeexError> {
    let core_settings = zeex_core::PcAccessTransportSettings::from(settings);
    core_settings.validate().map_err(ZeexError::from)
}

#[uniffi::export]
pub fn dispatch_core_command(command: CoreCommand) -> Result<CoreEvent, ZeexError> {
    let core_command = zeex_core::CoreCommand::try_from(command)?;
    zeex_core::execute_seed_command(core_command)
        .map(CoreEvent::from)
        .map_err(ZeexError::from)
}
