#![forbid(unsafe_code)]

use std::error::Error;

use zeex_core::{
    ContractVersion, CoreCommand, CoreEvent, PcAccessTransportSettings, SessionId,
    TransportSecurityMode, ZeexError,
};
use zeex_server::api::{ApiEnvelope, dispatch_command, health_snapshot};
use zeex_server::auth::PairingMode;
use zeex_server::transport::{TransportConfig, validate_transport_settings};

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn health_snapshot_reports_secure_defaults() {
    let snapshot = health_snapshot();
    assert_eq!(snapshot.status, "ok");
    assert_eq!(snapshot.contract_version, ContractVersion::current());
    assert_eq!(snapshot.transport.security_mode, TransportSecurityMode::Tls);
    assert!(snapshot.transport.auto_reset_http_to_tls_on_disable);
    assert!(snapshot.transport.auto_reset_http_to_tls_on_network_change);
    assert_eq!(snapshot.auth.pairing_mode, PairingMode::LanApproval);
    assert!(snapshot.auth.require_token);
}

#[test]
fn transport_config_enforces_http_acknowledgement() -> TestResult {
    let invalid = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("127.0.0.1"),
        port: 8080,
        allow_http_override_acknowledged: false,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    assert!(matches!(
        validate_transport_settings(&invalid),
        Err(ZeexError::TransportSecurityViolation { .. })
    ));
    assert!(matches!(
        TransportConfig::try_from_settings(invalid.clone()),
        Err(ZeexError::TransportSecurityViolation { .. })
    ));

    let valid = PcAccessTransportSettings {
        allow_http_override_acknowledged: true,
        ..invalid
    };
    let config = TransportConfig::try_from_settings(valid.clone())?;
    assert_eq!(config.settings, valid);
    Ok(())
}

#[test]
fn api_dispatch_handles_reversible_transport_update_and_envelope() -> TestResult {
    let session_id = SessionId::new("pc-session")?;
    let event = dispatch_command(CoreCommand::GetContractVersion)?;
    assert_eq!(
        event,
        CoreEvent::ContractVersionReported {
            version: ContractVersion::current(),
        }
    );

    let reset_event = dispatch_command(CoreCommand::ResetPcAccessTransport { session_id })?;
    let envelope = ApiEnvelope::new(reset_event);
    assert_eq!(envelope.contract_version, ContractVersion::current());
    Ok(())
}
