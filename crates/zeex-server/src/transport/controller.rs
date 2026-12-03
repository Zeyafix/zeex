use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;

use rustls::ServerConfig;
use thiserror::Error;
use zeex_core::{PcAccessTransportSettings, SessionId, TransportSecurityMode, ZeexError};

use crate::auth::PcAuthManager;
use crate::transport::perimeter::{PerimeterPolicy, PerimeterViolation, is_local_interface_ip};
use crate::transport::tls::{TlsCertificateManager, TlsError};

#[derive(Debug, Error)]
pub enum TransportError {
    #[error(transparent)]
    Core(#[from] ZeexError),

    #[error(transparent)]
    Perimeter(#[from] PerimeterViolation),

    #[error(transparent)]
    Tls(#[from] TlsError),

    #[error("network identity key must not be empty")]
    EmptyNetworkKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkIdentity {
    pub network_key: String,
    pub local_ips: Vec<IpAddr>,
}

impl NetworkIdentity {
    pub fn new(
        network_key: impl Into<String>,
        local_ips: Vec<IpAddr>,
    ) -> Result<Self, TransportError> {
        let identity = Self {
            network_key: network_key.into(),
            local_ips,
        };
        identity.validate()?;
        Ok(identity)
    }

    pub fn validate(&self) -> Result<(), TransportError> {
        if self.network_key.trim().is_empty() {
            return Err(TransportError::EmptyNetworkKey);
        }
        for &ip in &self.local_ips {
            if !is_local_interface_ip(ip) {
                return Err(TransportError::Perimeter(
                    PerimeterViolation::DisallowedLocalIp { ip },
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportTransition {
    pub settings: PcAccessTransportSettings,
    pub enabled: bool,
    pub effective_mode: TransportSecurityMode,
    pub revoked_http_sessions: bool,
    pub revoked_http_session_ids: Vec<SessionId>,
    pub certificate_reissued: bool,
    pub leaf_fingerprint_sha256: Option<String>,
}

#[derive(Debug)]
pub struct TransportController {
    settings: PcAccessTransportSettings,
    enabled: bool,
    active_network: Option<NetworkIdentity>,
    http_authorized_network_key: Option<String>,
    tls_manager: TlsCertificateManager,
}

impl TransportController {
    #[must_use]
    pub fn new(tls_manager: TlsCertificateManager) -> Self {
        Self {
            settings: PcAccessTransportSettings::secure_default(),
            enabled: false,
            active_network: None,
            http_authorized_network_key: None,
            tls_manager,
        }
    }

    pub fn with_state_dir(state_dir: impl Into<PathBuf>) -> Result<Self, TransportError> {
        let tls_manager = TlsCertificateManager::load_or_create(state_dir)?;
        Ok(Self::new(tls_manager))
    }

    #[must_use]
    pub fn settings(&self) -> &PcAccessTransportSettings {
        &self.settings
    }

    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    #[must_use]
    pub const fn effective_mode(&self) -> TransportSecurityMode {
        self.settings.security_mode
    }

    #[must_use]
    pub fn active_network(&self) -> Option<&NetworkIdentity> {
        self.active_network.as_ref()
    }

    #[must_use]
    pub fn tls_manager(&self) -> &TlsCertificateManager {
        &self.tls_manager
    }

    #[must_use]
    pub fn server_config(&self) -> Option<Arc<ServerConfig>> {
        if self.enabled && self.settings.security_mode == TransportSecurityMode::Tls {
            self.tls_manager.server_config()
        } else {
            None
        }
    }

    pub fn perimeter_policy(&self) -> Result<PerimeterPolicy, TransportError> {
        let local_ips = self
            .active_network
            .as_ref()
            .map_or(&[][..], |network| network.local_ips.as_slice());
        PerimeterPolicy::from_settings_with_local_ips(&self.settings, local_ips)
            .map_err(TransportError::from)
    }

    pub(crate) fn set_ephemeral_port(&mut self, port: u16) -> Result<(), TransportError> {
        if port == 0 {
            return Err(TransportError::Perimeter(PerimeterViolation::InvalidPort));
        }
        self.settings.port = port;
        Ok(())
    }

    pub fn enable(
        &mut self,
        network: NetworkIdentity,
        auth: &mut PcAuthManager,
    ) -> Result<TransportTransition, TransportError> {
        network.validate()?;
        self.settings.validate()?;
        let _ = PerimeterPolicy::from_settings_with_local_ips(&self.settings, &network.local_ips)?;

        let auto_reset = self.settings.security_mode == TransportSecurityMode::HttpTrustedNetwork
            && self.settings.auto_reset_http_to_tls_on_network_change
            && self
                .http_authorized_network_key
                .as_ref()
                .is_some_and(|authorized_key| *authorized_key != network.network_key);

        let target_mode = if auto_reset {
            TransportSecurityMode::Tls
        } else {
            self.settings.security_mode
        };

        let (certificate_reissued, leaf_fingerprint_sha256) =
            if target_mode == TransportSecurityMode::Tls {
                let update = self.tls_manager.ensure_leaf_for_ips(&network.local_ips)?;
                (update.reissued, Some(update.fingerprint_sha256))
            } else {
                (false, None)
            };

        if auto_reset {
            self.settings.security_mode = TransportSecurityMode::Tls;
            self.settings.allow_http_override_acknowledged = false;
            self.http_authorized_network_key = None;
        } else if self.settings.security_mode == TransportSecurityMode::HttpTrustedNetwork {
            self.http_authorized_network_key = Some(network.network_key.clone());
        }

        let revoked_http_session_ids =
            if auto_reset || self.settings.security_mode == TransportSecurityMode::Tls {
                auth.revoke_sessions_by_transport(TransportSecurityMode::HttpTrustedNetwork)
            } else {
                Vec::new()
            };
        let revoked_http_sessions = auto_reset || !revoked_http_session_ids.is_empty();

        self.enabled = true;
        self.active_network = Some(network);

        Ok(TransportTransition {
            settings: self.settings.clone(),
            enabled: self.enabled,
            effective_mode: self.settings.security_mode,
            revoked_http_sessions,
            revoked_http_session_ids,
            certificate_reissued,
            leaf_fingerprint_sha256,
        })
    }

    pub fn disable(&mut self, auth: &mut PcAuthManager) -> TransportTransition {
        let was_enabled = self.enabled;
        let was_http = self.settings.security_mode == TransportSecurityMode::HttpTrustedNetwork;
        let auto_reset = was_http && self.settings.auto_reset_http_to_tls_on_disable;

        if auto_reset {
            self.settings.security_mode = TransportSecurityMode::Tls;
            self.settings.allow_http_override_acknowledged = false;
            self.http_authorized_network_key = None;
        }
        self.enabled = false;

        let revoked_http_session_ids =
            auth.revoke_sessions_by_transport(TransportSecurityMode::HttpTrustedNetwork);
        let revoked_http_sessions =
            auto_reset || (was_enabled && was_http) || !revoked_http_session_ids.is_empty();

        TransportTransition {
            settings: self.settings.clone(),
            enabled: self.enabled,
            effective_mode: self.settings.security_mode,
            revoked_http_sessions,
            revoked_http_session_ids,
            certificate_reissued: false,
            leaf_fingerprint_sha256: None,
        }
    }

    pub fn update_settings(
        &mut self,
        new_settings: PcAccessTransportSettings,
        auth: &mut PcAuthManager,
    ) -> Result<TransportTransition, TransportError> {
        new_settings.validate()?;
        let local_ips = self
            .active_network
            .as_ref()
            .map_or(&[][..], |network| network.local_ips.as_slice());
        let _ = PerimeterPolicy::from_settings_with_local_ips(&new_settings, local_ips)?;

        let previous_mode = self.settings.security_mode;
        let leaving_http = previous_mode == TransportSecurityMode::HttpTrustedNetwork
            && new_settings.security_mode == TransportSecurityMode::Tls;

        let (certificate_reissued, leaf_fingerprint_sha256) =
            if self.enabled && new_settings.security_mode == TransportSecurityMode::Tls {
                let update = self.tls_manager.ensure_leaf_for_ips(local_ips)?;
                (update.reissued, Some(update.fingerprint_sha256))
            } else {
                (false, None)
            };

        self.settings = new_settings;
        if self.enabled && self.settings.security_mode == TransportSecurityMode::HttpTrustedNetwork
        {
            self.http_authorized_network_key = self
                .active_network
                .as_ref()
                .map(|network| network.network_key.clone());
        } else {
            self.http_authorized_network_key = None;
        }

        let revoked_http_session_ids =
            if leaving_http || self.settings.security_mode == TransportSecurityMode::Tls {
                auth.revoke_sessions_by_transport(TransportSecurityMode::HttpTrustedNetwork)
            } else {
                Vec::new()
            };
        let revoked_http_sessions = leaving_http || !revoked_http_session_ids.is_empty();

        Ok(TransportTransition {
            settings: self.settings.clone(),
            enabled: self.enabled,
            effective_mode: self.settings.security_mode,
            revoked_http_sessions,
            revoked_http_session_ids,
            certificate_reissued,
            leaf_fingerprint_sha256,
        })
    }

    pub fn reset_to_secure_default(
        &mut self,
        auth: &mut PcAuthManager,
    ) -> Result<TransportTransition, TransportError> {
        self.update_settings(PcAccessTransportSettings::secure_default(), auth)
    }

    pub fn on_network_changed(
        &mut self,
        new_network: NetworkIdentity,
        auth: &mut PcAuthManager,
    ) -> Result<TransportTransition, TransportError> {
        new_network.validate()?;
        let _ =
            PerimeterPolicy::from_settings_with_local_ips(&self.settings, &new_network.local_ips)?;

        let network_key_changed = self
            .active_network
            .as_ref()
            .is_none_or(|current| current.network_key != new_network.network_key);

        let auto_reset_triggered = network_key_changed
            && self.settings.security_mode == TransportSecurityMode::HttpTrustedNetwork
            && self.settings.auto_reset_http_to_tls_on_network_change;

        let (certificate_reissued, leaf_fingerprint_sha256) = if auto_reset_triggered {
            let update = self
                .tls_manager
                .reissue_leaf_for_ips(&new_network.local_ips)?;
            (update.reissued, Some(update.fingerprint_sha256))
        } else if self.settings.security_mode == TransportSecurityMode::Tls {
            let update = self
                .tls_manager
                .ensure_leaf_for_ips(&new_network.local_ips)?;
            (update.reissued, Some(update.fingerprint_sha256))
        } else {
            (false, None)
        };

        if auto_reset_triggered {
            self.settings.security_mode = TransportSecurityMode::Tls;
            self.settings.allow_http_override_acknowledged = false;
            self.http_authorized_network_key = None;
        } else if self.settings.security_mode == TransportSecurityMode::HttpTrustedNetwork {
            self.http_authorized_network_key = Some(new_network.network_key.clone());
        }

        let revoked_http_session_ids =
            if auto_reset_triggered || self.settings.security_mode == TransportSecurityMode::Tls {
                auth.revoke_sessions_by_transport(TransportSecurityMode::HttpTrustedNetwork)
            } else {
                Vec::new()
            };
        let revoked_http_sessions = auto_reset_triggered || !revoked_http_session_ids.is_empty();

        self.active_network = Some(new_network);

        Ok(TransportTransition {
            settings: self.settings.clone(),
            enabled: self.enabled,
            effective_mode: self.settings.security_mode,
            revoked_http_sessions,
            revoked_http_session_ids,
            certificate_reissued,
            leaf_fingerprint_sha256,
        })
    }
}
