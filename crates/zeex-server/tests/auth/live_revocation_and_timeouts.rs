use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use rustls::ClientConfig;
use zeex_core::{CoreCommand, CoreEvent, SessionId, ZeexError};
use zeex_server::api::ApiEnvelope;
use zeex_server::auth::{AuthConfig, AuthError, IssuedDownloadToken, IssuedPcSession};
use zeex_server::server::{IssueDownloadTokenRequest, PcAccessServer};
use zeex_server::transport::NetworkIdentity;

use crate::support::{
    LiveWsClient, TempTestDir, TestResult, WsConnectOutcome, WsFrame, build_tls_client,
    connect_wss, pair_live_manual_sas_over_https, pair_live_qr_over_https, post_json,
    send_https_request, wait_for_ws_close_frame, wait_until_session_removed,
};

struct ConnectedPcClient {
    session: IssuedPcSession,
    ws_binding_token: String,
    ws: LiveWsClient,
}

async fn setup_two_connected_pc_sessions(
    server: &PcAccessServer,
    addr: SocketAddr,
    tls_client: Arc<ClientConfig>,
    phone_session: &SessionId,
) -> Result<(ConnectedPcClient, ConnectedPcClient), Box<dyn Error>> {
    let pc_a = pair_live_qr_over_https(
        server,
        addr,
        Arc::clone(&tls_client),
        phone_session,
        "PC Client A",
        None,
    )
    .await?;
    let pc_b = pair_live_manual_sas_over_https(
        server,
        addr,
        Arc::clone(&tls_client),
        phone_session,
        Some("PC Client B"),
    )
    .await?;

    let WsConnectOutcome::Connected(mut ws_a) = connect_wss(
        addr,
        Arc::clone(&tls_client),
        "/api/ws",
        Some(&pc_a.bearer_token),
    )
    .await?
    else {
        return Err("expected PC Client A WS connect".into());
    };
    let bound_a = ws_a.read_session_bound(Duration::from_secs(2)).await?;
    let WsConnectOutcome::Connected(mut ws_b) =
        connect_wss(addr, tls_client, "/api/ws", Some(&pc_b.bearer_token)).await?
    else {
        return Err("expected PC Client B WS connect".into());
    };
    let bound_b = ws_b.read_session_bound(Duration::from_secs(2)).await?;
    Ok((
        ConnectedPcClient {
            session: pc_a,
            ws_binding_token: bound_a.ws_binding_token,
            ws: *ws_a,
        },
        ConnectedPcClient {
            session: pc_b,
            ws_binding_token: bound_b.ws_binding_token,
            ws: *ws_b,
        },
    ))
}

