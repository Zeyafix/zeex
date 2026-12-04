use serde::{Deserialize, Serialize};
use zeex_core::{
    ContractVersion, CoreCommand, CoreEvent, CoreRuntime, PcAccessTransportSettings, ZeexError,
    execute_seed_command,
};

use crate::auth::AuthPolicy;
use crate::transport::TransportConfig;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiEnvelope<T> {
    pub contract_version: ContractVersion,
    pub data: T,
}

impl<T> ApiEnvelope<T> {
    #[must_use]
    pub const fn new(data: T) -> Self {
        Self {
            contract_version: ContractVersion::current(),
            data,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthSnapshot {
    pub status: String,
    pub contract_version: ContractVersion,
    pub transport: PcAccessTransportSettings,
    pub auth: AuthPolicy,
}

#[must_use]
pub fn health_snapshot() -> HealthSnapshot {
    HealthSnapshot {
        status: String::from("ok"),
        contract_version: ContractVersion::current(),
        transport: TransportConfig::secure_default().settings,
        auth: AuthPolicy::secure_default(),
    }
}

pub fn dispatch_command(command: CoreCommand) -> Result<CoreEvent, ZeexError> {
    execute_seed_command(command)
}

pub fn dispatch_runtime_command(
    runtime: &mut CoreRuntime,
    command: CoreCommand,
) -> Result<CoreEvent, ZeexError> {
    runtime.execute(command)
}
