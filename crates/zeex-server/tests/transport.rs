#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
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
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream as TokioTcpStream;
use tokio_rustls::TlsConnector;
use zeex_core::{
    ContractVersion, CoreCommand, CoreEvent, PcAccessTransportSettings, TransportSecurityMode,
    ZeexError,
};
use zeex_server::api::{ApiEnvelope, HealthSnapshot};
use zeex_server::auth::{
    AuthError, IssuedPcSession, PairingChallengeKind, PairingClaimOutcome, PcAuthManager,
    PcSessionSummary,
};
use zeex_server::server::{ApiErrorResponse, PcAccessServer, WS_BINDING_HEADER_NAME};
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

fn pair_session_via_qr(
    auth: &mut PcAuthManager,
    label: &str,
    mode: TransportSecurityMode,
    now_unix_secs: u64,
) -> Result<IssuedPcSession, Box<dyn Error>> {
    let cert = (mode == TransportSecurityMode::Tls).then_some([0x5a_u8; 32]);
    let cert_hex = cert.as_ref().map(zeex_protocol::format_cert_sha256_hex);
    let created = auth.create_pairing_challenge(
        "127.0.0.1",
        PairingChallengeKind::Qr,
        label,
        mode,
        None,
        cert,
        now_unix_secs,
    )?;
    let nonce = created
        .verification_nonce
        .as_deref()
        .ok_or("missing QR verification nonce")?;
    auth.approve_pairing_challenge(
        &created.challenge_id,
        Some(nonce),
        cert_hex.as_deref(),
        None,
        cert,
        now_unix_secs,
    )?;
    match auth.claim_pairing_challenge(
        "127.0.0.1",
        &created.challenge_id,
        &created.claim_secret,
        now_unix_secs,
    )? {
        PairingClaimOutcome::Approved(session) => Ok(session),
        other => Err(format!("expected approved QR claim, got {other:?}").into()),
    }
}

