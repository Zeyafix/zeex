#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustls::version::{TLS12, TLS13};
use rustls::{
    ClientConfig, ClientConnection, ProtocolVersion, RootCertStore, ServerConfig, ServerConnection,
    StreamOwned,
};
use rustls_pki_types::{CertificateDer, ServerName};
use zeex_core::{PcAccessTransportSettings, TransportSecurityMode, ZeexError};
use zeex_server::transport::{
    CA_CERT_FILE_NAME, CA_KEY_FILE_NAME, LocalBindHost, NetworkIdentity, PerimeterPolicy,
    PerimeterViolation, TlsCertificateManager, TlsError, TransportController, TransportError,
    default_crypto_provider, is_local_interface_ip, sha256_fingerprint, validate_bind_host,
    validate_transport_settings,
};

type TestResult = Result<(), Box<dyn Error>>;

static TEMP_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn create(name: &str) -> Result<Self, Box<dyn Error>> {
        let root = repo_root()?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let sequence = TEMP_DIR_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = root
            .join("temp")
            .join(format!("{name}-{}-{nanos}-{sequence}", process::id()));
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

fn build_client_config(
    trusted_ca: CertificateDer<'static>,
    versions: &[&'static rustls::SupportedProtocolVersion],
) -> Result<Arc<ClientConfig>, Box<dyn Error>> {
    let mut roots = RootCertStore::empty();
    roots.add(trusted_ca)?;
    let config = ClientConfig::builder_with_provider(default_crypto_provider())
        .with_protocol_versions(versions)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

fn run_loopback_tls_roundtrip(
    server_config: Arc<ServerConfig>,
    client_config: Arc<ClientConfig>,
    server_name: ServerName<'static>,
) -> Result<Option<ProtocolVersion>, Box<dyn Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let addr = listener.local_addr()?;

    let server_handle = thread::spawn(move || -> Result<(), String> {
        let (stream, _) = listener.accept().map_err(|error| error.to_string())?;
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| error.to_string())?;
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| error.to_string())?;
        let connection = ServerConnection::new(server_config).map_err(|error| error.to_string())?;
        let mut tls_stream = StreamOwned::new(connection, stream);
        let mut request = [0_u8; 4];
        tls_stream
            .read_exact(&mut request)
            .map_err(|error| error.to_string())?;
        if &request != b"ping" {
            return Err(String::from("unexpected TLS request payload"));
        }
        tls_stream
            .write_all(b"pong")
            .map_err(|error| error.to_string())?;
        tls_stream.flush().map_err(|error| error.to_string())?;
        Ok(())
    });

    let client_stream = TcpStream::connect(addr)?;
    client_stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    client_stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let client_connection = ClientConnection::new(client_config, server_name)?;
    let mut tls_client = StreamOwned::new(client_connection, client_stream);

    let client_result: Result<Option<ProtocolVersion>, Box<dyn Error>> = (|| {
        tls_client.write_all(b"ping")?;
        tls_client.flush()?;
        let mut response = [0_u8; 4];
        tls_client.read_exact(&mut response)?;
        if &response != b"pong" {
            return Err("unexpected TLS response payload".into());
        }
        Ok(tls_client.conn.protocol_version())
    })();

    let server_join = server_handle.join().map_err(|_| "server thread panicked")?;

    let protocol = client_result?;
    server_join.map_err(|error| -> Box<dyn Error> { error.into() })?;
    Ok(protocol)
}

fn assert_valid_sha256_fingerprint(fingerprint: &str) {
    assert_eq!(fingerprint.len(), 95);
    let parts: Vec<&str> = fingerprint.split(':').collect();
    assert_eq!(parts.len(), 32);
    for octet in parts {
        assert_eq!(octet.len(), 2);
        assert!(
            octet
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
        );
    }
}

