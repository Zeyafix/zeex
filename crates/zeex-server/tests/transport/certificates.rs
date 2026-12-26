use std::error::Error;
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use rustls::version::{TLS12, TLS13};
use rustls::{
    ClientConfig, ClientConnection, ProtocolVersion, ServerConfig, ServerConnection, StreamOwned,
};
use rustls_pki_types::ServerName;
use zeex_server::transport::{
    CA_CERT_FILE_NAME, CA_KEY_FILE_NAME, TlsCertificateManager, TlsError, sha256_fingerprint,
};

use crate::support::{TempTestDir, TestResult, build_client_config};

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
