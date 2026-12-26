use std::error::Error;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use rustls_pki_types::{CertificateDer, ServerName};
use tokio::net::TcpStream as TokioTcpStream;
use zeex_core::{CoreCommand, PcAccessTransportSettings, TransportSecurityMode};
use zeex_server::api::{ApiEnvelope, HealthSnapshot};
use zeex_server::auth::{AuthError, PairingChallengeKind};
use zeex_server::server::{PcAccessServer, WS_BINDING_HEADER_NAME};
use zeex_server::transport::NetworkIdentity;

use crate::support::{
    BoundServerSession, TempTestDir, TestResult, loopback_http_settings, pair_server_session,
    send_http1_request, send_https_once, send_plain_http_once, status_request,
};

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