#[test]
fn loopback_tls_handshake_succeeds_for_localhost_loopback_and_lan_ip_with_tls13_and_tls12()
-> TestResult {
    let temp = TempTestDir::create("zeex-tls-handshake")?;
    let mut manager = TlsCertificateManager::load_or_create(temp.path())?;
    assert!(manager.ca_cert_path().exists());
    assert!(manager.ca_key_path().exists());
    assert_valid_sha256_fingerprint(manager.ca_sha256_fingerprint());

    let debug_output = format!("{manager:?}");
    assert!(!debug_output.contains("PRIVATE KEY"));

    let lan_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42));
    let leaf = manager.ensure_leaf_for_ips(&[lan_ip])?;
    assert!(leaf.reissued);
    assert_valid_sha256_fingerprint(leaf.sha256_fingerprint());
    assert!(leaf.covered_ips.contains(&IpAddr::V4(Ipv4Addr::LOCALHOST)));
    assert!(leaf.covered_ips.contains(&IpAddr::V6(Ipv6Addr::LOCALHOST)));
    assert!(leaf.covered_ips.contains(&lan_ip));

    let client_tls13 = build_client_config(manager.ca_cert_der().clone(), &[&TLS13, &TLS12])?;
    let negotiated_localhost = run_loopback_tls_roundtrip(
        Arc::clone(&leaf.server_config),
        Arc::clone(&client_tls13),
        ServerName::try_from("localhost")?,
    )?;
    assert_eq!(negotiated_localhost, Some(ProtocolVersion::TLSv1_3));

    let negotiated_loopback = run_loopback_tls_roundtrip(
        Arc::clone(&leaf.server_config),
        Arc::clone(&client_tls13),
        ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into()),
    )?;
    assert_eq!(negotiated_loopback, Some(ProtocolVersion::TLSv1_3));

    let negotiated_lan_ip = run_loopback_tls_roundtrip(
        Arc::clone(&leaf.server_config),
        Arc::clone(&client_tls13),
        ServerName::IpAddress(lan_ip.into()),
    )?;
    assert_eq!(negotiated_lan_ip, Some(ProtocolVersion::TLSv1_3));

    let client_tls12_only = build_client_config(manager.ca_cert_der().clone(), &[&TLS12])?;
    let negotiated_tls12 = run_loopback_tls_roundtrip(
        Arc::clone(&leaf.server_config),
        client_tls12_only,
        ServerName::try_from("localhost")?,
    )?;
    assert_eq!(negotiated_tls12, Some(ProtocolVersion::TLSv1_2));

    let wrong_name_result = run_loopback_tls_roundtrip(
        Arc::clone(&leaf.server_config),
        Arc::clone(&client_tls13),
        ServerName::try_from("evil.example")?,
    );
    assert!(wrong_name_result.is_err());

    let other_ca_dir = TempTestDir::create("zeex-tls-other-ca")?;
    let other_manager = TlsCertificateManager::load_or_create(other_ca_dir.path())?;
    let untrusted_client =
        build_client_config(other_manager.ca_cert_der().clone(), &[&TLS13, &TLS12])?;
    let untrusted_result = run_loopback_tls_roundtrip(
        leaf.server_config,
        untrusted_client,
        ServerName::try_from("localhost")?,
    );
    assert!(untrusted_result.is_err());

    Ok(())
}

#[test]
fn local_root_ca_persists_across_restarts_and_signs_valid_leaf_certificates() -> TestResult {
    let temp = TempTestDir::create("zeex-tls-persist")?;
    let first_manager = TlsCertificateManager::load_or_create(temp.path())?;
    let original_ca_fingerprint = first_manager.ca_sha256_fingerprint().to_owned();
    let original_ca_pem = first_manager.ca_cert_pem().to_owned();
    let original_ca_der = first_manager.ca_cert_der().clone();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let key_mode = fs::metadata(first_manager.ca_key_path())?
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(key_mode, 0o600);
        let dir_mode = fs::metadata(first_manager.state_dir())?
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
    }

    drop(first_manager);

    let mut reloaded_manager = TlsCertificateManager::load_or_create(temp.path())?;
    assert_eq!(
        reloaded_manager.ca_sha256_fingerprint(),
        original_ca_fingerprint
    );
    assert_eq!(reloaded_manager.ca_cert_pem(), original_ca_pem);

    let leaf = reloaded_manager.ensure_leaf_for_ips(&[IpAddr::V4(Ipv4Addr::new(10, 0, 0, 8))])?;
    assert!(leaf.reissued);

    let client = build_client_config(original_ca_der, &[&TLS13, &TLS12])?;
    let negotiated = run_loopback_tls_roundtrip(
        leaf.server_config,
        client,
        ServerName::IpAddress(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 8)).into()),
    )?;
    assert_eq!(negotiated, Some(ProtocolVersion::TLSv1_3));

    let rotated_fingerprint = reloaded_manager.regenerate_root_ca()?;
    assert_ne!(rotated_fingerprint, original_ca_fingerprint);
    assert!(reloaded_manager.leaf_sha256_fingerprint().is_none());

    Ok(())
}

