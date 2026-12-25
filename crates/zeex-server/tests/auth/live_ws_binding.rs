use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use rustls::ClientConfig;
use zeex_core::{
    ClientKind, ClipboardMode, ContractVersion, CoreCommand, CoreEvent, SessionId, ZeexError,
};
use zeex_server::api::ApiEnvelope;
use zeex_server::auth::{
    AuthError, DEFAULT_HEARTBEAT_TIMEOUT_SECS, IssuedDownloadToken, IssuedPcSession,
    PcSessionSummary,
};
use zeex_server::server::{ApiErrorResponse, IssueDownloadTokenRequest, PcAccessServer};
use zeex_server::transport::NetworkIdentity;

use crate::support::{
    HttpResponse, LiveWsClient, TempTestDir, TestResult, WsBoundHandshake, WsConnectOutcome,
    WsFrame, build_tls_client, connect_and_bind_ws, connect_wss, pair_live_qr_over_https,
    post_json, send_https_request, wait_until_session_removed,
};

async fn assert_live_pc_commands_and_guards(
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    issued: &IssuedPcSession,
    ws_binding_token: &str,
    phone_session: &SessionId,
) -> Result<IssuedDownloadToken, Box<dyn Error>> {
    let (open_tab_status, _, open_tab_env): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        Arc::clone(&client_config),
        "/api/commands",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        &CoreCommand::OpenTab {
            session_id: issued.summary.session_id.clone(),
            path: String::from("notes"),
        },
    )
    .await?;
    assert_eq!(open_tab_status, 200);
    assert!(matches!(
        open_tab_env.ok_or("missing OpenTab event")?.data,
        CoreEvent::TabOpened { .. }
    ));

    let (clip_status, _, clip_env): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        Arc::clone(&client_config),
        "/api/commands",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        &CoreCommand::SetClipboard {
            session_id: issued.summary.session_id.clone(),
            mode: ClipboardMode::Copy,
            paths: vec![String::from("notes/hello.txt")],
        },
    )
    .await?;
    assert_eq!(clip_status, 200);
    assert!(matches!(
        clip_env.ok_or("missing SetClipboard event")?.data,
        CoreEvent::ClipboardUpdated { .. }
    ));

    let (spoof_status, _, _): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        Arc::clone(&client_config),
        "/api/commands",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        &CoreCommand::ListTrash {
            session_id: phone_session.clone(),
        },
    )
    .await?;
    assert_eq!(spoof_status, 403);

    let (pc_phone_cmd_status, _, _): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        Arc::clone(&client_config),
        "/api/commands",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        &CoreCommand::RevokeAllPcSessions {
            session_id: issued.summary.session_id.clone(),
        },
    )
    .await?;
    assert_eq!(pc_phone_cmd_status, 403);

    let (pc_transport_cmd_status, _, _): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        Arc::clone(&client_config),
        "/api/commands",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        &CoreCommand::ResetPcAccessTransport {
            session_id: issued.summary.session_id.clone(),
        },
    )
    .await?;
    assert_eq!(pc_transport_cmd_status, 403);

    let (dl_status, _, dl_env): (_, _, Option<ApiEnvelope<IssuedDownloadToken>>) = post_json(
        addr,
        client_config,
        "/api/auth/download-token",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        &IssueDownloadTokenRequest {
            relative_path: String::from("notes/hello.txt"),
            is_directory: false,
        },
    )
    .await?;
    assert_eq!(dl_status, 200);
    Ok(dl_env.ok_or("missing IssuedDownloadToken")?.data)
}