#[test]
fn controller_enforces_http_acknowledgement_and_auto_reset_on_disable() -> TestResult {
    let temp = TempTestDir::create("zeex-controller-disable")?;
    let mut controller = TransportController::with_state_dir(temp.path())?;
    let mut auth = PcAuthManager::new();
    let now = PcAccessServer::now_unix_secs();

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
    let enabled_tls = controller.enable(home_network.clone(), &mut auth)?;
    assert!(enabled_tls.enabled);
    assert_eq!(enabled_tls.effective_mode, TransportSecurityMode::Tls);
    assert!(!enabled_tls.revoked_http_sessions);
    assert_eq!(enabled_tls.revoked_http_session_ids.len(), 0);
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
        controller.update_settings(unacknowledged_http.clone(), &mut auth),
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
    let switched_to_http = controller.update_settings(http_auto_reset, &mut auth)?;
    assert!(switched_to_http.enabled);
    assert_eq!(
        switched_to_http.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(!switched_to_http.revoked_http_sessions);
    assert!(controller.server_config().is_none());

    let http_session = pair_session_via_qr(
        &mut auth,
        "HTTP Disable Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    assert!(
        auth.authenticate_bearer(&http_session.bearer_token, now)
            .is_ok()
    );

    let disabled_with_reset = controller.disable(&mut auth);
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
    assert_eq!(
        disabled_with_reset.revoked_http_session_ids,
        vec![http_session.summary.session_id]
    );
    assert_eq!(
        auth.authenticate_bearer(&http_session.bearer_token, now),
        Err(AuthError::UnauthorizedSession)
    );

    Ok(())
}

#[test]
fn controller_preserves_http_when_disable_auto_reset_is_off_and_supports_reset_default()
-> TestResult {
    let temp = TempTestDir::create("zeex-controller-disable-opt-out")?;
    let mut controller = TransportController::with_state_dir(temp.path())?;
    let mut auth = PcAuthManager::new();
    let now = PcAccessServer::now_unix_secs();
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
    let updated_before_enable =
        controller.update_settings(http_without_disable_reset, &mut auth)?;
    assert!(!updated_before_enable.enabled);
    assert_eq!(
        updated_before_enable.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );

    let reenabled_http = controller.enable(home_network.clone(), &mut auth)?;
    assert!(reenabled_http.enabled);
    assert_eq!(
        reenabled_http.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(!reenabled_http.revoked_http_sessions);

    let http_before_disable = pair_session_via_qr(
        &mut auth,
        "HTTP Opt-Out Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    let disabled_keeping_http = controller.disable(&mut auth);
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
    assert_eq!(
        disabled_keeping_http.revoked_http_session_ids,
        vec![http_before_disable.summary.session_id]
    );
    assert_eq!(
        auth.authenticate_bearer(&http_before_disable.bearer_token, now),
        Err(AuthError::UnauthorizedSession)
    );

    let reenabled_same_network = controller.enable(home_network, &mut auth)?;
    assert_eq!(
        reenabled_same_network.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );

    let http_before_reset = pair_session_via_qr(
        &mut auth,
        "HTTP Before Reset",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    let reset_transition = controller.reset_to_secure_default(&mut auth)?;
    assert_eq!(reset_transition.effective_mode, TransportSecurityMode::Tls);
    assert!(reset_transition.revoked_http_sessions);
    assert_eq!(
        reset_transition.revoked_http_session_ids,
        vec![http_before_reset.summary.session_id]
    );
    assert!(reset_transition.leaf_fingerprint_sha256.is_some());
    assert!(controller.server_config().is_some());
    assert_eq!(
        auth.authenticate_bearer(&http_before_reset.bearer_token, now),
        Err(AuthError::UnauthorizedSession)
    );

    Ok(())
}

fn assert_same_ip_reset_and_opt_out_netchange(
    controller: &mut TransportController,
    auth: &mut PcAuthManager,
    now: u64,
) -> TestResult {
    let same_ip_other_ssid = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("10.0.5.99"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    let _ = controller.update_settings(same_ip_other_ssid, auth)?;
    let hotel_http_session = pair_session_via_qr(
        auth,
        "Hotel HTTP Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    let hotel_same_ip =
        NetworkIdentity::new("wifi:hotel", vec![IpAddr::V4(Ipv4Addr::new(10, 0, 5, 99))])?;
    let hotel_reset = controller.on_network_changed(hotel_same_ip, auth)?;
    assert_eq!(hotel_reset.effective_mode, TransportSecurityMode::Tls);
    assert!(!hotel_reset.settings.allow_http_override_acknowledged);
    assert!(hotel_reset.revoked_http_sessions);
    assert_eq!(
        hotel_reset.revoked_http_session_ids,
        vec![hotel_http_session.summary.session_id]
    );
    assert_eq!(
        auth.authenticate_bearer(&hotel_http_session.bearer_token, now),
        Err(AuthError::UnauthorizedSession)
    );
    assert!(hotel_reset.certificate_reissued);

    let sticky_http = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("10.0.5.99"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: false,
    };
    let _ = controller.update_settings(sticky_http, auth)?;
    let sticky_session = pair_session_via_qr(
        auth,
        "Sticky HTTP Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    let office_network = NetworkIdentity::new(
        "wifi:office",
        vec![IpAddr::V4(Ipv4Addr::new(172, 16, 0, 12))],
    )?;
    let stayed_http = controller.on_network_changed(office_network, auth)?;
    assert_eq!(
        stayed_http.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(!stayed_http.revoked_http_sessions);
    assert!(!stayed_http.certificate_reissued);
    assert!(
        auth.authenticate_bearer(&sticky_session.bearer_token, now)
            .is_ok()
    );
    Ok(())
}

#[test]
fn controller_auto_resets_http_to_tls_and_reissues_leaf_on_network_change() -> TestResult {
    let temp = TempTestDir::create("zeex-controller-netchange")?;
    let mut controller = TransportController::with_state_dir(temp.path())?;
    let mut auth = PcAuthManager::new();
    let now = PcAccessServer::now_unix_secs();

    let home_network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 30))],
    )?;
    let initial = controller.enable(home_network, &mut auth)?;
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
    let _ = controller.update_settings(http_settings, &mut auth)?;
    assert_eq!(
        controller.effective_mode(),
        TransportSecurityMode::HttpTrustedNetwork
    );

    let http_session = pair_session_via_qr(
        &mut auth,
        "HTTP Roaming Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    assert!(
        auth.authenticate_bearer(&http_session.bearer_token, now)
            .is_ok()
    );

    let cafe_network =
        NetworkIdentity::new("wifi:cafe", vec![IpAddr::V4(Ipv4Addr::new(10, 0, 5, 14))])?;
    let changed = controller.on_network_changed(cafe_network.clone(), &mut auth)?;
    assert!(changed.enabled);
    assert_eq!(changed.effective_mode, TransportSecurityMode::Tls);
    assert!(!changed.settings.allow_http_override_acknowledged);
    assert!(changed.revoked_http_sessions);
    assert_eq!(
        changed.revoked_http_session_ids,
        vec![http_session.summary.session_id]
    );
    assert_eq!(
        auth.authenticate_bearer(&http_session.bearer_token, now),
        Err(AuthError::UnauthorizedSession)
    );
    assert!(changed.certificate_reissued);
    let cafe_fingerprint = changed
        .leaf_fingerprint_sha256
        .ok_or("expected reissued TLS leaf fingerprint after network change")?;
    assert_ne!(cafe_fingerprint, initial_fingerprint);
    assert!(controller.server_config().is_some());

    let duplicate_callback = controller.on_network_changed(cafe_network, &mut auth)?;
    assert!(!duplicate_callback.revoked_http_sessions);
    assert!(!duplicate_callback.certificate_reissued);
    assert_eq!(
        duplicate_callback.leaf_fingerprint_sha256.as_deref(),
        Some(cafe_fingerprint.as_str())
    );

    let dhcp_ip_change =
        NetworkIdentity::new("wifi:cafe", vec![IpAddr::V4(Ipv4Addr::new(10, 0, 5, 99))])?;
    let reissued_on_ip_change = controller.on_network_changed(dhcp_ip_change, &mut auth)?;
    assert!(!reissued_on_ip_change.revoked_http_sessions);
    assert!(reissued_on_ip_change.certificate_reissued);
    let dhcp_fingerprint = reissued_on_ip_change
        .leaf_fingerprint_sha256
        .ok_or("expected reissued TLS leaf fingerprint after IP change")?;
    assert_ne!(dhcp_fingerprint, cafe_fingerprint);

    assert_same_ip_reset_and_opt_out_netchange(&mut controller, &mut auth, now)
}

fn assert_controller_same_key_add_remove_reset(
    controller: &mut TransportController,
    auth: &mut PcAuthManager,
    now: u64,
) -> TestResult {
    let base_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50));
    let extra_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 51));
    let http_auto_reset = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("127.0.0.1"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };

    let _ = controller.update_settings(http_auto_reset.clone(), auth)?;
    let added_ip_session = pair_session_via_qr(
        auth,
        "Added IP HTTP Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    let added_reset = controller.on_network_changed(
        NetworkIdentity::new("wifi:home", vec![base_ip, extra_ip])?,
        auth,
    )?;
    assert_eq!(added_reset.effective_mode, TransportSecurityMode::Tls);
    assert!(added_reset.revoked_http_sessions);
    assert_eq!(
        added_reset.revoked_http_session_ids,
        vec![added_ip_session.summary.session_id]
    );
    assert!(added_reset.certificate_reissued);

    let _ = controller.update_settings(http_auto_reset, auth)?;
    let removed_ip_session = pair_session_via_qr(
        auth,
        "Removed IP HTTP Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    let removed_reset =
        controller.on_network_changed(NetworkIdentity::new("wifi:home", vec![base_ip])?, auth)?;
    assert_eq!(removed_reset.effective_mode, TransportSecurityMode::Tls);
    assert!(removed_reset.revoked_http_sessions);
    assert_eq!(
        removed_reset.revoked_http_session_ids,
        vec![removed_ip_session.summary.session_id]
    );
    assert!(removed_reset.certificate_reissued);
    Ok(())
}