#[test]
fn ca_loader_rejects_incomplete_or_mismatched_state() -> TestResult {
    let missing_key_dir = TempTestDir::create("zeex-tls-missing-key")?;
    let manager = TlsCertificateManager::load_or_create(missing_key_dir.path())?;
    fs::remove_file(manager.ca_key_path())?;
    drop(manager);

    assert!(matches!(
        TlsCertificateManager::load_or_create(missing_key_dir.path()),
        Err(TlsError::IncompleteCaState { .. })
    ));

    let mismatch_dir_a = TempTestDir::create("zeex-tls-mismatch-a")?;
    let mismatch_dir_b = TempTestDir::create("zeex-tls-mismatch-b")?;
    let _manager_a = TlsCertificateManager::load_or_create(mismatch_dir_a.path())?;
    let _manager_b = TlsCertificateManager::load_or_create(mismatch_dir_b.path())?;
    let foreign_key = fs::read_to_string(mismatch_dir_b.path().join(CA_KEY_FILE_NAME))?;
    fs::write(mismatch_dir_a.path().join(CA_KEY_FILE_NAME), foreign_key)?;
    assert!(mismatch_dir_a.path().join(CA_CERT_FILE_NAME).exists());

    assert!(matches!(
        TlsCertificateManager::load_or_create(mismatch_dir_a.path()),
        Err(TlsError::InvalidPersistedCa { .. })
    ));

    Ok(())
}

#[test]
fn leaf_certificate_caches_for_same_ips_and_reissues_when_local_ip_changes() -> TestResult {
    let temp = TempTestDir::create("zeex-tls-reissue")?;
    let mut manager = TlsCertificateManager::load_or_create(temp.path())?;

    let first_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 10, 11));
    let second_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 10, 25));

    let first_leaf = manager.ensure_leaf_for_ips(&[first_ip])?;
    assert!(first_leaf.reissued);
    let first_der = manager
        .active_leaf_cert_der()
        .ok_or("missing active leaf certificate DER")?;
    assert_eq!(
        sha256_fingerprint(first_der.as_ref()),
        first_leaf.fingerprint_sha256
    );
    assert_eq!(
        manager.leaf_sha256_fingerprint(),
        Some(first_leaf.fingerprint_sha256.as_str())
    );

    let cached_leaf = manager.ensure_leaf_for_ips(&[first_ip, IpAddr::V4(Ipv4Addr::LOCALHOST)])?;
    assert!(!cached_leaf.reissued);
    assert_eq!(
        cached_leaf.fingerprint_sha256,
        first_leaf.fingerprint_sha256
    );

    let reissued_leaf = manager.ensure_leaf_for_ips(&[second_ip])?;
    assert!(reissued_leaf.reissued);
    assert_ne!(
        reissued_leaf.fingerprint_sha256,
        first_leaf.fingerprint_sha256
    );
    assert!(reissued_leaf.covered_ips.contains(&second_ip));
    assert!(!reissued_leaf.covered_ips.contains(&first_ip));

    let reissued_der = manager
        .active_leaf_cert_der()
        .ok_or("missing reissued leaf certificate DER")?;
    assert_eq!(
        sha256_fingerprint(reissued_der.as_ref()),
        reissued_leaf.fingerprint_sha256
    );

    let client = build_client_config(manager.ca_cert_der().clone(), &[&TLS13, &TLS12])?;
    let valid_new_ip = run_loopback_tls_roundtrip(
        Arc::clone(&reissued_leaf.server_config),
        Arc::clone(&client),
        ServerName::IpAddress(second_ip.into()),
    )?;
    assert_eq!(valid_new_ip, Some(ProtocolVersion::TLSv1_3));

    let rejected_old_ip = run_loopback_tls_roundtrip(
        reissued_leaf.server_config,
        client,
        ServerName::IpAddress(first_ip.into()),
    );
    assert!(rejected_old_ip.is_err());

    Ok(())
}

