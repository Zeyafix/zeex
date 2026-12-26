use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use rustls_pki_types::{CertificateDer, ServerName};
use tokio::net::TcpStream as TokioTcpStream;
use zeex_core::{
    ContractVersion, CoreCommand, CoreEvent, PcAccessTransportSettings, TransportSecurityMode,
};
use zeex_server::api::{ApiEnvelope, HealthSnapshot};
use zeex_server::auth::{AuthError, IssuedPcSession, PcSessionSummary};
use zeex_server::server::{PcAccessServer, WS_BINDING_HEADER_NAME};
use zeex_server::transport::NetworkIdentity;

use crate::support::{
    TempTestDir, TestResult, loopback_http_settings, loopback_tls_settings, pair_server_session,
    send_http1_request, send_https_once, send_plain_http_once, status_request,
};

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