fn assert_controller_same_key_reenable_and_opt_out(
    controller: &mut TransportController,
    auth: &mut PcAuthManager,
    now: u64,
) -> TestResult {
    let base_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50));
    let extra_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 51));
    let keep_on_disable_http = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("127.0.0.1"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: false,
        auto_reset_http_to_tls_on_network_change: true,
    };
    let _ = controller.update_settings(keep_on_disable_http, auth)?;
    let _ = controller.disable(auth);
    let reenabled_same_ips = controller.enable(
        NetworkIdentity::new("wifi:home", vec![base_ip, base_ip])?,
        auth,
    )?;
    assert_eq!(
        reenabled_same_ips.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    let _ = controller.disable(auth);
    let reenabled_changed_ip =
        controller.enable(NetworkIdentity::new("wifi:home", vec![extra_ip])?, auth)?;
    assert_eq!(
        reenabled_changed_ip.effective_mode,
        TransportSecurityMode::Tls
    );
    assert!(
        !reenabled_changed_ip
            .settings
            .allow_http_override_acknowledged
    );
    assert!(reenabled_changed_ip.revoked_http_sessions);
    assert!(reenabled_changed_ip.certificate_reissued);

    let opt_out_http = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("127.0.0.1"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: false,
    };
    let _ = controller.update_settings(opt_out_http, auth)?;
    let opt_out_session = pair_session_via_qr(
        auth,
        "Opt-Out Same-Key HTTP Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    let opt_out_change =
        controller.on_network_changed(NetworkIdentity::new("wifi:home", vec![base_ip])?, auth)?;
    assert_eq!(
        opt_out_change.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(!opt_out_change.revoked_http_sessions);
    assert!(!opt_out_change.certificate_reissued);
    assert!(
        auth.authenticate_bearer(&opt_out_session.bearer_token, now)
            .is_ok()
    );
    let updated_policy = controller.perimeter_policy()?;
    updated_policy.validate_host_header(Some("10.0.0.50:8080"))?;
    assert!(
        updated_policy
            .validate_host_header(Some("10.0.0.51:8080"))
            .is_err()
    );
    Ok(())
}

#[test]
fn controller_auto_resets_http_on_same_key_ip_change_and_ignores_duplicate_ip_sets() -> TestResult {
    let temp = TempTestDir::create("zeex-controller-same-key-ip")?;
    let mut controller = TransportController::with_state_dir(temp.path())?;
    let mut auth = PcAuthManager::new();
    let now = PcAccessServer::now_unix_secs();

    let ip_v4 = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
    let ip_v6 = "fd12:3456::50".parse::<IpAddr>()?;
    let initial = controller.enable(
        NetworkIdentity::new("wifi:home", vec![ip_v4, ip_v6])?,
        &mut auth,
    )?;
    let initial_fingerprint = initial
        .leaf_fingerprint_sha256
        .ok_or("expected initial TLS leaf fingerprint")?;

    let http_settings = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("127.0.0.1"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    let _ = controller.update_settings(http_settings, &mut auth)?;

    let http_session = pair_session_via_qr(
        &mut auth,
        "Same-Key HTTP Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    let http_bound = auth.bind_ws_connection(&http_session.bearer_token, now)?;
    let download_token = auth.issue_download_token(
        &http_session.bearer_token,
        &http_bound.ws_binding_token,
        "docs/a.txt",
        false,
        now,
    )?;
    let pending_qr = auth.create_pairing_challenge(
        "127.0.0.1",
        PairingChallengeKind::Qr,
        "Same-Key Pending QR",
        TransportSecurityMode::HttpTrustedNetwork,
        None,
        None,
        now,
    )?;

    let duplicate = controller.on_network_changed(
        NetworkIdentity::new("wifi:home", vec![ip_v6, ip_v4, ip_v4])?,
        &mut auth,
    )?;
    assert_eq!(
        duplicate.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(duplicate.settings.allow_http_override_acknowledged);
    assert!(!duplicate.revoked_http_sessions);
    assert_eq!(duplicate.revoked_http_session_ids.len(), 0);
    assert!(!duplicate.certificate_reissued);
    assert!(
        auth.authenticate_bearer(&http_session.bearer_token, now)
            .is_ok()
    );

    let new_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50));
    let changed = controller
        .on_network_changed(NetworkIdentity::new("wifi:home", vec![new_ip])?, &mut auth)?;
    assert_eq!(changed.effective_mode, TransportSecurityMode::Tls);
    assert!(!changed.settings.allow_http_override_acknowledged);
    assert!(changed.revoked_http_sessions);
    assert_eq!(
        changed.revoked_http_session_ids,
        vec![http_session.summary.session_id]
    );
    assert!(changed.certificate_reissued);
    let new_fingerprint = changed
        .leaf_fingerprint_sha256
        .ok_or("expected reissued TLS leaf fingerprint after same-key IP change")?;
    assert_ne!(new_fingerprint, initial_fingerprint);
    assert!(controller.server_config().is_some());
    assert_eq!(
        auth.authenticate_bearer(&http_session.bearer_token, now),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        auth.consume_download_token(&download_token.token, "docs/a.txt", false, now),
        Err(AuthError::InvalidDownloadToken)
    );
    assert_eq!(
        auth.claim_pairing_challenge(
            "127.0.0.1",
            &pending_qr.challenge_id,
            &pending_qr.claim_secret,
            now
        ),
        Err(AuthError::ChallengeNotFound)
    );

    assert_controller_same_key_add_remove_reset(&mut controller, &mut auth, now)?;
    assert_controller_same_key_reenable_and_opt_out(&mut controller, &mut auth, now)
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

struct RawHttpResponse {
    status: u16,
    body: String,
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

fn parse_status_code(header_section: &str) -> Result<u16, Box<dyn Error>> {
    let status_line = header_section
        .lines()
        .next()
        .ok_or("missing HTTP status line")?;
    let mut parts = status_line.split_whitespace();
    let _version = parts.next().ok_or("missing HTTP version")?;
    let code_str = parts.next().ok_or("missing HTTP status code")?;
    Ok(code_str.parse::<u16>()?)
}

fn parse_content_length(header_section: &str) -> Result<Option<usize>, Box<dyn Error>> {
    for line in header_section.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            return Ok(Some(value.trim().parse::<usize>()?));
        }
    }
    Ok(None)
}

async fn read_http1_response<S>(stream: &mut S) -> Result<RawHttpResponse, Box<dyn Error>>
where
    S: AsyncRead + Unpin,
{
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 2048];
    let header_end = loop {
        if let Some(end) = find_header_end(&buffer) {
            break end;
        }
        let read_count = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .map_err(|_| "timed out reading HTTP response headers")??;
        if read_count == 0 {
            return Err("connection closed before HTTP response headers completed".into());
        }
        if let Some(slice) = chunk.get(..read_count) {
            buffer.extend_from_slice(slice);
        }
    };

    let header_bytes = buffer
        .get(..header_end)
        .ok_or("header boundary out of range")?;
    let header_section = std::str::from_utf8(header_bytes)?;
    let status = parse_status_code(header_section)?;
    let content_length = parse_content_length(header_section)?;

    let mut body_bytes = buffer.get(header_end..).unwrap_or_default().to_vec();
    if let Some(expected_len) = content_length {
        while body_bytes.len() < expected_len {
            let read_count = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
                .await
                .map_err(|_| "timed out reading HTTP response body")??;
            if read_count == 0 {
                return Err("connection closed before HTTP response body completed".into());
            }
            if let Some(slice) = chunk.get(..read_count) {
                body_bytes.extend_from_slice(slice);
            }
        }
        body_bytes.truncate(expected_len);
    }

    Ok(RawHttpResponse {
        status,
        body: String::from_utf8(body_bytes)?,
    })
}

async fn send_http1_request<S>(
    stream: &mut S,
    raw_request: &str,
) -> Result<RawHttpResponse, Box<dyn Error>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    tokio::time::timeout(
        Duration::from_secs(5),
        stream.write_all(raw_request.as_bytes()),
    )
    .await
    .map_err(|_| "timed out writing HTTP request")??;
    tokio::time::timeout(Duration::from_secs(5), stream.flush())
        .await
        .map_err(|_| "timed out flushing HTTP request")??;
    read_http1_response(stream).await
}

async fn send_https_once(
    addr: SocketAddr,
    trusted_ca: CertificateDer<'static>,
    server_name: ServerName<'static>,
    raw_request: &str,
) -> Result<RawHttpResponse, Box<dyn Error>> {
    let client_config = build_client_config(trusted_ca, &[&TLS13, &TLS12])?;
    let connector = TlsConnector::from(client_config);
    let tcp = tokio::time::timeout(Duration::from_secs(5), TokioTcpStream::connect(addr))
        .await
        .map_err(|_| "timed out connecting TCP for HTTPS")??;
    let mut tls = tokio::time::timeout(Duration::from_secs(5), connector.connect(server_name, tcp))
        .await
        .map_err(|_| "timed out during TLS handshake")??;
    send_http1_request(&mut tls, raw_request).await
}

async fn send_plain_http_once(
    addr: SocketAddr,
    raw_request: &str,
) -> Result<RawHttpResponse, Box<dyn Error>> {
    let mut tcp = tokio::time::timeout(Duration::from_secs(5), TokioTcpStream::connect(addr))
        .await
        .map_err(|_| "timed out connecting TCP for HTTP")??;
    send_http1_request(&mut tcp, raw_request).await
}

struct BoundServerSession {
    issued: IssuedPcSession,
    ws_binding_token: String,
}

async fn pair_server_session(
    server: &PcAccessServer,
    label: &str,
    mode: TransportSecurityMode,
) -> Result<BoundServerSession, Box<dyn Error>> {
    let now = PcAccessServer::now_unix_secs();
    server
        .with_auth_mut(|auth| {
            let issued = pair_session_via_qr(auth, label, mode, now)?;
            let bound = auth.bind_ws_connection(&issued.bearer_token, now)?;
            Ok(BoundServerSession {
                issued,
                ws_binding_token: bound.ws_binding_token,
            })
        })
        .await
}

#[tokio::test]
async fn live_server_starts_exclusively_over_https_by_default_and_rejects_plain_http() -> TestResult
{
    let temp = TempTestDir::create("zeex-live-https-default")?;
    let server = PcAccessServer::with_state_dir(temp.path())?;

    let home_network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50))],
    )?;
    let transition = server.enable_with_ephemeral_port(home_network).await?;
    assert!(transition.enabled);
    assert_eq!(transition.effective_mode, TransportSecurityMode::Tls);
    assert!(transition.certificate_reissued);
    assert!(transition.leaf_fingerprint_sha256.is_some());
    assert_eq!(server.effective_mode().await, TransportSecurityMode::Tls);

    let addr = server
        .local_addr()
        .await
        .ok_or("expected bound server address")?;
    let host_header = format!("127.0.0.1:{}", addr.port());
    let health_request = format!(
        "GET /api/health HTTP/1.1\r\nHost: {host_header}\r\nOrigin: https://{host_header}\r\nConnection: close\r\n\r\n"
    );

    let plain_http_attempt = send_plain_http_once(addr, &health_request).await;
    assert!(plain_http_attempt.is_err());

    let ca_der = server.ca_cert_der().await;
    let https_health = send_https_once(
        addr,
        ca_der.clone(),
        ServerName::try_from("localhost")?,
        &health_request,
    )
    .await?;
    assert_eq!(https_health.status, 200);
    let parsed_health: ApiEnvelope<HealthSnapshot> = serde_json::from_str(&https_health.body)?;
    assert_eq!(parsed_health.data.status, "ok");
    assert_eq!(
        parsed_health.data.transport.security_mode,
        TransportSecurityMode::Tls
    );
    assert_eq!(parsed_health.data.transport.port, addr.port());

    let unauthenticated_status = format!(
        "GET /api/session/status HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\n\r\n"
    );
    let unauth_response = send_https_once(
        addr,
        ca_der.clone(),
        ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into()),
        &unauthenticated_status,
    )
    .await?;
    assert_eq!(unauth_response.status, 401);

    let tls_session =
        pair_server_session(&server, "Default TLS Client", TransportSecurityMode::Tls).await?;
    let auth_status_request = status_request(
        &host_header,
        &tls_session.issued.bearer_token,
        &tls_session.ws_binding_token,
        "close",
    );
    let auth_status_response = send_https_once(
        addr,
        ca_der.clone(),
        ServerName::try_from("localhost")?,
        &auth_status_request,
    )
    .await?;
    assert_eq!(auth_status_response.status, 200);
    let session_envelope: ApiEnvelope<PcSessionSummary> =
        serde_json::from_str(&auth_status_response.body)?;
    assert_eq!(
        session_envelope.data.session_id,
        tls_session.issued.summary.session_id
    );
    assert_eq!(
        session_envelope.data.transport_mode,
        TransportSecurityMode::Tls
    );

    let command_body = serde_json::to_string(&CoreCommand::GetContractVersion)?;
    let command_request = format!(
        "POST /api/commands HTTP/1.1\r\nHost: {host_header}\r\nAuthorization: Bearer {}\r\n{WS_BINDING_HEADER_NAME}: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{command_body}",
        tls_session.issued.bearer_token,
        tls_session.ws_binding_token,
        command_body.len()
    );
    let command_response = send_https_once(
        addr,
        ca_der,
        ServerName::try_from("localhost")?,
        &command_request,
    )
    .await?;
    assert_eq!(command_response.status, 200);
    let command_envelope: ApiEnvelope<CoreEvent> = serde_json::from_str(&command_response.body)?;
    assert_eq!(
        command_envelope.data,
        CoreEvent::ContractVersionReported {
            version: ContractVersion::current(),
        }
    );

    let _ = server.disable().await;
    Ok(())
}

