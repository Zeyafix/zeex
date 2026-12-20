#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::time::SystemTime;

use zeex_core::contract_export::{
    ContractExportError, JSON_SCHEMA_REL_DIR, check_contracts, write_contracts,
};
use zeex_core::{
    ConflictPolicy, ConflictResolution, ContractVersion, CoreCommand, CoreEvent,
    PcAccessTransportSettings, SessionId, TabId, TransportSecurityMode, ZeexError,
    execute_seed_command,
};

type TestResult = Result<(), Box<dyn Error>>;

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn create(repo_root: &Path, name: &str) -> Result<Self, Box<dyn Error>> {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let path = repo_root
            .join("temp")
            .join(format!("{name}-{}-{nanos}", process::id()));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn repo_root() -> Result<PathBuf, Box<dyn Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("failed to resolve workspace root")?;
    Ok(root.to_path_buf())
}

#[test]
fn contract_version_roundtrips_json() -> TestResult {
    let version = ContractVersion::current();
    let encoded = serde_json::to_string(&version)?;
    assert_eq!(encoded, r#"{"major":0,"minor":2,"patch":0}"#);
    let decoded: ContractVersion = serde_json::from_str(&encoded)?;
    assert_eq!(decoded, version);
    Ok(())
}

#[test]
fn identifiers_reject_blank_values_and_serialize_as_strings() -> TestResult {
    assert!(matches!(
        SessionId::new("   "),
        Err(ZeexError::InvalidIdentifier { .. })
    ));
    assert!(matches!(
        TabId::new(""),
        Err(ZeexError::InvalidIdentifier { .. })
    ));

    let session_id = SessionId::new("session-1")?;
    let tab_id = TabId::new("tab-1")?;
    assert_eq!(serde_json::to_string(&session_id)?, "\"session-1\"");
    assert_eq!(serde_json::to_string(&tab_id)?, "\"tab-1\"");
    Ok(())
}

#[test]
fn transport_settings_default_to_tls_and_guard_http_override() -> TestResult {
    let default_settings = PcAccessTransportSettings::secure_default();
    assert_eq!(default_settings.security_mode, TransportSecurityMode::Tls);
    assert!(!default_settings.allow_http_override_acknowledged);
    assert!(default_settings.auto_reset_http_to_tls_on_disable);
    assert!(default_settings.auto_reset_http_to_tls_on_network_change);
    default_settings.validate()?;

    let unacknowledged_http = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("192.168.1.10"),
        port: 8080,
        allow_http_override_acknowledged: false,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    assert!(matches!(
        unacknowledged_http.validate(),
        Err(ZeexError::TransportSecurityViolation {
            mode: TransportSecurityMode::HttpTrustedNetwork,
            ..
        })
    ));

    let acknowledged_http = PcAccessTransportSettings {
        allow_http_override_acknowledged: true,
        ..unacknowledged_http
    };
    acknowledged_http.validate()?;
    Ok(())
}

#[test]
fn seed_commands_support_reversible_tab_and_transport_transitions() -> TestResult {
    let session_id = SessionId::new("agent-session")?;
    let opened = execute_seed_command(CoreCommand::OpenTab {
        session_id: session_id.clone(),
        path: String::from("/storage/emulated/0"),
    })?;
    let CoreEvent::TabOpened { tab_id, .. } = opened else {
        return Err("expected TabOpened event".into());
    };

    let closed = execute_seed_command(CoreCommand::CloseTab {
        session_id: session_id.clone(),
        tab_id: tab_id.clone(),
    })?;
    assert_eq!(
        closed,
        CoreEvent::TabClosed {
            session_id: session_id.clone(),
            tab_id,
        }
    );

    let custom_transport = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("192.168.0.20"),
        port: 9090,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    let updated = execute_seed_command(CoreCommand::UpdatePcAccessTransport {
        session_id: session_id.clone(),
        settings: custom_transport.clone(),
    })?;
    assert_eq!(
        updated,
        CoreEvent::PcAccessTransportUpdated {
            session_id: session_id.clone(),
            settings: custom_transport,
        }
    );

    let reset = execute_seed_command(CoreCommand::ResetPcAccessTransport {
        session_id: session_id.clone(),
    })?;
    assert_eq!(
        reset,
        CoreEvent::PcAccessTransportUpdated {
            session_id: session_id.clone(),
            settings: PcAccessTransportSettings::secure_default(),
        }
    );

    let resolution = ConflictResolution {
        policy: ConflictPolicy::Rename,
        apply_to_all: true,
    };
    let rejected = execute_seed_command(CoreCommand::ResolveConflict {
        session_id,
        conflict_id: String::from("conflict-1"),
        resolution,
    });
    assert!(matches!(rejected, Err(ZeexError::Internal { .. })));
    Ok(())
}

#[test]
fn generated_json_schemas_have_no_drift() -> TestResult {
    let root = repo_root()?;
    check_contracts(&root)?;
    Ok(())
}

#[test]
fn drift_check_reports_outdated_missing_and_stale_schemas() -> TestResult {
    let root = repo_root()?;
    let temp_root = TempTestDir::create(&root, "zeex-core-drift")?;
    let directory = temp_root.path().join(JSON_SCHEMA_REL_DIR);
    write_contracts(temp_root.path())?;
    check_contracts(temp_root.path())?;

    let outdated = directory.join("contract-version.schema.json");
    let missing = directory.join("core-event.schema.json");
    let stale = directory.join("obsolete.schema.json");
    fs::write(&outdated, "{}\n")?;
    fs::remove_file(&missing)?;
    fs::write(&stale, "{}\n")?;

    let Err(ContractExportError::DriftDetected { differences }) = check_contracts(temp_root.path())
    else {
        return Err("expected schema drift".into());
    };
    assert_eq!(
        differences,
        vec![
            format!("outdated generated file: {}", outdated.display()),
            format!("missing generated file: {}", missing.display()),
            format!("stale generated file: {}", stale.display()),
        ]
    );
    write_contracts(temp_root.path())?;
    check_contracts(temp_root.path())?;
    Ok(())
}