async fn assert_closed_session_rejected(
    server: &PcAccessServer,
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    issued: &IssuedPcSession,
    ws_binding_token: &str,
    download_token: &IssuedDownloadToken,
) -> TestResult {
    let status_after_close = send_https_request(
        addr,
        Arc::clone(&client_config),
        "GET",
        "/api/session/status",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        None,
    )
    .await?;
    assert_eq!(status_after_close.status, 401);

    let (cmd_after_close, _, _): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        Arc::clone(&client_config),
        "/api/commands",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        &CoreCommand::ListTrash {
            session_id: issued.summary.session_id.clone(),
        },
    )
    .await?;
    assert_eq!(cmd_after_close, 401);

    let (dl_after_close_http, _, _): (_, _, Option<ApiEnvelope<IssuedDownloadToken>>) = post_json(
        addr,
        Arc::clone(&client_config),
        "/api/auth/download-token",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        &IssueDownloadTokenRequest {
            relative_path: String::from("notes/hello.txt"),
            is_directory: false,
        },
    )
    .await?;
    assert_eq!(dl_after_close_http, 401);

    let reconnect_outcome =
        connect_wss(addr, client_config, "/api/ws", Some(&issued.bearer_token)).await?;
    assert!(matches!(
        reconnect_outcome,
        WsConnectOutcome::Rejected { status: 401, .. }
    ));

    let dl_after_close = server
        .with_auth_mut(|auth| {
            auth.consume_download_token(
                &download_token.token,
                "notes/hello.txt",
                false,
                PcAccessServer::now_unix_secs(),
            )
        })
        .await;
    assert_eq!(dl_after_close, Err(AuthError::InvalidDownloadToken));

    let runtime_snapshot_after_close = server
        .with_runtime(|runtime| {
            runtime
                .sessions()
                .session_snapshot(&issued.summary.session_id)
        })
        .await;
    assert!(matches!(
        runtime_snapshot_after_close,
        Err(ZeexError::NotFound { .. })
    ));
    Ok(())
}

async fn assert_second_client_ws_conflict(
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    bearer_token: &str,
) -> TestResult {
    let outcome = connect_wss(addr, client_config, "/api/ws", Some(bearer_token)).await?;
    let WsConnectOutcome::Rejected { status, body } = outcome else {
        return Err("expected second WebSocket connection with same token to be rejected".into());
    };
    assert_eq!(status, 409);
    let err: ApiEnvelope<ApiErrorResponse> = serde_json::from_str(&body)?;
    assert_eq!(err.data.code, "session_already_bound");
    Ok(())
}

async fn assert_last_tab_replaced(
    server: &PcAccessServer,
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    issued: &IssuedPcSession,
    bound: &WsBoundHandshake,
) -> TestResult {
    let initial_snapshot = server
        .with_runtime(|runtime| {
            runtime
                .sessions()
                .session_snapshot(&issued.summary.session_id)
        })
        .await?;
    assert_eq!(initial_snapshot.client_kind, ClientKind::PcNative);
    assert_eq!(initial_snapshot.tabs.len(), 1);
    let (status, _, response): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        client_config,
        "/api/commands",
        Some(&issued.bearer_token),
        Some(&bound.ws_binding_token),
        &CoreCommand::CloseTab {
            session_id: bound.session_id.clone(),
            tab_id: initial_snapshot.active_tab_id.clone(),
        },
    )
    .await?;
    assert_eq!(status, 200);
    let closed = response.ok_or("missing CloseTab event")?;
    assert_eq!(closed.contract_version, ContractVersion::current());
    assert_eq!(
        closed.data,
        CoreEvent::TabClosed {
            session_id: bound.session_id.clone(),
            tab_id: initial_snapshot.active_tab_id.clone(),
        }
    );
    let replacement = server
        .with_runtime(|runtime| runtime.sessions().session_snapshot(&bound.session_id))
        .await?;
    assert_eq!(replacement.tabs.len(), 1);
    assert_ne!(replacement.active_tab_id, initial_snapshot.active_tab_id);
    assert_eq!(
        replacement
            .active_tab()
            .ok_or("missing replacement tab")?
            .current_path,
        ""
    );
    Ok(())
}