fn loopback_http_settings(port: u16, acknowledged: bool) -> PcAccessTransportSettings {
    PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("127.0.0.1"),
        port,
        allow_http_override_acknowledged: acknowledged,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    }
}

fn loopback_tls_settings(port: u16) -> PcAccessTransportSettings {
    PcAccessTransportSettings {
        security_mode: TransportSecurityMode::Tls,
        bind_host: String::from("127.0.0.1"),
        port,
        allow_http_override_acknowledged: false,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    }
}

fn status_request(
    host: &str,
    bearer_token: &str,
    ws_binding_token: &str,
    connection: &str,
) -> String {
    format!(
        "GET /api/session/status HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {bearer_token}\r\n{WS_BINDING_HEADER_NAME}: {ws_binding_token}\r\nConnection: {connection}\r\n\r\n"
    )
}

async fn assert_tls_recovery_after_http_switch(
    server: &PcAccessServer,
    addr: SocketAddr,
    ca_der: CertificateDer<'static>,
    health_req: &str,
    http_session: &IssuedPcSession,
    http_status_req: &str,
    tls_token_req: &str,
) -> TestResult {
    let switched_tls = server
        .update_settings(loopback_tls_settings(addr.port()))
        .await?;
    assert_eq!(switched_tls.effective_mode, TransportSecurityMode::Tls);
    assert!(switched_tls.revoked_http_sessions);
    assert_eq!(
        switched_tls.revoked_http_session_ids,
        vec![http_session.summary.session_id.clone()]
    );
    assert_eq!(
        server
            .authenticate_bearer(&http_session.bearer_token, PcAccessServer::now_unix_secs())
            .await,
        Err(AuthError::UnauthorizedSession)
    );
    assert!(send_plain_http_once(addr, health_req).await.is_err());

    assert_eq!(
        send_https_once(
            addr,
            ca_der.clone(),
            ServerName::try_from("localhost")?,
            http_status_req,
        )
        .await?
        .status,
        401
    );
    assert_eq!(
        send_https_once(
            addr,
            ca_der,
            ServerName::try_from("localhost")?,
            tls_token_req,
        )
        .await?
        .status,
        200
    );
    Ok(())
}