async fn assert_single_and_bulk_revocation(
    server: &PcAccessServer,
    addr: SocketAddr,
    tls_client: Arc<ClientConfig>,
    phone_session: &SessionId,
    client_a: &mut ConnectedPcClient,
    dl_a: &IssuedDownloadToken,
    client_b: &mut ConnectedPcClient,
) -> TestResult {
    let CoreEvent::PcSessionRevoked { revoked, .. } = server
        .execute_phone_command(CoreCommand::RevokePcSession {
            session_id: phone_session.clone(),
            target_session_id: client_a.session.summary.session_id.clone(),
        })
        .await?
    else {
        return Err("expected PcSessionRevoked".into());
    };
    assert!(revoked);

    let close_a = wait_for_ws_close_frame(&mut client_a.ws, Duration::from_secs(2)).await?;
    assert_eq!(close_a, Some((4000, String::from("session revoked"))));

    let status_a = send_https_request(
        addr,
        Arc::clone(&tls_client),
        "GET",
        "/api/session/status",
        Some(&client_a.session.bearer_token),
        Some(&client_a.ws_binding_token),
        None,
    )
    .await?;
    assert_eq!(status_a.status, 401);
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::pending_conflict_count)
            .await,
        0
    );
    assert!(
        server
            .with_runtime(|runtime| runtime
                .sessions()
                .session_snapshot(&client_a.session.summary.session_id))
            .await
            .is_err()
    );
    assert_eq!(
        server
            .with_auth_mut(|auth| {
                auth.consume_download_token(
                    &dl_a.token,
                    "src/doc.txt",
                    false,
                    PcAccessServer::now_unix_secs(),
                )
            })
            .await,
        Err(AuthError::InvalidDownloadToken)
    );

    client_b.ws.send_text("{\"type\":\"ping\"}").await?;
    let pong_b = client_b.ws.read_frame(Duration::from_secs(2)).await?;
    assert!(matches!(pong_b, Some(WsFrame::Text(text)) if text.contains("\"type\":\"pong\"")));

    let CoreEvent::AllPcSessionsRevoked {
        revoked_session_ids,
        ..
    } = server
        .execute_phone_command(CoreCommand::RevokeAllPcSessions {
            session_id: phone_session.clone(),
        })
        .await?
    else {
        return Err("expected AllPcSessionsRevoked".into());
    };
    assert_eq!(
        revoked_session_ids,
        vec![client_b.session.summary.session_id.clone()]
    );

    let close_b = wait_for_ws_close_frame(&mut client_b.ws, Duration::from_secs(2)).await?;
    assert_eq!(close_b, Some((4000, String::from("session revoked"))));

    let status_b = send_https_request(
        addr,
        tls_client,
        "GET",
        "/api/session/status",
        Some(&client_b.session.bearer_token),
        Some(&client_b.ws_binding_token),
        None,
    )
    .await?;
    assert_eq!(status_b.status, 401);
    assert!(
        server
            .with_runtime(|runtime| runtime
                .sessions()
                .session_snapshot(&client_b.session.summary.session_id))
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn live_https_phone_revocation_immediately_closes_ws_rejects_http_and_wipes_core_session()
-> TestResult {
    let state_dir = TempTestDir::create("live-revoke-state")?;
    let storage_dir = TempTestDir::create("live-revoke-storage")?;
    fs::create_dir_all(storage_dir.path().join("src"))?;
    fs::create_dir_all(storage_dir.path().join("dst"))?;
    fs::write(storage_dir.path().join("src").join("doc.txt"), b"new")?;
    fs::write(storage_dir.path().join("dst").join("doc.txt"), b"old")?;

    let server = PcAccessServer::with_state_and_storage_dir(state_dir.path(), storage_dir.path())?;
    let network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 52))],
    )?;
    let _ = server.enable_with_ephemeral_port(network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let tls_client = build_tls_client(server.ca_cert_der().await)?;
    let phone_session = SessionId::new("android-phone")?;

    let (mut client_a, mut client_b) =
        setup_two_connected_pc_sessions(&server, addr, Arc::clone(&tls_client), &phone_session)
            .await?;

    let (conflict_status, _, conflict_env): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        Arc::clone(&tls_client),
        "/api/commands",
        Some(&client_a.session.bearer_token),
        Some(&client_a.ws_binding_token),
        &CoreCommand::CopyEntries {
            session_id: client_a.session.summary.session_id.clone(),
            sources: vec![String::from("src/doc.txt")],
            destination_dir: String::from("dst"),
            conflict_resolution: None,
        },
    )
    .await?;
    assert_eq!(conflict_status, 200);
    assert!(matches!(
        conflict_env.ok_or("missing ConflictRequired")?.data,
        CoreEvent::ConflictRequired { .. }
    ));
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::pending_conflict_count)
            .await,
        1
    );

    let (_, _, dl_a_env): (_, _, Option<ApiEnvelope<IssuedDownloadToken>>) = post_json(
        addr,
        Arc::clone(&tls_client),
        "/api/auth/download-token",
        Some(&client_a.session.bearer_token),
        Some(&client_a.ws_binding_token),
        &IssueDownloadTokenRequest {
            relative_path: String::from("src/doc.txt"),
            is_directory: false,
        },
    )
    .await?;
    let dl_a = dl_a_env
        .ok_or("missing download token for PC Client A")?
        .data;

    let CoreEvent::PcSessionsListed { sessions, .. } = server
        .execute_phone_command(CoreCommand::ListPcSessions {
            session_id: phone_session.clone(),
        })
        .await?
    else {
        return Err("expected PcSessionsListed".into());
    };
    assert_eq!(sessions.len(), 2);
    assert!(sessions.iter().all(|session| session.ws_connected));

    let pc_self_revoke = server
        .execute_phone_command(CoreCommand::RevokeAllPcSessions {
            session_id: client_a.session.summary.session_id.clone(),
        })
        .await;
    assert!(matches!(
        pc_self_revoke,
        Err(ZeexError::PermissionDenied { .. })
    ));

    assert_single_and_bulk_revocation(
        &server,
        addr,
        tls_client,
        &phone_session,
        &mut client_a,
        &dl_a,
        &mut client_b,
    )
    .await?;

    let _ = server.disable().await;
    Ok(())
}

#[tokio::test]
async fn live_https_ws_heartbeat_timeout_and_unbound_initial_timeout_terminate_sessions()
-> TestResult {
    let state_dir = TempTestDir::create("live-timeout-state")?;
    let storage_dir = TempTestDir::create("live-timeout-storage")?;
    let short_config = AuthConfig {
        initial_ws_connect_timeout_secs: 1,
        heartbeat_timeout_secs: 2,
        ..AuthConfig::secure_default()
    };
    let server = PcAccessServer::with_state_storage_and_auth_config(
        state_dir.path(),
        storage_dir.path(),
        short_config,
    )?;
    let network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 53))],
    )?;
    let _ = server.enable_with_ephemeral_port(network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let tls_client = build_tls_client(server.ca_cert_der().await)?;
    let phone_session = SessionId::new("android-phone")?;

    let unbound = pair_live_qr_over_https(
        &server,
        addr,
        Arc::clone(&tls_client),
        &phone_session,
        "Unbound Client",
        None,
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(2_200)).await;
    let unbound_status = send_https_request(
        addr,
        Arc::clone(&tls_client),
        "GET",
        "/api/session/status",
        Some(&unbound.bearer_token),
        None,
        None,
    )
    .await?;
    assert_eq!(unbound_status.status, 401);
    wait_until_session_removed(&server, &unbound.summary.session_id).await?;

    let silent = pair_live_qr_over_https(
        &server,
        addr,
        Arc::clone(&tls_client),
        &phone_session,
        "Silent Client",
        None,
    )
    .await?;
    let WsConnectOutcome::Connected(mut ws_silent) = connect_wss(
        addr,
        Arc::clone(&tls_client),
        "/api/ws",
        Some(&silent.bearer_token),
    )
    .await?
    else {
        return Err("expected silent client WS connect".into());
    };
    let silent_bound = ws_silent.read_session_bound(Duration::from_secs(2)).await?;
    assert_eq!(silent_bound.heartbeat_timeout_secs, 2);

    let close_info = wait_for_ws_close_frame(&mut ws_silent, Duration::from_secs(5)).await?;
    assert_eq!(close_info, Some((4001, String::from("session expired"))));
    wait_until_session_removed(&server, &silent.summary.session_id).await?;

    let silent_status = send_https_request(
        addr,
        Arc::clone(&tls_client),
        "GET",
        "/api/session/status",
        Some(&silent.bearer_token),
        Some(&silent_bound.ws_binding_token),
        None,
    )
    .await?;
    assert_eq!(silent_status.status, 401);

    let _ = server.disable().await;
    Ok(())
}