#[tokio::test]
async fn live_https_closing_last_folder_tab_keeps_access_until_ws_disconnects() -> TestResult {
    let state_dir = TempTestDir::create("live-qr-state")?;
    let storage_dir = TempTestDir::create("live-qr-storage")?;
    fs::create_dir_all(storage_dir.path().join("notes"))?;
    fs::write(storage_dir.path().join("notes").join("hello.txt"), b"hello")?;

    let server = PcAccessServer::with_state_and_storage_dir(state_dir.path(), storage_dir.path())?;
    let network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50))],
    )?;
    let _ = server.enable_with_ephemeral_port(network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let client_config = build_tls_client(server.ca_cert_der().await)?;
    let phone_session = SessionId::new("android-phone")?;

    let issued = pair_live_qr_over_https(
        &server,
        addr,
        Arc::clone(&client_config),
        &phone_session,
        "Work PC",
        Some("Approved Desktop Client"),
    )
    .await?;
    assert_eq!(issued.summary.client_label, "Approved Desktop Client");
    assert!(!issued.summary.ws_connected);

    let (mut ws, bound) =
        connect_and_bind_ws(addr, Arc::clone(&client_config), &issued.bearer_token).await?;
    assert_eq!(bound.session_id, issued.summary.session_id);
    assert_ne!(bound.connection_id.as_str(), "");
    assert_eq!(bound.heartbeat_timeout_secs, DEFAULT_HEARTBEAT_TIMEOUT_SECS);

    assert_last_tab_replaced(&server, addr, Arc::clone(&client_config), &issued, &bound).await?;

    let status_resp = send_https_request(
        addr,
        Arc::clone(&client_config),
        "GET",
        "/api/session/status",
        Some(&issued.bearer_token),
        Some(&bound.ws_binding_token),
        None,
    )
    .await?;
    assert_eq!(status_resp.status, 200);
    let status_env: ApiEnvelope<PcSessionSummary> = serde_json::from_str(&status_resp.body)?;
    assert!(status_env.data.ws_connected);

    ws.send_text("{\"type\":\"ping\"}").await?;
    let pong = ws.read_frame(Duration::from_secs(2)).await?;
    assert!(matches!(pong, Some(WsFrame::Text(text)) if text.contains("\"type\":\"pong\"")));

    let download_token = assert_live_pc_commands_and_guards(
        addr,
        Arc::clone(&client_config),
        &issued,
        &bound.ws_binding_token,
        &phone_session,
    )
    .await?;

    assert_second_client_ws_conflict(addr, Arc::clone(&client_config), &issued.bearer_token)
        .await?;

    ws.send_text("{\"type\":\"heartbeat\"}").await?;
    let still_alive_pong = ws.read_frame(Duration::from_secs(2)).await?;
    assert!(matches!(
        still_alive_pong,
        Some(WsFrame::Text(text)) if text.contains("\"type\":\"pong\"")
    ));

    ws.send_close().await?;
    drop(ws);

    wait_until_session_removed(&server, &issued.summary.session_id).await?;
    assert_closed_session_rejected(
        &server,
        addr,
        client_config,
        &issued,
        &bound.ws_binding_token,
        &download_token,
    )
    .await?;

    let _ = server.disable().await;
    Ok(())
}

#[tokio::test]
async fn live_https_concurrent_ws_upgrades_bind_exclusively_to_single_client() -> TestResult {
    let state_dir = TempTestDir::create("live-race-state")?;
    let storage_dir = TempTestDir::create("live-race-storage")?;
    let server = PcAccessServer::with_state_and_storage_dir(state_dir.path(), storage_dir.path())?;
    let network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 54))],
    )?;
    let _ = server.enable_with_ephemeral_port(network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let tls_client = build_tls_client(server.ca_cert_der().await)?;
    let phone_session = SessionId::new("android-phone")?;

    let issued = pair_live_qr_over_https(
        &server,
        addr,
        Arc::clone(&tls_client),
        &phone_session,
        "Concurrent Client",
        None,
    )
    .await?;

    let (r1, r2, r3, r4) = tokio::join!(
        connect_wss(
            addr,
            Arc::clone(&tls_client),
            "/api/ws",
            Some(&issued.bearer_token),
        ),
        connect_wss(
            addr,
            Arc::clone(&tls_client),
            "/api/ws",
            Some(&issued.bearer_token),
        ),
        connect_wss(
            addr,
            Arc::clone(&tls_client),
            "/api/ws",
            Some(&issued.bearer_token),
        ),
        connect_wss(
            addr,
            Arc::clone(&tls_client),
            "/api/ws",
            Some(&issued.bearer_token),
        ),
    );

    let mut winner: Option<Box<LiveWsClient>> = None;
    let mut conflict_count = 0_usize;
    for outcome in [r1?, r2?, r3?, r4?] {
        match outcome {
            WsConnectOutcome::Connected(client) => {
                assert!(
                    winner.is_none(),
                    "at most one concurrent WebSocket upgrade may bind a PC session"
                );
                winner = Some(client);
            }
            WsConnectOutcome::Rejected { status, body } => {
                assert_eq!(status, 409);
                let err: ApiEnvelope<ApiErrorResponse> = serde_json::from_str(&body)?;
                assert_eq!(err.data.code, "session_already_bound");
                conflict_count += 1;
            }
        }
    }
    assert_eq!(conflict_count, 3);
    let mut winning_ws = winner.ok_or("expected one concurrent WebSocket upgrade to succeed")?;
    let winning_bound = winning_ws
        .read_session_bound(Duration::from_secs(2))
        .await?;
    assert_eq!(winning_bound.session_id, issued.summary.session_id);

    winning_ws.send_text("{\"type\":\"ping\"}").await?;
    let pong = winning_ws.read_frame(Duration::from_secs(2)).await?;
    assert!(matches!(pong, Some(WsFrame::Text(text)) if text.contains("\"type\":\"pong\"")));

    winning_ws.send_close().await?;
    drop(winning_ws);
    wait_until_session_removed(&server, &issued.summary.session_id).await?;

    let post_close = connect_wss(addr, tls_client, "/api/ws", Some(&issued.bearer_token)).await?;
    assert!(matches!(
        post_close,
        WsConnectOutcome::Rejected { status: 401, .. }
    ));

    let _ = server.disable().await;
    Ok(())
}

