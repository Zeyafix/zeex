use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use rustls_pki_types::{CertificateDer, ServerName};
use zeex_core::{PcAccessTransportSettings, TransportSecurityMode, ZeexError};
use zeex_server::api::ApiEnvelope;
use zeex_server::server::{ApiErrorResponse, PcAccessServer, WS_BINDING_HEADER_NAME};
use zeex_server::transport::{
    LocalBindHost, NetworkIdentity, PerimeterPolicy, PerimeterViolation, is_local_interface_ip,
    validate_bind_host, validate_transport_settings,
};

use crate::support::{
    BoundServerSession, TempTestDir, TestResult, loopback_http_settings, pair_server_session,
    send_https_once, send_plain_http_once, status_request,
};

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