#[tokio::test]
async fn live_server_switches_between_https_and_trusted_http_with_acknowledgement_and_token_isolation()
-> TestResult {
    let temp = TempTestDir::create("zeex-live-mode-switch")?;
    let server = PcAccessServer::with_state_dir(temp.path())?;
    let home_network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 51))],
    )?;
    let _ = server.enable_with_ephemeral_port(home_network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("expected bound server address")?;
    let host_header = format!("127.0.0.1:{}", addr.port());
    let ca_der = server.ca_cert_der().await;

    let tls_session =
        pair_server_session(&server, "TLS Client", TransportSecurityMode::Tls).await?;
    assert!(
        server
            .update_settings(loopback_http_settings(addr.port(), false))
            .await
            .is_err()
    );
    assert_eq!(server.effective_mode().await, TransportSecurityMode::Tls);

    let health_req =
        format!("GET /api/health HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\n\r\n");
    assert!(send_plain_http_once(addr, &health_req).await.is_err());

    let to_http = server
        .update_settings(loopback_http_settings(addr.port(), true))
        .await?;
    assert_eq!(
        to_http.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(
        send_https_once(
            addr,
            ca_der.clone(),
            ServerName::try_from("localhost")?,
            &health_req,
        )
        .await
        .is_err()
    );

    let http_health = send_plain_http_once(addr, &health_req).await?;
    assert_eq!(http_health.status, 200);
    let parsed_http_health: ApiEnvelope<HealthSnapshot> = serde_json::from_str(&http_health.body)?;
    assert_eq!(
        parsed_http_health.data.transport.security_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );

    let tls_token_req = status_request(
        &host_header,
        &tls_session.issued.bearer_token,
        &tls_session.ws_binding_token,
        "close",
    );
    assert_eq!(
        send_plain_http_once(addr, &tls_token_req).await?.status,
        401
    );

    let http_session = pair_server_session(
        &server,
        "Trusted HTTP Client",
        TransportSecurityMode::HttpTrustedNetwork,
    )
    .await?;
    let http_status_req = status_request(
        &host_header,
        &http_session.issued.bearer_token,
        &http_session.ws_binding_token,
        "close",
    );
    assert_eq!(
        send_plain_http_once(addr, &http_status_req).await?.status,
        200
    );

    assert_tls_recovery_after_http_switch(
        &server,
        addr,
        ca_der,
        &health_req,
        &http_session.issued,
        &http_status_req,
        &tls_token_req,
    )
    .await?;

    let _ = server.disable().await;
    Ok(())
}

async fn assert_post_network_change_tls_enforcement(
    server: &PcAccessServer,
    addr: SocketAddr,
    ca_der: CertificateDer<'static>,
    home_ip: IpAddr,
    cafe_ip: IpAddr,
    old_http_session: &BoundServerSession,
) -> TestResult {
    let loopback_host = format!("127.0.0.1:{}", addr.port());
    let cafe_host = format!("{cafe_ip}:{}", addr.port());
    let cafe_health_req =
        format!("GET /api/health HTTP/1.1\r\nHost: {cafe_host}\r\nConnection: close\r\n\r\n");

    let cafe_health = send_https_once(
        addr,
        ca_der.clone(),
        ServerName::IpAddress(cafe_ip.into()),
        &cafe_health_req,
    )
    .await?;
    assert_eq!(cafe_health.status, 200);
    let parsed_health: ApiEnvelope<HealthSnapshot> = serde_json::from_str(&cafe_health.body)?;
    assert_eq!(
        parsed_health.data.transport.security_mode,
        TransportSecurityMode::Tls
    );

    assert!(
        send_https_once(
            addr,
            ca_der.clone(),
            ServerName::IpAddress(home_ip.into()),
            &cafe_health_req,
        )
        .await
        .is_err()
    );

    let old_ip_host_req = format!(
        "GET /api/health HTTP/1.1\r\nHost: {home_ip}:{}\r\nConnection: close\r\n\r\n",
        addr.port()
    );
    assert_eq!(
        send_https_once(
            addr,
            ca_der.clone(),
            ServerName::IpAddress(cafe_ip.into()),
            &old_ip_host_req,
        )
        .await?
        .status,
        403
    );

    let old_http_bearer = &old_http_session.issued.bearer_token;
    let old_http_binding = &old_http_session.ws_binding_token;
    let old_status_req = status_request(&loopback_host, old_http_bearer, old_http_binding, "close");
    assert_eq!(
        send_https_once(
            addr,
            ca_der.clone(),
            ServerName::IpAddress(cafe_ip.into()),
            &old_status_req,
        )
        .await?
        .status,
        401
    );

    let command_body = serde_json::to_string(&CoreCommand::GetContractVersion)?;
    let old_command_req = format!(
        "POST /api/commands HTTP/1.1\r\nHost: {loopback_host}\r\nAuthorization: Bearer {old_http_bearer}\r\n{WS_BINDING_HEADER_NAME}: {old_http_binding}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{command_body}",
        command_body.len()
    );
    assert_eq!(
        send_https_once(
            addr,
            ca_der.clone(),
            ServerName::IpAddress(cafe_ip.into()),
            &old_command_req,
        )
        .await?
        .status,
        401
    );

    let fresh_tls_session =
        pair_server_session(server, "Cafe TLS Client", TransportSecurityMode::Tls).await?;
    let fresh_status_req = status_request(
        &cafe_host,
        &fresh_tls_session.issued.bearer_token,
        &fresh_tls_session.ws_binding_token,
        "close",
    );
    assert_eq!(
        send_https_once(
            addr,
            ca_der,
            ServerName::IpAddress(cafe_ip.into()),
            &fresh_status_req,
        )
        .await?
        .status,
        200
    );
    Ok(())
}

struct HttpArtifacts {
    session: BoundServerSession,
    download_token_value: String,
    qr_challenge_id: String,
    qr_claim_secret: String,
}

async fn prepare_http_session_artifacts(
    server: &PcAccessServer,
    client_label: &str,
    qr_label: &str,
    now: u64,
) -> Result<HttpArtifacts, Box<dyn Error>> {
    let session = pair_server_session(
        server,
        client_label,
        TransportSecurityMode::HttpTrustedNetwork,
    )
    .await?;
    let download_token = server
        .with_auth_mut(|auth| {
            auth.issue_download_token(
                &session.issued.bearer_token,
                &session.ws_binding_token,
                "docs/note.txt",
                false,
                now,
            )
        })
        .await?;
    let pending_qr = server
        .with_auth_mut(|auth| {
            auth.create_pairing_challenge(
                "127.0.0.1",
                PairingChallengeKind::Qr,
                qr_label,
                TransportSecurityMode::HttpTrustedNetwork,
                None,
                None,
                now,
            )
        })
        .await?;
    Ok(HttpArtifacts {
        session,
        download_token_value: download_token.token,
        qr_challenge_id: pending_qr.challenge_id,
        qr_claim_secret: pending_qr.claim_secret,
    })
}

async fn assert_http_auth_artifacts_revoked(
    server: &PcAccessServer,
    http_bearer: &str,
    download_token: &str,
    qr_challenge_id: &str,
    qr_claim_secret: &str,
) {
    let after_now = PcAccessServer::now_unix_secs();
    assert_eq!(
        server.authenticate_bearer(http_bearer, after_now).await,
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        server
            .with_auth_mut(|auth| {
                auth.consume_download_token(download_token, "docs/note.txt", false, after_now)
            })
            .await,
        Err(AuthError::InvalidDownloadToken)
    );
    assert_eq!(
        server
            .with_auth_mut(|auth| {
                auth.claim_pairing_challenge(
                    "127.0.0.1",
                    qr_challenge_id,
                    qr_claim_secret,
                    after_now,
                )
            })
            .await,
        Err(AuthError::ChallengeNotFound)
    );
}

#[tokio::test]
async fn live_server_auto_resets_to_tls_reissues_cert_and_revokes_http_sessions_on_network_change()
-> TestResult {
    let temp = TempTestDir::create("zeex-live-netchange-reset")?;
    let server = PcAccessServer::with_state_dir(temp.path())?;

    let home_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 30));
    let home_network = NetworkIdentity::new("wifi:home", vec![home_ip])?;
    let initial = server.enable_with_ephemeral_port(home_network).await?;
    let initial_fingerprint = initial
        .leaf_fingerprint_sha256
        .ok_or("expected initial TLS leaf fingerprint")?;
    let addr = server
        .local_addr()
        .await
        .ok_or("expected bound server address")?;
    let loopback_host = format!("127.0.0.1:{}", addr.port());
    let ca_der = server.ca_cert_der().await;

    let _ = server
        .update_settings(loopback_http_settings(addr.port(), true))
        .await?;

    let now = PcAccessServer::now_unix_secs();
    let artifacts =
        prepare_http_session_artifacts(&server, "Roaming HTTP Client", "Pending HTTP QR", now)
            .await?;
    let http_session = artifacts.session;

    let keep_alive_request = status_request(
        &loopback_host,
        &http_session.issued.bearer_token,
        &http_session.ws_binding_token,
        "keep-alive",
    );
    let mut keep_alive_stream = TokioTcpStream::connect(addr).await?;
    assert_eq!(
        send_http1_request(&mut keep_alive_stream, &keep_alive_request)
            .await?
            .status,
        200
    );

    let cafe_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 5, 14));
    let changed = server
        .on_network_changed(NetworkIdentity::new("wifi:cafe", vec![cafe_ip])?)
        .await?;
    assert!(changed.enabled);
    assert_eq!(changed.effective_mode, TransportSecurityMode::Tls);
    assert!(!changed.settings.allow_http_override_acknowledged);
    assert!(changed.revoked_http_sessions);
    assert_eq!(
        changed.revoked_http_session_ids,
        vec![http_session.issued.summary.session_id.clone()]
    );
    assert!(changed.certificate_reissued);
    let cafe_fingerprint = changed
        .leaf_fingerprint_sha256
        .ok_or("expected reissued TLS leaf fingerprint after network change")?;
    assert_ne!(cafe_fingerprint, initial_fingerprint);

    assert_http_auth_artifacts_revoked(
        &server,
        &http_session.issued.bearer_token,
        &artifacts.download_token_value,
        &artifacts.qr_challenge_id,
        &artifacts.qr_claim_secret,
    )
    .await;
    assert!(
        send_http1_request(&mut keep_alive_stream, &keep_alive_request)
            .await
            .is_err()
    );
    assert!(
        send_plain_http_once(addr, &keep_alive_request)
            .await
            .is_err()
    );

    assert_post_network_change_tls_enforcement(
        &server,
        addr,
        ca_der,
        home_ip,
        cafe_ip,
        &http_session,
    )
    .await?;

    let _ = server.disable().await;
    Ok(())
}

