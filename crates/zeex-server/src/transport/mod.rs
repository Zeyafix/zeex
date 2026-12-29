pub mod controller;
pub mod perimeter;
pub mod tls;

use zeex_core::{PcAccessTransportSettings, ZeexError};

pub use controller::{NetworkIdentity, TransportController, TransportError, TransportTransition};
pub use perimeter::{
    LocalBindHost, PerimeterPolicy, PerimeterViolation, is_local_interface_ip, validate_bind_host,
};
pub use tls::{
    CA_CERT_FILE_NAME, CA_KEY_FILE_NAME, LeafCertificateUpdate, TlsCertificateManager, TlsError,
    default_crypto_provider, sha256_fingerprint,
};

pub fn validate_transport_settings(settings: &PcAccessTransportSettings) -> Result<(), ZeexError> {
    settings.validate()?;
    PerimeterPolicy::from_settings(settings).map_err(|violation| {
        ZeexError::TransportSecurityViolation {
            mode: settings.security_mode,
            reason: violation.to_string(),
        }
    })?;
    Ok(())
}