fn assert_http_error_code(
    resp: &HttpResponse,
    expected_status: u16,
    expected_code: &str,
) -> TestResult {
    assert_eq!(resp.status, expected_status);
    let err: ApiEnvelope<ApiErrorResponse> = serde_json::from_str(&resp.body)?;
    assert_eq!(err.data.code, expected_code);
    Ok(())
}

async fn assert_pre_ws_http_rejected(
    server: &PcAccessServer,
    addr: SocketAddr,
    tls_client: Arc<ClientConfig>,
    issued: &IssuedPcSession,
) -> TestResult {
    let status_resp = send_https_request(
        addr,
        Arc::clone(&tls_client),
        "GET",
        "/api/session/status",
        Some(&issued.bearer_token),
        None,
        None,
    )
    .await?;
    assert_http_error_code(&status_resp, 403, "session_ws_not_bound")?;

    let open_tab_body = serde_json::to_string(&CoreCommand::OpenTab {
        session_id: issued.summary.session_id.clone(),
        path: String::from("notes"),
    })?;
    let cmd_resp = send_https_request(
        addr,
        Arc::clone(&tls_client),
        "POST",
        "/api/commands",
        Some(&issued.bearer_token),
        None,
        Some(&open_tab_body),
    )
    .await?;
    assert_http_error_code(&cmd_resp, 403, "session_ws_not_bound")?;

    let dl_body = serde_json::to_string(&IssueDownloadTokenRequest {
        relative_path: String::from("notes/hello.txt"),
        is_directory: false,
    })?;
    let dl_resp = send_https_request(
        addr,
        tls_client,
        "POST",
        "/api/auth/download-token",
        Some(&issued.bearer_token),
        None,
        Some(&dl_body),
    )
    .await?;
    assert_http_error_code(&dl_resp, 403, "session_ws_not_bound")?;

    let snapshot = server
        .with_runtime(|runtime| {
            runtime
                .sessions()
                .session_snapshot(&issued.summary.session_id)
        })
        .await?;
    assert_eq!(snapshot.tabs.len(), 1);
    assert_eq!(
        server
            .with_auth(|auth| auth.active_download_token_count(PcAccessServer::now_unix_secs()))
            .await,
        0
    );
    Ok(())
}

async fn assert_client_b_http_hijack_rejected(
    server: &PcAccessServer,
    addr: SocketAddr,
    tls_client: Arc<ClientConfig>,
    client_a: &IssuedPcSession,
    other_session_binding: &str,
    expected_tabs: usize,
    expected_dl_count: usize,
) -> TestResult {
    let open_tab_body = serde_json::to_string(&CoreCommand::OpenTab {
        session_id: client_a.summary.session_id.clone(),
        path: String::from("notes"),
    })?;
    let dl_body = serde_json::to_string(&IssueDownloadTokenRequest {
        relative_path: String::from("notes/hello.txt"),
        is_directory: false,
    })?;

    for bad_binding in [
        None,
        Some("zx_wsb_forged_token"),
        Some(other_session_binding),
    ] {
        let cmd_resp = send_https_request(
            addr,
            Arc::clone(&tls_client),
            "POST",
            "/api/commands",
            Some(&client_a.bearer_token),
            bad_binding,
            Some(&open_tab_body),
        )
        .await?;
        assert_http_error_code(&cmd_resp, 403, "invalid_ws_binding")?;

        let dl_resp = send_https_request(
            addr,
            Arc::clone(&tls_client),
            "POST",
            "/api/auth/download-token",
            Some(&client_a.bearer_token),
            bad_binding,
            Some(&dl_body),
        )
        .await?;
        assert_http_error_code(&dl_resp, 403, "invalid_ws_binding")?;

        let status_resp = send_https_request(
            addr,
            Arc::clone(&tls_client),
            "GET",
            "/api/session/status",
            Some(&client_a.bearer_token),
            bad_binding,
            None,
        )
        .await?;
        assert_http_error_code(&status_resp, 403, "invalid_ws_binding")?;
    }

    let snapshot = server
        .with_runtime(|runtime| {
            runtime
                .sessions()
                .session_snapshot(&client_a.summary.session_id)
        })
        .await?;
    assert_eq!(snapshot.tabs.len(), expected_tabs);
    assert_eq!(
        server
            .with_auth(|auth| auth.active_download_token_count(PcAccessServer::now_unix_secs()))
            .await,
        expected_dl_count
    );
    Ok(())
}

