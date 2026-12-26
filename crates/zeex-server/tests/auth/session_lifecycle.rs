use std::fs;

use zeex_core::{
    ClientKind, CoreCommand, CoreRuntime, INTERNAL_TEMP_DIR_NAME, LOCAL_RUNTIME_STATE_FILE_NAME,
    SessionId, TransportSecurityMode, ZeexError,
};
use zeex_server::auth::{
    AuthError, DEFAULT_HEARTBEAT_TIMEOUT_SECS, DEFAULT_INITIAL_WS_CONNECT_TIMEOUT_SECS,
    IssuedPcSession, PcAuthManager, PcSessionSummary,
};
use zeex_server::server::{PcAccessCoordinator, PcAccessServer};

use crate::support::{TempTestDir, TestResult, pair_via_qr};

fn assert_unbound_and_stale_session_expiry(
    manager: &mut PcAuthManager,
    unbound_client: &IssuedPcSession,
    stale_client: &IssuedPcSession,
    stale_bound_id: &zeex_server::auth::WsConnectionId,
    healthy_client: &IssuedPcSession,
    healthy_bound_id: &zeex_server::auth::WsConnectionId,
    start: u64,
) -> TestResult {
    let before_connect_timeout = start + DEFAULT_INITIAL_WS_CONNECT_TIMEOUT_SECS - 1;
    assert!(
        manager
            .authenticate_bearer(&unbound_client.bearer_token, before_connect_timeout)
            .is_ok()
    );
    let at_connect_timeout = start + DEFAULT_INITIAL_WS_CONNECT_TIMEOUT_SECS;
    assert_eq!(
        manager.authenticate_bearer(&unbound_client.bearer_token, at_connect_timeout),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.bind_ws_connection(&unbound_client.bearer_token, at_connect_timeout),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.sweep_expired(at_connect_timeout),
        vec![unbound_client.summary.session_id.clone()]
    );

    let stale_before_timeout = start + 1 + DEFAULT_HEARTBEAT_TIMEOUT_SECS - 1;
    let _ = manager.record_ws_heartbeat(
        &healthy_client.summary.session_id,
        healthy_bound_id,
        stale_before_timeout,
    )?;
    assert!(
        manager
            .authenticate_bearer(&stale_client.bearer_token, stale_before_timeout)
            .is_ok()
    );

    let stale_timeout = start + 1 + DEFAULT_HEARTBEAT_TIMEOUT_SECS;
    let _ = manager.record_ws_heartbeat(
        &healthy_client.summary.session_id,
        healthy_bound_id,
        stale_timeout,
    )?;
    assert_eq!(
        manager.authenticate_bearer(&stale_client.bearer_token, stale_timeout),
        Err(AuthError::UnauthorizedSession)
    );
    assert!(!manager.is_ws_connection_alive(
        &stale_client.summary.session_id,
        stale_bound_id,
        stale_timeout,
    ));
    let swept_stale = manager.sweep_expired(stale_timeout);
    assert_eq!(swept_stale, vec![stale_client.summary.session_id.clone()]);

    let remaining = manager.list_active_sessions(stale_timeout);
    assert_eq!(remaining.len(), 1);
    let only_session = remaining
        .first()
        .ok_or("expected healthy session to remain")?;
    assert_eq!(only_session.session_id, healthy_client.summary.session_id);
    assert!(only_session.ws_connected);
    Ok(())
}

fn assert_bound_session_token_checks(
    manager: &PcAuthManager,
    closing_client: &IssuedPcSession,
    closing_bound: &zeex_server::auth::BoundWsSession,
    healthy_bound: &zeex_server::auth::BoundWsSession,
    start: u64,
) {
    assert!(!format!("{closing_bound:?}").contains(&closing_bound.ws_binding_token));
    assert_eq!(
        manager.authenticate_bound_session(&closing_client.bearer_token, "zx_wsb_wrong", start + 1),
        Err(AuthError::InvalidWsBinding)
    );
    assert!(
        manager
            .authenticate_bound_session(
                &closing_client.bearer_token,
                &closing_bound.ws_binding_token,
                start + 1,
            )
            .is_ok()
    );
    assert_eq!(
        manager.authenticate_bound_session(
            &closing_client.bearer_token,
            &healthy_bound.ws_binding_token,
            start + 2,
        ),
        Err(AuthError::InvalidWsBinding)
    );
}