#[test]
fn controller_enforces_http_acknowledgement_and_auto_reset_on_disable() -> TestResult {
    let temp = TempTestDir::create("zeex-controller-disable")?;
    let mut controller = TransportController::with_state_dir(temp.path())?;

    assert!(!controller.is_enabled());
    assert_eq!(controller.effective_mode(), TransportSecurityMode::Tls);
    assert!(controller.settings().auto_reset_http_to_tls_on_disable);
    assert!(
        controller
            .settings()
            .auto_reset_http_to_tls_on_network_change
    );
    assert!(controller.server_config().is_none());

    let home_network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))],
    )?;
    let enabled_tls = controller.enable(home_network.clone())?;
    assert!(enabled_tls.enabled);
    assert_eq!(enabled_tls.effective_mode, TransportSecurityMode::Tls);
    assert!(!enabled_tls.revoked_http_sessions);
    assert!(enabled_tls.certificate_reissued);
    assert!(enabled_tls.leaf_fingerprint_sha256.is_some());
    assert!(controller.server_config().is_some());

    let unacknowledged_http = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("192.168.1.20"),
        port: 8080,
        allow_http_override_acknowledged: false,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    assert!(matches!(
        controller.update_settings(unacknowledged_http.clone()),
        Err(TransportError::Core(
            ZeexError::TransportSecurityViolation {
                mode: TransportSecurityMode::HttpTrustedNetwork,
                ..
            }
        ))
    ));
    assert_eq!(controller.effective_mode(), TransportSecurityMode::Tls);

    let http_auto_reset = PcAccessTransportSettings {
        allow_http_override_acknowledged: true,
        ..unacknowledged_http
    };
    let switched_to_http = controller.update_settings(http_auto_reset)?;
    assert!(switched_to_http.enabled);
    assert_eq!(
        switched_to_http.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(!switched_to_http.revoked_http_sessions);
    assert!(controller.server_config().is_none());

    let disabled_with_reset = controller.disable();
    assert!(!disabled_with_reset.enabled);
    assert_eq!(
        disabled_with_reset.effective_mode,
        TransportSecurityMode::Tls
    );
    assert!(
        !disabled_with_reset
            .settings
            .allow_http_override_acknowledged
    );
    assert!(disabled_with_reset.revoked_http_sessions);

    Ok(())
}

