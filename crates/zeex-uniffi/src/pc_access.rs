use std::net::IpAddr;
use std::sync::Arc;

use tokio::runtime::{Builder, Runtime};
use zeex_core::{CoreCommand, CoreEvent, PcAccessTransportSettings, ZeexError};
use zeex_server::server::{PcAccessServer, server_error_to_zeex_error};
use zeex_server::transport::NetworkIdentity;

#[derive(Debug, uniffi::Object)]
pub struct ZeexPcAccessServer {
    async_runtime: Runtime,
    server: PcAccessServer,
}

#[uniffi::export]
impl ZeexPcAccessServer {
    #[uniffi::constructor]
    pub fn open(state_dir: String, storage_root: String) -> Result<Arc<Self>, ZeexError> {
        let async_runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|error| ZeexError::Internal {
                detail: format!("failed to initialize PC access async runtime: {error}"),
            })?;
        let server = PcAccessServer::with_state_and_storage_dir(state_dir, storage_root)
            .map_err(server_error_to_zeex_error)?;
        Ok(Arc::new(Self {
            async_runtime,
            server,
        }))
    }

    pub fn enable(
        &self,
        network_key: String,
        local_ips: Vec<String>,
    ) -> Result<PcAccessTransportSettings, ZeexError> {
        let network = build_network_identity(network_key, local_ips)?;
        let transition = self
            .async_runtime
            .block_on(self.server.enable(network))
            .map_err(server_error_to_zeex_error)?;
        Ok(transition.settings)
    }

    pub fn enable_ephemeral(
        &self,
        network_key: String,
        local_ips: Vec<String>,
    ) -> Result<PcAccessTransportSettings, ZeexError> {
        let network = build_network_identity(network_key, local_ips)?;
        let transition = self
            .async_runtime
            .block_on(self.server.enable_with_ephemeral_port(network))
            .map_err(server_error_to_zeex_error)?;
        Ok(transition.settings)
    }

    #[must_use]
    pub fn disable(&self) -> PcAccessTransportSettings {
        self.async_runtime.block_on(self.server.disable()).settings
    }

    pub fn on_network_changed(
        &self,
        network_key: String,
        local_ips: Vec<String>,
    ) -> Result<PcAccessTransportSettings, ZeexError> {
        let network = build_network_identity(network_key, local_ips)?;
        let transition = self
            .async_runtime
            .block_on(self.server.on_network_changed(network))
            .map_err(server_error_to_zeex_error)?;
        Ok(transition.settings)
    }

    #[must_use]
    pub fn local_addr(&self) -> Option<String> {
        self.async_runtime
            .block_on(self.server.local_addr())
            .map(|addr| addr.to_string())
    }

    #[must_use]
    pub fn ca_cert_der(&self) -> Vec<u8> {
        self.async_runtime
            .block_on(self.server.ca_cert_der())
            .as_ref()
            .to_vec()
    }

    #[must_use]
    pub fn ca_sha256_fingerprint(&self) -> String {
        self.async_runtime
            .block_on(self.server.ca_sha256_fingerprint())
    }

    #[must_use]
    pub fn leaf_sha256_fingerprint(&self) -> Option<String> {
        self.async_runtime
            .block_on(self.server.leaf_sha256_fingerprint())
    }

    pub fn execute_command(&self, command: CoreCommand) -> Result<CoreEvent, ZeexError> {
        self.async_runtime
            .block_on(self.server.execute_phone_command(command))
    }
}

impl Drop for ZeexPcAccessServer {
    fn drop(&mut self) {
        let _ = self.async_runtime.block_on(self.server.disable());
    }
}

fn build_network_identity(
    network_key: String,
    local_ips: Vec<String>,
) -> Result<NetworkIdentity, ZeexError> {
    let mut parsed_ips = Vec::with_capacity(local_ips.len());
    for raw_ip in local_ips {
        let parsed = raw_ip
            .parse::<IpAddr>()
            .map_err(|error| ZeexError::InvalidIdentifier {
                field: String::from("localIps"),
                reason: format!("invalid IP address {raw_ip}: {error}"),
            })?;
        parsed_ips.push(parsed);
    }
    NetworkIdentity::new(network_key, parsed_ips)
        .map_err(|error| server_error_to_zeex_error(error.into()))
}