#[test]
fn session_lifecycle_enforces_exclusive_ws_binding_immediate_disconnect_and_ttl() -> TestResult {
    let mut manager = PcAuthManager::new();
    let start = 4_000_000_000;

    let unbound_client = pair_via_qr(
        &mut manager,
        "Never Bound Client",
        TransportSecurityMode::Tls,
        start,
    )?;
    let closing_client = pair_via_qr(
        &mut manager,
        "Closing Client",
        TransportSecurityMode::Tls,
        start,
    )?;
    let stale_client = pair_via_qr(
        &mut manager,
        "Stale Client",
        TransportSecurityMode::Tls,
        start,
    )?;
    let healthy_client = pair_via_qr(
        &mut manager,
        "Healthy Client",
        TransportSecurityMode::Tls,
        start,
    )?;

    assert_eq!(
        manager.authenticate_bound_session(&closing_client.bearer_token, "zx_wsb_unused", start),
        Err(AuthError::SessionWsNotBound)
    );

    let closing_bound = manager.bind_ws_connection(&closing_client.bearer_token, start + 1)?;
    assert!(closing_bound.summary.ws_connected);
    assert_eq!(
        manager.bind_ws_connection(&closing_client.bearer_token, start + 2),
        Err(AuthError::SessionAlreadyBound)
    );

    let stale_bound = manager.bind_ws_connection(&stale_client.bearer_token, start + 1)?;
    let healthy_bound = manager.bind_ws_connection(&healthy_client.bearer_token, start + 1)?;
    assert_bound_session_token_checks(
        &manager,
        &closing_client,
        &closing_bound,
        &healthy_bound,
        start,
    );

    assert_eq!(
        manager.record_ws_heartbeat(
            &closing_bound.summary.session_id,
            &healthy_bound.connection_id,
            start + 3,
        ),
        Err(AuthError::WsConnectionMismatch)
    );
    assert_eq!(
        manager.disconnect_ws(
            &closing_bound.summary.session_id,
            &healthy_bound.connection_id,
        ),
        Err(AuthError::WsConnectionMismatch)
    );

    assert!(manager.disconnect_ws(
        &closing_bound.summary.session_id,
        &closing_bound.connection_id,
    )?);
    assert_eq!(
        manager.authenticate_bearer(&closing_client.bearer_token, start + 3),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.authenticate_bound_session(
            &closing_client.bearer_token,
            &closing_bound.ws_binding_token,
            start + 3,
        ),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.bind_ws_connection(&closing_client.bearer_token, start + 3),
        Err(AuthError::UnauthorizedSession)
    );
    assert!(!manager.disconnect_ws(
        &closing_bound.summary.session_id,
        &closing_bound.connection_id,
    )?);

    assert_unbound_and_stale_session_expiry(
        &mut manager,
        &unbound_client,
        &stale_client,
        &stale_bound.connection_id,
        &healthy_client,
        &healthy_bound.connection_id,
        start,
    )
}

#[test]
fn phone_revocation_terminates_single_all_and_http_only_sessions() -> TestResult {
    let mut manager = PcAuthManager::new();
    let now = 5_000_000_000;

    let tls_one = pair_via_qr(
        &mut manager,
        "TLS Client 1",
        TransportSecurityMode::Tls,
        now,
    )?;
    let tls_two = pair_via_qr(
        &mut manager,
        "TLS Client 2",
        TransportSecurityMode::Tls,
        now + 1,
    )?;
    let http_one = pair_via_qr(
        &mut manager,
        "HTTP Trusted 1",
        TransportSecurityMode::HttpTrustedNetwork,
        now + 2,
    )?;
    let http_two = pair_via_qr(
        &mut manager,
        "HTTP Trusted 2",
        TransportSecurityMode::HttpTrustedNetwork,
        now + 3,
    )?;
    let tls_one_bound = manager.bind_ws_connection(&tls_one.bearer_token, now + 4)?;

    assert_eq!(manager.list_active_sessions(now + 4).len(), 4);

    assert!(manager.revoke_session(&tls_one.summary.session_id));
    assert!(!manager.revoke_session(&tls_one.summary.session_id));
    assert!(!manager.revoke_session(&SessionId::new("pc-nonexistent")?));
    assert_eq!(
        manager.authenticate_bearer(&tls_one.bearer_token, now + 5),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.bind_ws_connection(&tls_one.bearer_token, now + 5),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.record_ws_heartbeat(
            &tls_one_bound.summary.session_id,
            &tls_one_bound.connection_id,
            now + 5,
        ),
        Err(AuthError::UnauthorizedSession)
    );
    assert!(!manager.disconnect_ws(
        &tls_one_bound.summary.session_id,
        &tls_one_bound.connection_id,
    )?);

    let revoked_http =
        manager.revoke_sessions_by_transport(TransportSecurityMode::HttpTrustedNetwork);
    let mut expected_http = vec![
        http_one.summary.session_id.clone(),
        http_two.summary.session_id.clone(),
    ];
    expected_http.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    assert_eq!(revoked_http, expected_http);
    assert_eq!(
        manager.authenticate_bearer(&http_one.bearer_token, now + 6),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.authenticate_bearer(&http_two.bearer_token, now + 6),
        Err(AuthError::UnauthorizedSession)
    );
    assert!(
        manager
            .authenticate_bearer(&tls_two.bearer_token, now + 6)
            .is_ok()
    );

    let revoked_all = manager.revoke_all_sessions();
    assert_eq!(revoked_all, vec![tls_two.summary.session_id.clone()]);
    assert_eq!(manager.revoke_all_sessions(), Vec::<SessionId>::new());
    assert_eq!(
        manager.list_active_sessions(now + 7),
        Vec::<PcSessionSummary>::new()
    );
    assert_eq!(
        manager.authenticate_bearer(&tls_two.bearer_token, now + 7),
        Err(AuthError::UnauthorizedSession)
    );
    Ok(())
}

