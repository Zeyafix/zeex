use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::Value;
use tokio::time::timeout;
use zeex_client::{Client, Endpoint, RemoteFailure, SessionUpdate, SessionUpdates};
use zeex_core::{
    ClientKind, ClipboardMode, CoreCommand, CoreEvent, SessionAction, SessionId,
    TransportSecurityMode, ZeexError,
};
use zeex_server::server::PcAccessServer;

use crate::support::{
    CliSession, TestResult, assert_cli_command_rejected, cli_binary, data_type, network,
    pair_windows_client_via_qr, start_tls_server,
};

async fn wait_for_client_fs_change(
    updates: &mut SessionUpdates<'_>,
    expected_path: &str,
) -> TestResult {
    for _ in 0..16 {
        let update = timeout(Duration::from_secs(5), updates.recv()).await??;
        if let SessionUpdate::FsChanged {
            own_change: false,
            affected_paths,
            ..
        } = update
            && affected_paths.iter().any(|path| path == expected_path)
        {
            return Ok(());
        }
    }
    Err(format!("did not receive client fs_changed for {expected_path}").into())
}

async fn assert_wrong_fingerprint_rejected(url: &str) -> TestResult {
    let bad_pin = "00".repeat(32);
    assert!(
        Endpoint::start_manual_pairing(url, Some(&bad_pin), None)
            .await
            .is_err()
    );

    let bad_cli = Command::new(cli_binary())
        .args([
            "--json",
            "session",
            "--server-url",
            url,
            "--tls-fingerprint",
            &bad_pin,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;
    assert!(!bad_cli.status.success());
    let stderr = String::from_utf8_lossy(&bad_cli.stderr).to_lowercase();
    assert!(stderr.contains("fingerprint") || stderr.contains("tls"));
    Ok(())
}

async fn assert_remote_policy_mutations_denied(
    server: &PcAccessServer,
    url: &str,
    pin: &str,
    windows: &Client,
    phone_id: &SessionId,
) -> TestResult {
    let mut http_settings = server.settings().await;
    http_settings.security_mode = TransportSecurityMode::HttpTrustedNetwork;
    http_settings.allow_http_override_acknowledged = true;

    let windows_policy = windows
        .execute(&CoreCommand::UpdatePcAccessTransport {
            session_id: windows.session_id().clone(),
            settings: http_settings.clone(),
        })
        .await;
    assert!(matches!(
        windows_policy,
        Err(RemoteFailure::Core(ZeexError::PermissionDenied { .. }))
    ));

    let windows_pending = windows
        .execute(&CoreCommand::ListPendingPcPairings {
            session_id: windows.session_id().clone(),
        })
        .await;
    assert!(matches!(
        windows_pending,
        Err(RemoteFailure::Core(ZeexError::PermissionDenied { .. }))
    ));

    let windows_revoke = windows
        .execute(&CoreCommand::RevokePcSession {
            session_id: windows.session_id().clone(),
            target_session_id: phone_id.clone(),
        })
        .await;
    assert!(matches!(
        windows_revoke,
        Err(RemoteFailure::Core(ZeexError::PermissionDenied { .. }))
    ));

    let cli_policy_cmd = serde_json::json!({
        "type": "update_pc_access_transport",
        "settings": http_settings,
    });
    assert_cli_command_rejected(
        server,
        phone_id,
        url,
        pin,
        &cli_policy_cmd.to_string(),
        None,
        "permission_denied",
    )
    .await?;

    assert_cli_command_rejected(
        server,
        phone_id,
        url,
        pin,
        r#"{"type":"list_pending_pc_pairings"}"#,
        None,
        "permission_denied",
    )
    .await?;
    Ok(())
}

async fn verify_session_isolation_snapshots(
    server: &PcAccessServer,
    phone_id: &SessionId,
    windows: &Client,
    cli_session_id: &SessionId,
) -> TestResult {
    let (phone_snap, win_snap, cli_snap) = server
        .with_runtime(|runtime| {
            Ok::<_, ZeexError>((
                runtime.sessions().session_snapshot(phone_id)?,
                runtime.sessions().session_snapshot(windows.session_id())?,
                runtime.sessions().session_snapshot(cli_session_id)?,
            ))
        })
        .await?;

    assert_eq!(phone_snap.client_kind, ClientKind::Android);
    assert_eq!(
        phone_snap.active_tab().map(|tab| tab.current_path.as_str()),
        Some("docs")
    );
    assert!(
        phone_snap.clipboard.as_ref().is_some_and(
            |clip| clip.mode == ClipboardMode::Copy && clip.entries == ["docs/seed.txt"]
        )
    );

    assert_eq!(
        win_snap.active_tab().map(|tab| tab.current_path.as_str()),
        Some("media")
    );
    assert!(win_snap.clipboard.is_none());
    assert!(
        win_snap
            .active_tab()
            .is_some_and(|tab| tab.selection.contains("media/photo.png"))
    );

    assert_eq!(
        cli_snap.active_tab().map(|tab| tab.current_path.as_str()),
        Some("shared")
    );
    assert!(cli_snap.clipboard.is_none());
    assert!(
        cli_snap
            .active_tab()
            .is_some_and(|tab| tab.selection.contains("shared/agent.txt"))
    );
    Ok(())
}

async fn verify_isolated_sessions_and_live_updates(
    server: &PcAccessServer,
    phone_id: &SessionId,
    windows: &Client,
    cli: &mut CliSession,
    cli_session_id: &SessionId,
) -> TestResult {
    let mut win_updates = windows.subscribe()?;

    server
        .execute_phone_command(CoreCommand::OpenTab {
            session_id: phone_id.clone(),
            path: "docs".into(),
        })
        .await?;
    server
        .execute_phone_command(CoreCommand::Session {
            session_id: phone_id.clone(),
            action: SessionAction::SelectOnly {
                path: "docs/seed.txt".into(),
            },
        })
        .await?;
    server
        .execute_phone_command(CoreCommand::Session {
            session_id: phone_id.clone(),
            action: SessionAction::CopySelected,
        })
        .await?;

    let CoreEvent::TabOpened {
        tab_id: win_extra_tab,
        ..
    } = windows
        .execute(&CoreCommand::OpenTab {
            session_id: windows.session_id().clone(),
            path: "media".into(),
        })
        .await?
    else {
        return Err("expected windows tab opened".into());
    };
    windows
        .execute(&CoreCommand::Session {
            session_id: windows.session_id().clone(),
            action: SessionAction::SelectOnly {
                path: "media/photo.png".into(),
            },
        })
        .await?;

    let cli_tab = cli
        .send_and_recv(r#"{"type":"open_tab","path":"shared"}"#)
        .await?;
    assert_eq!(data_type(&cli_tab), Some("tab_opened"));
    let cli_sel = cli
        .send_and_recv(
            r#"{"type":"session","action":{"type":"select_only","path":"shared/agent.txt"}}"#,
        )
        .await?;
    assert_eq!(data_type(&cli_sel), Some("session_state"));

    server
        .execute_phone_command(CoreCommand::CreateFile {
            session_id: phone_id.clone(),
            path: "docs/from-phone.txt".into(),
        })
        .await?;
    wait_for_client_fs_change(&mut win_updates, "docs/from-phone.txt").await?;
    cli.wait_for_fs_change("docs/from-phone.txt").await?;

    let cli_create = cli
        .send_and_recv(r#"{"type":"create_file","path":"shared/from-cli.txt"}"#)
        .await?;
    assert_eq!(data_type(&cli_create), Some("entry_created"));
    wait_for_client_fs_change(&mut win_updates, "shared/from-cli.txt").await?;

    verify_session_isolation_snapshots(server, phone_id, windows, cli_session_id).await?;

    windows
        .execute(&CoreCommand::CloseTab {
            session_id: windows.session_id().clone(),
            tab_id: win_extra_tab,
        })
        .await?;
    let still_alive = windows
        .execute(&CoreCommand::Session {
            session_id: windows.session_id().clone(),
            action: SessionAction::GetSnapshot,
        })
        .await?;
    assert!(matches!(still_alive, CoreEvent::SessionState { .. }));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_windows_and_cli_share_server_with_isolated_sessions_live_updates_and_policy_guards()
-> TestResult {
    let (_dir, server, url, pin, phone_id) = start_tls_server("sessions").await?;
    assert_wrong_fingerprint_rejected(&url).await?;

    let windows = pair_windows_client_via_qr(&server, &url, &phone_id).await?;
    let mut cli =
        CliSession::spawn_and_approve(&server, &phone_id, &url, Some(&pin), None, None).await?;

    let cli_snap_reply = cli
        .send_and_recv(r#"{"type":"session","action":{"type":"get_snapshot"}}"#)
        .await?;
    let cli_session_id = SessionId::new(
        cli_snap_reply
            .pointer("/data/snapshot/sessionId")
            .and_then(Value::as_str)
            .ok_or("missing cli session id")?,
    )?;
    assert_ne!(&cli_session_id, windows.session_id());

    assert_remote_policy_mutations_denied(&server, &url, &pin, &windows, &phone_id).await?;
    verify_isolated_sessions_and_live_updates(
        &server,
        &phone_id,
        &windows,
        &mut cli,
        &cli_session_id,
    )
    .await?;

    server
        .execute_phone_command(CoreCommand::RevokePcSession {
            session_id: phone_id.clone(),
            target_session_id: cli_session_id,
        })
        .await?;
    let (revoked_status, _) = cli.wait_terminated().await?;
    assert!(!revoked_status.success());

    let win_still_ok = windows
        .execute(&CoreCommand::ListDirectory {
            session_id: windows.session_id().clone(),
            tab_id: server
                .with_runtime(|runtime| {
                    Ok::<_, ZeexError>(
                        runtime
                            .sessions()
                            .session_snapshot(windows.session_id())?
                            .active_tab_id,
                    )
                })
                .await?,
            path: "shared".into(),
        })
        .await?;
    assert!(matches!(win_still_ok, CoreEvent::DirectoryListed { .. }));

    windows.disconnect().await;
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trusted_http_network_changes_follow_auto_reset_policy_for_windows_and_cli() -> TestResult {
    let (_dir, server, _url, _pin, phone_id) = start_tls_server("http-reset").await?;

    let mut keep_http = server.settings().await;
    keep_http.security_mode = TransportSecurityMode::HttpTrustedNetwork;
    keep_http.allow_http_override_acknowledged = true;
    keep_http.auto_reset_http_to_tls_on_network_change = false;
    keep_http.auto_reset_http_to_tls_on_disable = true;
    server
        .execute_phone_command(CoreCommand::UpdatePcAccessTransport {
            session_id: phone_id.clone(),
            settings: keep_http,
        })
        .await?;
    assert_eq!(
        server.effective_mode().await,
        TransportSecurityMode::HttpTrustedNetwork
    );

    let _ = server.on_network_changed(network(2)?).await?;
    assert_eq!(
        server.effective_mode().await,
        TransportSecurityMode::HttpTrustedNetwork
    );

    let http_port = server
        .local_addr()
        .await
        .ok_or("missing http listener")?
        .port();
    let http_url = format!("http://127.0.0.1:{http_port}");
    let win_http = pair_windows_client_via_qr(&server, &http_url, &phone_id).await?;
    let mut cli_http =
        CliSession::spawn_and_approve(&server, &phone_id, &http_url, None, None, None).await?;
    let http_snap = cli_http
        .send_and_recv(r#"{"type":"session","action":{"type":"get_snapshot"}}"#)
        .await?;
    assert_eq!(data_type(&http_snap), Some("session_state"));

    let mut reset_http = server.settings().await;
    reset_http.auto_reset_http_to_tls_on_network_change = true;
    server
        .execute_phone_command(CoreCommand::UpdatePcAccessTransport {
            session_id: phone_id.clone(),
            settings: reset_http,
        })
        .await?;

    let _ = server.on_network_changed(network(3)?).await?;
    assert_eq!(server.effective_mode().await, TransportSecurityMode::Tls);
    timeout(Duration::from_secs(5), win_http.closed()).await?;
    let (ended_status, _) = cli_http.wait_terminated().await?;
    assert!(!ended_status.success());

    let tls_port = server
        .local_addr()
        .await
        .ok_or("missing tls listener")?
        .port();
    let tls_url = format!("https://127.0.0.1:{tls_port}");
    let pending =
        Endpoint::start_manual_pairing(&tls_url, None, Some("Windows ZeEx".into())).await?;
    assert!(pending.verification_code().is_some());
    server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: phone_id.clone(),
            challenge_id: pending.challenge_id().to_owned(),
            verification_nonce: None,
            observed_cert_sha256: None,
            client_label: None,
        })
        .await?;
    let reconnected = pending
        .claim()
        .await?
        .ok_or("expected approved reconnect client")?;
    reconnected
        .execute(&CoreCommand::GetContractVersion)
        .await?;
    reconnected.disconnect().await;
    server.disable().await;
    Ok(())
}