#[tokio::test]
async fn live_server_auto_resets_to_tls_on_same_key_ip_change_with_revocation_and_cert_reissue()
-> TestResult {
    let temp = TempTestDir::create("zeex-live-same-key-ip-reset")?;
    let server = PcAccessServer::with_state_dir(temp.path())?;

    let home_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
    let initial = server
        .enable_with_ephemeral_port(NetworkIdentity::new("wifi:home", vec![home_ip])?)
        .await?;
    let initial_fingerprint = initial
        .leaf_fingerprint_sha256
        .ok_or("expected initial TLS leaf fingerprint")?;
    let addr = server
        .local_addr()
        .await
        .ok_or("expected bound server address")?;
    let loopback_host = format!("127.0.0.1:{}", addr.port());
    let ca_der = server.ca_cert_der().await;

    let _ = server
        .update_settings(loopback_http_settings(addr.port(), true))
        .await?;

    let now = PcAccessServer::now_unix_secs();
    let artifacts = prepare_http_session_artifacts(
        &server,
        "Same-Key HTTP Client",
        "Same-Key Pending HTTP QR",
        now,
    )
    .await?;
    let http_session = artifacts.session;

    let keep_alive_request = status_request(
        &loopback_host,
        &http_session.issued.bearer_token,
        &http_session.ws_binding_token,
        "keep-alive",
    );
    let mut keep_alive_stream = TokioTcpStream::connect(addr).await?;
    assert_eq!(
        send_http1_request(&mut keep_alive_stream, &keep_alive_request)
            .await?
            .status,
        200
    );

    let new_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50));
    let changed = server
        .on_network_changed(NetworkIdentity::new("wifi:home", vec![new_ip])?)
        .await?;
    assert!(changed.enabled);
    assert_eq!(changed.effective_mode, TransportSecurityMode::Tls);
    assert!(!changed.settings.allow_http_override_acknowledged);
    assert!(changed.revoked_http_sessions);
    assert_eq!(
        changed.revoked_http_session_ids,
        vec![http_session.issued.summary.session_id.clone()]
    );
    assert!(changed.certificate_reissued);
    let new_fingerprint = changed
        .leaf_fingerprint_sha256
        .ok_or("expected reissued TLS leaf fingerprint after same-key IP change")?;
    assert_ne!(new_fingerprint, initial_fingerprint);

    assert_http_auth_artifacts_revoked(
        &server,
        &http_session.issued.bearer_token,
        &artifacts.download_token_value,
        &artifacts.qr_challenge_id,
        &artifacts.qr_claim_secret,
    )
    .await;
    assert!(
        send_http1_request(&mut keep_alive_stream, &keep_alive_request)
            .await
            .is_err()
    );
    assert!(
        send_plain_http_once(addr, &keep_alive_request)
            .await
            .is_err()
    );

    assert_post_network_change_tls_enforcement(
        &server,
        addr,
        ca_der,
        home_ip,
        new_ip,
        &http_session,
    )
    .await?;

    let _ = server.disable().await;
    Ok(())
}