#[tokio::test]
async fn reopening_pc_state_cannot_restore_access_or_impersonate_the_phone() -> TestResult {
    let state = TempTestDir::create("restart-state")?;
    let storage = TempTestDir::create("restart-storage")?;
    let now = PcAccessServer::now_unix_secs();
    let server = PcAccessServer::with_state_and_storage_dir(state.path(), storage.path())?;
    let issued = server
        .with_auth_mut(|auth| pair_via_qr(auth, "Office", TransportSecurityMode::Tls, now))
        .await?;
    let bound = server
        .with_auth_mut(|auth| auth.bind_ws_connection(&issued.bearer_token, now))
        .await?;
    server
        .with_runtime(CoreRuntime::save_persisted_state)
        .await?;
    drop(server);

    let saved = fs::read_to_string(
        storage
            .path()
            .join(INTERNAL_TEMP_DIR_NAME)
            .join(LOCAL_RUNTIME_STATE_FILE_NAME),
    )?;
    assert!(!saved.contains(&issued.bearer_token));
    assert!(!saved.contains(&bound.ws_binding_token));
    let runtime = CoreRuntime::open_persisted(storage.path())?;
    let id = issued.summary.session_id;
    assert_eq!(runtime.sessions().client_kind(&id)?, ClientKind::PcNative);
    let restarted =
        PcAccessServer::new(PcAccessCoordinator::with_state_dir(state.path())?, runtime);
    restarted
        .with_auth(|auth| {
            assert_eq!(auth.session_ids(), Vec::<SessionId>::new());
            assert_eq!(
                auth.authenticate_bound_session(&issued.bearer_token, &bound.ws_binding_token, now),
                Err(AuthError::UnauthorizedSession)
            );
        })
        .await;
    for command in [
        CoreCommand::ListPendingPcPairings {
            session_id: id.clone(),
        },
        CoreCommand::ResetPcAccessTransport {
            session_id: id.clone(),
        },
    ] {
        assert!(matches!(
            restarted.execute_phone_command(command).await,
            Err(ZeexError::PermissionDenied { .. })
        ));
    }
    let cli = SessionId::new("cli")?;
    restarted
        .with_runtime_mut(|rt| {
            rt.sessions_mut()
                .create_session(cli.clone(), ClientKind::Cli)
        })
        .await?;
    assert!(matches!(
        restarted
            .execute_phone_command(CoreCommand::ListPcSessions {
                session_id: cli.clone()
            })
            .await,
        Err(ZeexError::PermissionDenied { .. })
    ));
    let phone = SessionId::new("phone")?;
    restarted
        .execute_phone_command(CoreCommand::OpenTab {
            session_id: phone.clone(),
            path: String::new(),
        })
        .await?;
    restarted.revoke_all_sessions().await;
    restarted
        .with_runtime(|rt| {
            assert_eq!(
                rt.sessions().list_session_ids(),
                vec![cli.clone(), phone.clone()]
            );
            assert_eq!(rt.sessions().client_kind(&cli), Ok(ClientKind::Cli));
            assert_eq!(rt.sessions().client_kind(&phone), Ok(ClientKind::Android));
        })
        .await;
    Ok(())
}