#[test]
fn controller_preserves_http_when_disable_auto_reset_is_off_and_supports_reset_default()
-> TestResult {
    let temp = TempTestDir::create("zeex-controller-disable-opt-out")?;
    let mut controller = TransportController::with_state_dir(temp.path())?;
    let home_network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))],
    )?;

    let http_without_disable_reset = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("192.168.1.20"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: false,
        auto_reset_http_to_tls_on_network_change: true,
    };
    let updated_before_enable = controller.update_settings(http_without_disable_reset)?;
    assert!(!updated_before_enable.enabled);
    assert_eq!(
        updated_before_enable.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );

    let reenabled_http = controller.enable(home_network.clone())?;
    assert!(reenabled_http.enabled);
    assert_eq!(
        reenabled_http.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(!reenabled_http.revoked_http_sessions);

    let disabled_keeping_http = controller.disable();
    assert!(!disabled_keeping_http.enabled);
    assert_eq!(
        disabled_keeping_http.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(
        disabled_keeping_http
            .settings
            .allow_http_override_acknowledged
    );
    assert!(disabled_keeping_http.revoked_http_sessions);

    let reenabled_same_network = controller.enable(home_network)?;
    assert_eq!(
        reenabled_same_network.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );

    let reset_transition = controller.reset_to_secure_default()?;
    assert_eq!(reset_transition.effective_mode, TransportSecurityMode::Tls);
    assert!(reset_transition.revoked_http_sessions);
    assert!(reset_transition.leaf_fingerprint_sha256.is_some());
    assert!(controller.server_config().is_some());

    Ok(())
}

#[test]
fn controller_auto_resets_http_to_tls_and_reissues_leaf_on_network_change() -> TestResult {
    let temp = TempTestDir::create("zeex-controller-netchange")?;
    let mut controller = TransportController::with_state_dir(temp.path())?;

    let home_network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 30))],
    )?;
    let initial = controller.enable(home_network)?;
    let initial_fingerprint = initial
        .leaf_fingerprint_sha256
        .ok_or("expected initial TLS leaf fingerprint")?;

    let http_settings = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("192.168.1.30"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    let _ = controller.update_settings(http_settings)?;
    assert_eq!(
        controller.effective_mode(),
        TransportSecurityMode::HttpTrustedNetwork
    );

    let cafe_network =
        NetworkIdentity::new("wifi:cafe", vec![IpAddr::V4(Ipv4Addr::new(10, 0, 5, 14))])?;
    let changed = controller.on_network_changed(cafe_network.clone())?;
    assert!(changed.enabled);
    assert_eq!(changed.effective_mode, TransportSecurityMode::Tls);
    assert!(!changed.settings.allow_http_override_acknowledged);
    assert!(changed.revoked_http_sessions);
    assert!(changed.certificate_reissued);
    let cafe_fingerprint = changed
        .leaf_fingerprint_sha256
        .ok_or("expected reissued TLS leaf fingerprint after network change")?;
    assert_ne!(cafe_fingerprint, initial_fingerprint);
    assert!(controller.server_config().is_some());

    let duplicate_callback = controller.on_network_changed(cafe_network)?;
    assert!(!duplicate_callback.revoked_http_sessions);
    assert!(!duplicate_callback.certificate_reissued);
    assert_eq!(
        duplicate_callback.leaf_fingerprint_sha256.as_deref(),
        Some(cafe_fingerprint.as_str())
    );

    let dhcp_ip_change =
        NetworkIdentity::new("wifi:cafe", vec![IpAddr::V4(Ipv4Addr::new(10, 0, 5, 99))])?;
    let reissued_on_ip_change = controller.on_network_changed(dhcp_ip_change)?;
    assert!(!reissued_on_ip_change.revoked_http_sessions);
    assert!(reissued_on_ip_change.certificate_reissued);
    let dhcp_fingerprint = reissued_on_ip_change
        .leaf_fingerprint_sha256
        .ok_or("expected reissued TLS leaf fingerprint after IP change")?;
    assert_ne!(dhcp_fingerprint, cafe_fingerprint);

    let same_ip_other_ssid = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("10.0.5.99"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    let _ = controller.update_settings(same_ip_other_ssid)?;
    let hotel_same_ip =
        NetworkIdentity::new("wifi:hotel", vec![IpAddr::V4(Ipv4Addr::new(10, 0, 5, 99))])?;
    let hotel_reset = controller.on_network_changed(hotel_same_ip)?;
    assert_eq!(hotel_reset.effective_mode, TransportSecurityMode::Tls);
    assert!(!hotel_reset.settings.allow_http_override_acknowledged);
    assert!(hotel_reset.revoked_http_sessions);
    assert!(hotel_reset.certificate_reissued);

    let sticky_http = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("10.0.5.99"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: false,
    };
    let _ = controller.update_settings(sticky_http)?;
    let office_network = NetworkIdentity::new(
        "wifi:office",
        vec![IpAddr::V4(Ipv4Addr::new(172, 16, 0, 12))],
    )?;
    let stayed_http = controller.on_network_changed(office_network)?;
    assert_eq!(
        stayed_http.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(!stayed_http.revoked_http_sessions);
    assert!(!stayed_http.certificate_reissued);

    Ok(())
}

#[test]
fn perimeter_policy_validates_local_bind_hosts() -> TestResult {
    let allowed_ips = [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3)),
        IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(172, 31, 255, 254)),
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42)),
        IpAddr::V4(Ipv4Addr::new(169, 254, 10, 20)),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        "fd12:3456:789a::1".parse::<IpAddr>()?,
        "fe80::1".parse::<IpAddr>()?,
    ];
    for ip in allowed_ips {
        assert!(is_local_interface_ip(ip), "expected local IP {ip}");
    }

    let disallowed_ips = [
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
        IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
        IpAddr::V4(Ipv4Addr::new(172, 32, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1)),
        IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        "2001:db8::1".parse::<IpAddr>()?,
        "ff02::1".parse::<IpAddr>()?,
    ];
    for ip in disallowed_ips {
        assert!(!is_local_interface_ip(ip), "expected non-local IP {ip}");
    }

    assert_eq!(validate_bind_host("localhost")?, LocalBindHost::Localhost);
    assert_eq!(
        validate_bind_host("192.168.1.42")?,
        LocalBindHost::Ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42)))
    );
    assert_eq!(
        validate_bind_host("fd12:3456::1")?,
        LocalBindHost::Ip("fd12:3456::1".parse::<IpAddr>()?)
    );

    for bad_host in [
        "",
        "   ",
        "0.0.0.0",
        "::",
        "8.8.8.8",
        "2001:db8::1",
        "evil.example",
        "localhost.",
        "127.0.0.1:8443",
        " 127.0.0.1",
    ] {
        assert!(
            validate_bind_host(bad_host).is_err(),
            "expected bind host `{bad_host}` to be rejected"
        );
    }

    let public_settings = PcAccessTransportSettings {
        bind_host: String::from("8.8.8.8"),
        ..PcAccessTransportSettings::secure_default()
    };
    assert!(matches!(
        validate_transport_settings(&public_settings),
        Err(ZeexError::TransportSecurityViolation { .. })
    ));

    Ok(())
}

