#![forbid(unsafe_code)]

#[cfg(not(target_os = "android"))]
pub mod bindgen;
mod pc_access;
mod runtime;

pub use pc_access::ZeexPcAccessServer;
pub use runtime::ZeexCoreRuntime;
pub use zeex_core::{
    ClipboardMode, ConflictActualState, ConflictOperation, ConflictPolicy, ConflictPrompt,
    ConflictResolution, ContextAction, ContractVersion, CopyReport, CoreCommand, CoreEvent,
    ExifOrientation, ImageChangeEvent, ImageFormat, ImageMetadata, ImagePreview,
    ImageRotationReport, JpegRotationMode, LineEndingStyle, MoveReport, OpenedTextDocument,
    PcAccessTransportSettings, PcPairingCodeSnapshot, PcSessionInfo, PreviewRequest,
    ReadOnlyTextDocument, RestoreEntryOutcome, RestoreOutcome, RotationDirection, SessionClipboard,
    SessionId, StorageEntryKind, StorageEntryMetadata, TabId, TextDocumentSaveMode,
    TextEditorSnapshot, TextRevision, TextSaveReport, TextWindow, TransferEntryOutcome,
    TransportSecurityMode, TrashItemId, TrashItemMetadata, TrashReason, ZeexError,
};

uniffi::setup_scaffolding!();
zeex_core::uniffi_reexport_scaffolding!();

#[must_use]
#[uniffi::export]
pub fn contract_version() -> ContractVersion {
    ContractVersion::current()
}

#[must_use]
#[uniffi::export]
pub fn default_pc_access_transport_settings() -> PcAccessTransportSettings {
    PcAccessTransportSettings::secure_default()
}

#[uniffi::export]
pub fn validate_pc_access_transport_settings(
    settings: &PcAccessTransportSettings,
) -> Result<(), ZeexError> {
    settings.validate()
}

#[uniffi::export]
pub fn dispatch_core_command(command: CoreCommand) -> Result<CoreEvent, ZeexError> {
    zeex_core::execute_seed_command(command)
}