#[tokio::test]
async fn live_server_preserves_http_on_harmless_duplicate_network_callback() -> TestResult {
    let temp = TempTestDir::create("zeex-live-duplicate-callback")?;
    let server = PcAccessServer::with_state_dir(temp.path())?;

    let home_v4 = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
    let home_v6 = "fd12:3456::50".parse::<IpAddr>()?;
    let _ = server
        .enable_with_ephemeral_port(NetworkIdentity::new("wifi:home", vec![home_v4, home_v6])?)
        .await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("expected bound server address")?;
    let port = addr.port();
    let home_host = format!("{home_v4}:{port}");

    let _ = server
        .update_settings(loopback_http_settings(port, true))
        .await?;

    let http_session = pair_server_session(
        &server,
        "Duplicate Callback HTTP Client",
        TransportSecurityMode::HttpTrustedNetwork,
    )
    .await?;
    let keep_alive_req = status_request(
        &home_host,
        &http_session.issued.bearer_token,
        &http_session.ws_binding_token,
        "keep-alive",
    );
    let mut keep_alive_stream = TokioTcpStream::connect(addr).await?;
    assert_eq!(
        send_http1_request(&mut keep_alive_stream, &keep_alive_req)
            .await?
            .status,
        200
    );

    let duplicate = server
        .on_network_changed(NetworkIdentity::new(
            "wifi:home",
            vec![home_v6, home_v4, home_v4],
        )?)
        .await?;
    assert_eq!(
        duplicate.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(duplicate.settings.allow_http_override_acknowledged);
    assert!(!duplicate.revoked_http_sessions);
    assert_eq!(duplicate.revoked_http_session_ids.len(), 0);
    assert!(!duplicate.certificate_reissued);
    assert!(
        server
            .authenticate_bearer(
                &http_session.issued.bearer_token,
                PcAccessServer::now_unix_secs()
            )
            .await
            .is_ok()
    );
    assert_eq!(
        send_http1_request(&mut keep_alive_stream, &keep_alive_req)
            .await?
            .status,
        200
    );
    let fresh_home_req = status_request(
        &home_host,
        &http_session.issued.bearer_token,
        &http_session.ws_binding_token,
        "close",
    );
    assert_eq!(
        send_plain_http_once(addr, &fresh_home_req).await?.status,
        200
    );

    let _ = server.disable().await;
    Ok(())
}

#[tokio::test]
async fn live_server_preserves_http_and_updates_perimeter_on_opt_out_same_key_ip_change()
-> TestResult {
    let temp = TempTestDir::create("zeex-live-same-key-opt-out")?;
    let server = PcAccessServer::with_state_dir(temp.path())?;

    let home_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
    let _ = server
        .enable_with_ephemeral_port(NetworkIdentity::new("wifi:home", vec![home_ip])?)
        .await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("expected bound server address")?;
    let port = addr.port();
    let home_host = format!("{home_ip}:{port}");

    let opt_out_settings = PcAccessTransportSettings {
        auto_reset_http_to_tls_on_network_change: false,
        ..loopback_http_settings(port, true)
    };
    let _ = server.update_settings(opt_out_settings).await?;

    let http_session = pair_server_session(
        &server,
        "Opt-Out Same-Key HTTP Client",
        TransportSecurityMode::HttpTrustedNetwork,
    )
    .await?;
    let keep_alive_req = status_request(
        &home_host,
        &http_session.issued.bearer_token,
        &http_session.ws_binding_token,
        "keep-alive",
    );
    let mut keep_alive_stream = TokioTcpStream::connect(addr).await?;
    assert_eq!(
        send_http1_request(&mut keep_alive_stream, &keep_alive_req)
            .await?
            .status,
        200
    );

    let new_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50));
    let opt_out_transition = server
        .on_network_changed(NetworkIdentity::new("wifi:home", vec![new_ip])?)
        .await?;
    assert_eq!(
        opt_out_transition.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(opt_out_transition.settings.allow_http_override_acknowledged);
    assert!(!opt_out_transition.revoked_http_sessions);
    assert_eq!(opt_out_transition.revoked_http_session_ids.len(), 0);
    assert!(!opt_out_transition.certificate_reissued);
    assert!(
        server
            .authenticate_bearer(
                &http_session.issued.bearer_token,
                PcAccessServer::now_unix_secs()
            )
            .await
            .is_ok()
    );
    assert!(
        send_http1_request(&mut keep_alive_stream, &keep_alive_req)
            .await
            .is_err()
    );

    let new_host = format!("{new_ip}:{port}");
    let fresh_new_ip_req = status_request(
        &new_host,
        &http_session.issued.bearer_token,
        &http_session.ws_binding_token,
        "close",
    );
    assert_eq!(
        send_plain_http_once(addr, &fresh_new_ip_req).await?.status,
        200
    );
    let fresh_home_req = status_request(
        &home_host,
        &http_session.issued.bearer_token,
        &http_session.ws_binding_token,
        "close",
    );
    assert_eq!(
        send_plain_http_once(addr, &fresh_home_req).await?.status,
        403
    );

    let _ = server.disable().await;
    Ok(())
}