#[test]
fn perimeter_policy_blocks_dns_rebinding_host_headers() -> TestResult {
    let ula_ip = "fd12:3456::9".parse::<IpAddr>()?;
    let policy = PerimeterPolicy::with_local_ips("192.168.1.42", 8443, &[ula_ip])?;

    for allowed_host in [
        "192.168.1.42:8443",
        "127.0.0.1:8443",
        "[::1]:8443",
        "localhost:8443",
        "LOCALHOST:8443",
        "[fd12:3456::9]:8443",
    ] {
        policy.validate_host_header(Some(allowed_host))?;
    }

    assert_eq!(
        policy.validate_host_header(None),
        Err(PerimeterViolation::MissingHostHeader)
    );
    assert_eq!(
        policy.validate_host_header(Some("   ")),
        Err(PerimeterViolation::MissingHostHeader)
    );

    for blocked_host in [
        "evil.example:8443",
        "127.0.0.1.evil.example:8443",
        "192.168.1.99:8443",
        "127.0.0.1:9999",
        "localhost:8080",
        "127.0.0.1",
        "localhost",
        "::1:8443",
        "localhost@evil.example:8443",
        "127.0.0.1:08443",
        "127.0.0.1:8443/path",
    ] {
        assert!(
            policy.validate_host_header(Some(blocked_host)).is_err(),
            "expected Host `{blocked_host}` to be rejected"
        );
    }

    Ok(())
}

#[test]
fn perimeter_policy_blocks_csrf_and_cross_scheme_origins() -> TestResult {
    let lan_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42));
    let ula_ip = "fd12:3456::9".parse::<IpAddr>()?;
    let policy = PerimeterPolicy::with_local_ips("192.168.1.42", 8443, &[ula_ip])?;

    policy.validate_origin_header(None, TransportSecurityMode::Tls)?;
    policy.validate_origin_header(None, TransportSecurityMode::HttpTrustedNetwork)?;

    for allowed_tls_origin in [
        "https://192.168.1.42:8443",
        "https://127.0.0.1:8443",
        "https://[::1]:8443",
        "https://localhost:8443",
        "https://[fd12:3456::9]:8443",
    ] {
        policy.validate_origin_header(Some(allowed_tls_origin), TransportSecurityMode::Tls)?;
    }

    assert!(matches!(
        policy.validate_origin_header(Some("http://127.0.0.1:8443"), TransportSecurityMode::Tls),
        Err(PerimeterViolation::OriginSchemeMismatch {
            expected: "https",
            ..
        })
    ));
    assert!(matches!(
        policy.validate_origin_header(
            Some("https://127.0.0.1:8443"),
            TransportSecurityMode::HttpTrustedNetwork
        ),
        Err(PerimeterViolation::OriginSchemeMismatch {
            expected: "http",
            ..
        })
    ));

    for blocked_origin in [
        "https://evil.example:8443",
        "https://192.168.1.99:8443",
        "https://127.0.0.1:9999",
        "https://127.0.0.1:8443/",
        "https://127.0.0.1:8443/api",
        "https://localhost@evil.example:8443",
        "null",
        "",
        "file:///etc/passwd",
        "wss://127.0.0.1:8443",
    ] {
        assert!(
            policy
                .validate_origin_header(Some(blocked_origin), TransportSecurityMode::Tls)
                .is_err(),
            "expected Origin `{blocked_origin}` to be rejected in TLS mode"
        );
    }

    let http_policy = PerimeterPolicy::with_local_ips("127.0.0.1", 8080, &[lan_ip])?;
    for allowed_http_origin in [
        "http://192.168.1.42:8080",
        "http://127.0.0.1:8080",
        "http://[::1]:8080",
        "http://localhost:8080",
    ] {
        http_policy.validate_origin_header(
            Some(allowed_http_origin),
            TransportSecurityMode::HttpTrustedNetwork,
        )?;
    }
    assert!(
        http_policy
            .validate_origin_header(
                Some("http://evil.example:8080"),
                TransportSecurityMode::HttpTrustedNetwork,
            )
            .is_err()
    );

    policy.validate_request_headers(
        Some("192.168.1.42:8443"),
        Some("https://192.168.1.42:8443"),
        TransportSecurityMode::Tls,
    )?;
    assert!(
        policy
            .validate_request_headers(
                Some("evil.example:8443"),
                Some("https://192.168.1.42:8443"),
                TransportSecurityMode::Tls,
            )
            .is_err()
    );

    Ok(())
}
