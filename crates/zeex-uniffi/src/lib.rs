#![forbid(unsafe_code)]

#[cfg(not(target_os = "android"))]
pub mod bindgen;

pub use zeex_core::{
    ConflictPolicy, ConflictResolution, ContextAction, ContractVersion, CoreCommand, CoreEvent,
    PcAccessTransportSettings, SessionId, StorageEntryKind, TabId, TransportSecurityMode,
    ZeexError,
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