#[tokio::test]
async fn live_server_auto_resets_to_tls_closes_listener_and_revokes_http_sessions_on_disable()
-> TestResult {
    let temp = TempTestDir::create("zeex-live-disable-reset")?;
    let server = PcAccessServer::with_state_dir(temp.path())?;

    let home_network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 60))],
    )?;
    let _ = server
        .enable_with_ephemeral_port(home_network.clone())
        .await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("expected bound server address")?;
    let host_header = format!("127.0.0.1:{}", addr.port());
    let ca_der = server.ca_cert_der().await;

    let http_settings = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("127.0.0.1"),
        port: addr.port(),
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    let _ = server.update_settings(http_settings).await?;

    let http_session = pair_server_session(
        &server,
        "Disable HTTP Client",
        TransportSecurityMode::HttpTrustedNetwork,
    )
    .await?;
    let status_req = status_request(
        &host_header,
        &http_session.issued.bearer_token,
        &http_session.ws_binding_token,
        "keep-alive",
    );
    let mut keep_alive_stream = TokioTcpStream::connect(addr).await?;
    let before_disable = send_http1_request(&mut keep_alive_stream, &status_req).await?;
    assert_eq!(before_disable.status, 200);

    let disabled = server.disable().await;
    assert!(!disabled.enabled);
    assert_eq!(disabled.effective_mode, TransportSecurityMode::Tls);
    assert!(!disabled.settings.allow_http_override_acknowledged);
    assert!(disabled.revoked_http_sessions);
    assert_eq!(
        disabled.revoked_http_session_ids,
        vec![http_session.issued.summary.session_id]
    );
    assert!(server.local_addr().await.is_none());
    assert_eq!(
        server
            .authenticate_bearer(
                &http_session.issued.bearer_token,
                PcAccessServer::now_unix_secs()
            )
            .await,
        Err(AuthError::UnauthorizedSession)
    );

    assert!(
        send_http1_request(&mut keep_alive_stream, &status_req)
            .await
            .is_err()
    );
    assert!(TokioTcpStream::connect(addr).await.is_err());

    let reenabled = server.enable(home_network).await?;
    assert!(reenabled.enabled);
    assert_eq!(reenabled.effective_mode, TransportSecurityMode::Tls);
    let reenabled_addr = server
        .local_addr()
        .await
        .ok_or("expected re-enabled server address")?;
    assert_eq!(reenabled_addr, addr);

    assert!(send_plain_http_once(addr, &status_req).await.is_err());

    let old_token_after_reenable = send_https_once(
        addr,
        ca_der,
        ServerName::try_from("localhost")?,
        &status_request(
            &host_header,
            &http_session.issued.bearer_token,
            &http_session.ws_binding_token,
            "close",
        ),
    )
    .await?;
    assert_eq!(old_token_after_reenable.status, 401);

    let _ = server.disable().await;
    Ok(())
}

async fn assert_https_perimeter_enforcement(
    addr: SocketAddr,
    ca_der: CertificateDer<'static>,
    tls_session: &BoundServerSession,
) -> TestResult {
    let tls_bearer = &tls_session.issued.bearer_token;
    let tls_binding = &tls_session.ws_binding_token;
    let port = addr.port();
    for valid_host in [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("192.168.1.42:{port}"),
    ] {
        let req = format!(
            "GET /api/health HTTP/1.1\r\nHost: {valid_host}\r\nOrigin: https://{valid_host}\r\nConnection: close\r\n\r\n"
        );
        let resp = send_https_once(
            addr,
            ca_der.clone(),
            ServerName::try_from("localhost")?,
            &req,
        )
        .await?;
        assert_eq!(resp.status, 200);
    }

    for forged_host in [
        format!("evil.example:{port}"),
        String::from("127.0.0.1:9999"),
        String::from("localhost"),
        format!("192.168.1.99:{port}"),
    ] {
        let health_req =
            format!("GET /api/health HTTP/1.1\r\nHost: {forged_host}\r\nConnection: close\r\n\r\n");
        let health_resp = send_https_once(
            addr,
            ca_der.clone(),
            ServerName::try_from("localhost")?,
            &health_req,
        )
        .await?;
        assert_eq!(health_resp.status, 403);
        let err_body: ApiEnvelope<ApiErrorResponse> = serde_json::from_str(&health_resp.body)?;
        assert_eq!(err_body.data.code, "perimeter_violation");

        let auth_req = status_request(&forged_host, tls_bearer, tls_binding, "close");
        let auth_resp = send_https_once(
            addr,
            ca_der.clone(),
            ServerName::try_from("localhost")?,
            &auth_req,
        )
        .await?;
        assert_eq!(auth_resp.status, 403);
    }

    let valid_host = format!("127.0.0.1:{port}");
    for forged_origin in [
        format!("https://evil.example:{port}"),
        format!("http://127.0.0.1:{port}"),
        String::from("null"),
        format!("https://127.0.0.1:{port}/"),
        format!("https://192.168.1.99:{port}"),
    ] {
        let req = format!(
            "GET /api/session/status HTTP/1.1\r\nHost: {valid_host}\r\nOrigin: {forged_origin}\r\nAuthorization: Bearer {tls_bearer}\r\n{WS_BINDING_HEADER_NAME}: {tls_binding}\r\nConnection: close\r\n\r\n"
        );
        let resp = send_https_once(
            addr,
            ca_der.clone(),
            ServerName::try_from("localhost")?,
            &req,
        )
        .await?;
        assert_eq!(resp.status, 403);
    }

    let duplicate_origin_req = format!(
        "GET /api/health HTTP/1.1\r\nHost: {valid_host}\r\nOrigin: https://{valid_host}\r\nOrigin: https://evil.example:{port}\r\nConnection: close\r\n\r\n"
    );
    assert_eq!(
        send_https_once(
            addr,
            ca_der,
            ServerName::try_from("localhost")?,
            &duplicate_origin_req,
        )
        .await?
        .status,
        403
    );
    Ok(())
}

#[tokio::test]
async fn live_server_enforces_host_and_origin_perimeter_guards_over_https_and_http() -> TestResult {
    let temp = TempTestDir::create("zeex-live-perimeter")?;
    let server = PcAccessServer::with_state_dir(temp.path())?;

    let lan_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42));
    let home_network = NetworkIdentity::new("wifi:home", vec![lan_ip])?;
    let _ = server.enable_with_ephemeral_port(home_network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("expected bound server address")?;
    let port = addr.port();
    let ca_der = server.ca_cert_der().await;

    let tls_session =
        pair_server_session(&server, "Perimeter TLS Client", TransportSecurityMode::Tls).await?;
    assert_https_perimeter_enforcement(addr, ca_der, &tls_session).await?;

    let _ = server
        .update_settings(loopback_http_settings(port, true))
        .await?;
    let valid_host = format!("127.0.0.1:{port}");

    assert_eq!(
        send_plain_http_once(
            addr,
            &format!(
                "GET /api/health HTTP/1.1\r\nHost: {valid_host}\r\nOrigin: http://{valid_host}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await?
        .status,
        200
    );
    assert_eq!(
        send_plain_http_once(
            addr,
            &format!(
                "GET /api/health HTTP/1.1\r\nHost: {valid_host}\r\nOrigin: https://{valid_host}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await?
        .status,
        403
    );
    assert_eq!(
        send_plain_http_once(
            addr,
            &format!(
                "GET /api/health HTTP/1.1\r\nHost: evil.example:{port}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await?
        .status,
        403
    );
    assert_eq!(
        send_plain_http_once(
            addr,
            &format!(
                "GET /api/health HTTP/1.1\r\nHost: {valid_host}\r\nOrigin: http://evil.example:{port}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await?
        .status,
        403
    );

    let _ = server.disable().await;
    Ok(())
}