async fn execute_client_a_bound_actions(
    addr: SocketAddr,
    tls_client: Arc<ClientConfig>,
    client_a: &IssuedPcSession,
    ws_binding_token: &str,
) -> Result<IssuedDownloadToken, Box<dyn Error>> {
    let (open_status, _, open_env): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        Arc::clone(&tls_client),
        "/api/commands",
        Some(&client_a.bearer_token),
        Some(ws_binding_token),
        &CoreCommand::OpenTab {
            session_id: client_a.summary.session_id.clone(),
            path: String::from("notes"),
        },
    )
    .await?;
    assert_eq!(open_status, 200);
    assert!(matches!(
        open_env.ok_or("missing Client A TabOpened")?.data,
        CoreEvent::TabOpened { .. }
    ));

    let (dl_status, _, dl_env): (_, _, Option<ApiEnvelope<IssuedDownloadToken>>) = post_json(
        addr,
        tls_client,
        "/api/auth/download-token",
        Some(&client_a.bearer_token),
        Some(ws_binding_token),
        &IssueDownloadTokenRequest {
            relative_path: String::from("notes/hello.txt"),
            is_directory: false,
        },
    )
    .await?;
    assert_eq!(dl_status, 200);
    Ok(dl_env.ok_or("missing Client A download token")?.data)
}

#[tokio::test]
async fn live_https_second_client_cannot_reuse_session_over_http_without_active_ws_binding()
-> TestResult {
    let state_dir = TempTestDir::create("live-ws-binding-state")?;
    let storage_dir = TempTestDir::create("live-ws-binding-storage")?;
    fs::create_dir_all(storage_dir.path().join("notes"))?;
    fs::write(storage_dir.path().join("notes").join("hello.txt"), b"hello")?;

    let server = PcAccessServer::with_state_and_storage_dir(state_dir.path(), storage_dir.path())?;
    let network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 55))],
    )?;
    let _ = server.enable_with_ephemeral_port(network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let tls_client = build_tls_client(server.ca_cert_der().await)?;
    let phone_session = SessionId::new("android-phone")?;

    let client_a = pair_live_qr_over_https(
        &server,
        addr,
        Arc::clone(&tls_client),
        &phone_session,
        "Client A",
        None,
    )
    .await?;
    assert_pre_ws_http_rejected(&server, addr, Arc::clone(&tls_client), &client_a).await?;

    let (mut ws_a, bound_a) =
        connect_and_bind_ws(addr, Arc::clone(&tls_client), &client_a.bearer_token).await?;
    assert_eq!(bound_a.session_id, client_a.summary.session_id);
    let dl_a = execute_client_a_bound_actions(
        addr,
        Arc::clone(&tls_client),
        &client_a,
        &bound_a.ws_binding_token,
    )
    .await?;

    let client_c = pair_live_qr_over_https(
        &server,
        addr,
        Arc::clone(&tls_client),
        &phone_session,
        "Client C",
        None,
    )
    .await?;
    let (mut ws_c, bound_c) =
        connect_and_bind_ws(addr, Arc::clone(&tls_client), &client_c.bearer_token).await?;

    assert_second_client_ws_conflict(addr, Arc::clone(&tls_client), &client_a.bearer_token).await?;
    assert_client_b_http_hijack_rejected(
        &server,
        addr,
        Arc::clone(&tls_client),
        &client_a,
        &bound_c.ws_binding_token,
        2,
        1,
    )
    .await?;

    ws_a.send_close().await?;
    drop(ws_a);
    wait_until_session_removed(&server, &client_a.summary.session_id).await?;
    assert_closed_session_rejected(
        &server,
        addr,
        Arc::clone(&tls_client),
        &client_a,
        &bound_a.ws_binding_token,
        &dl_a,
    )
    .await?;

    ws_c.send_close().await?;
    drop(ws_c);
    let _ = server.disable().await;
    Ok(())
}
