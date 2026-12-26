use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use zeex_core::{SessionId, TransportSecurityMode};
use zeex_protocol::{
    PAIRING_CANCEL_PATH, PAIRING_CHALLENGE_PATH, PAIRING_REVEAL_PATH, PairingChallengeCreated,
    PairingChallengeKind, PairingChallengeRevealed, PairingClaimOutcome,
    compute_sas_client_commit_hex, derive_sas_verification_code, encode_hex_lower, parse_nonce_128,
};
use zeex_server::api::ApiEnvelope;
use zeex_server::auth::{
    AuthConfig, AuthError, DEFAULT_RATE_LIMIT_MAX_FAILURES, DEFAULT_RATE_LIMIT_WINDOW_SECS,
    PcAuthManager,
};
use zeex_server::server::{
    CreatePairingChallengeRequest, PcAccessServer, RevealPairingChallengeRequest,
};
use zeex_server::transport::NetworkIdentity;

use crate::support::{
    TempTestDir, TestResult, WsConnectOutcome, WsFrame, build_tls_client, connect_wss,
    pair_live_manual_sas_over_https, post_json, send_https_request, wait_until_session_removed,
};

fn assert_single_client_rate_limit(manager: &mut PcAuthManager, start: u64) -> TestResult {
    let cert = [0x42_u8; 32];
    let wrong_cert = [0x99_u8; 32];
    let client_nonce = [0x11_u8; 16];
    let bad_commit = compute_sas_client_commit_hex(&client_nonce, &wrong_cert);
    for attempt in 0..DEFAULT_RATE_LIMIT_MAX_FAILURES {
        let attempt_time = start + u64::try_from(attempt)? * 10;
        let created = manager.create_pairing_challenge(
            "192.168.1.99",
            PairingChallengeKind::Manual,
            "Brute Force Client",
            TransportSecurityMode::Tls,
            Some(&bad_commit),
            Some(cert),
            attempt_time,
        )?;
        assert_eq!(
            manager.reveal_manual_pairing(
                "192.168.1.99",
                &created.challenge_id,
                &created.claim_secret,
                &encode_hex_lower(&client_nonce),
                Some(cert),
                attempt_time,
            ),
            Err(AuthError::CertificateCommitmentMismatch)
        );
    }

    let good_commit = compute_sas_client_commit_hex(&client_nonce, &cert);
    assert_eq!(
        manager.create_pairing_challenge(
            "192.168.1.99",
            PairingChallengeKind::Manual,
            "Legit Client During Lockout",
            TransportSecurityMode::Tls,
            Some(&good_commit),
            Some(cert),
            start + 50,
        ),
        Err(AuthError::RateLimited {
            retry_after_secs: DEFAULT_RATE_LIMIT_WINDOW_SECS - 50
        })
    );

    let unlocked_time = start + DEFAULT_RATE_LIMIT_WINDOW_SECS;
    let created = manager.create_pairing_challenge(
        "192.168.1.99",
        PairingChallengeKind::Manual,
        "Unlocked Client",
        TransportSecurityMode::Tls,
        Some(&good_commit),
        Some(cert),
        unlocked_time,
    )?;
    manager.reveal_manual_pairing(
        "192.168.1.99",
        &created.challenge_id,
        &created.claim_secret,
        &encode_hex_lower(&client_nonce),
        Some(cert),
        unlocked_time,
    )?;
    manager.approve_pairing_challenge(
        &created.challenge_id,
        None,
        None,
        None,
        Some(cert),
        unlocked_time,
    )?;
    let PairingClaimOutcome::Approved(unlocked_session) = manager.claim_pairing_challenge(
        "192.168.1.99",
        &created.challenge_id,
        &created.claim_secret,
        unlocked_time,
    )?
    else {
        return Err("expected unlocked session".into());
    };
    assert_eq!(unlocked_session.summary.client_label, "Unlocked Client");
    Ok(())
}

fn assert_split_rate_limits(
    cert: [u8; 32],
    client_nonce: [u8; 16],
    bad_commit: &str,
    good_commit: &str,
) -> TestResult {
    let custom_config = AuthConfig {
        rate_limit_max_failures: 2,
        rate_limit_global_max_failures: 4,
        ..AuthConfig::secure_default()
    };
    let mut split_manager = PcAuthManager::with_config(custom_config)?;
    for offset in 1..=2 {
        let created = split_manager.create_pairing_challenge(
            "client-a",
            PairingChallengeKind::Manual,
            "A",
            TransportSecurityMode::Tls,
            Some(bad_commit),
            Some(cert),
            1_000 + offset,
        )?;
        assert_eq!(
            split_manager.reveal_manual_pairing(
                "client-a",
                &created.challenge_id,
                &created.claim_secret,
                &encode_hex_lower(&client_nonce),
                Some(cert),
                1_000 + offset,
            ),
            Err(AuthError::CertificateCommitmentMismatch)
        );
    }
    assert!(matches!(
        split_manager.create_pairing_challenge(
            "client-a",
            PairingChallengeKind::Manual,
            "A",
            TransportSecurityMode::Tls,
            Some(good_commit),
            Some(cert),
            1_003,
        ),
        Err(AuthError::RateLimited { .. })
    ));
    let client_b = split_manager.create_pairing_challenge(
        "client-b",
        PairingChallengeKind::Manual,
        "B",
        TransportSecurityMode::Tls,
        Some(good_commit),
        Some(cert),
        1_004,
    )?;
    split_manager.reveal_manual_pairing(
        "client-b",
        &client_b.challenge_id,
        &client_b.claim_secret,
        &encode_hex_lower(&client_nonce),
        Some(cert),
        1_004,
    )?;
    split_manager.approve_pairing_challenge(
        &client_b.challenge_id,
        None,
        None,
        None,
        Some(cert),
        1_004,
    )?;
    let PairingClaimOutcome::Approved(client_b_session) = split_manager.claim_pairing_challenge(
        "client-b",
        &client_b.challenge_id,
        &client_b.claim_secret,
        1_004,
    )?
    else {
        return Err("expected client B approved".into());
    };
    assert_eq!(client_b_session.summary.client_label, "B");
    Ok(())
}

fn assert_global_and_split_rate_limits(manager: &mut PcAuthManager, start: u64) -> TestResult {
    let cert = [0x42_u8; 32];
    let wrong_cert = [0x99_u8; 32];
    let client_nonce = [0x22_u8; 16];
    let bad_commit = compute_sas_client_commit_hex(&client_nonce, &wrong_cert);
    let good_commit = compute_sas_client_commit_hex(&client_nonce, &cert);

    for index in 0..DEFAULT_RATE_LIMIT_MAX_FAILURES {
        let client_ip = format!("10.0.0.{}", index + 1);
        let created = manager.create_pairing_challenge(
            &client_ip,
            PairingChallengeKind::Manual,
            "Distributed Probe",
            TransportSecurityMode::Tls,
            Some(&bad_commit),
            Some(cert),
            start + u64::try_from(index)?,
        )?;
        assert_eq!(
            manager.reveal_manual_pairing(
                &client_ip,
                &created.challenge_id,
                &created.claim_secret,
                &encode_hex_lower(&client_nonce),
                Some(cert),
                start + u64::try_from(index)?,
            ),
            Err(AuthError::CertificateCommitmentMismatch)
        );
    }
    assert_eq!(
        manager.create_pairing_challenge(
            "10.0.0.99",
            PairingChallengeKind::Manual,
            "New IP During Global Lockout",
            TransportSecurityMode::Tls,
            Some(&good_commit),
            Some(cert),
            start + 10,
        ),
        Err(AuthError::RateLimited {
            retry_after_secs: DEFAULT_RATE_LIMIT_WINDOW_SECS - 10
        })
    );

    assert_split_rate_limits(cert, client_nonce, &bad_commit, &good_commit)
}

#[test]
fn manual_sas_pairing_verifies_commit_derives_code_cancels_and_enforces_rate_limits() -> TestResult
{
    let mut manager = PcAuthManager::new();
    let base = 3_000_000_000;
    let leaf = [0x42_u8; 32];
    let client_nonce = [0xab_u8; 16];
    let commit = compute_sas_client_commit_hex(&client_nonce, &leaf);

    let created = manager.create_pairing_challenge(
        "192.168.1.20",
        PairingChallengeKind::Manual,
        "Client A",
        TransportSecurityMode::Tls,
        Some(&commit),
        Some(leaf),
        base,
    )?;
    assert_eq!(manager.list_pending_manual_pairings(base), Vec::new());
    let server_nonce_hex = created
        .server_nonce
        .as_deref()
        .ok_or("missing server nonce")?;
    let server_nonce = parse_nonce_128("serverNonce", server_nonce_hex)?;

    let revealed = manager.reveal_manual_pairing(
        "192.168.1.20",
        &created.challenge_id,
        &created.claim_secret,
        &encode_hex_lower(&client_nonce),
        Some(leaf),
        base + 1,
    )?;
    assert_eq!(revealed.challenge_id, created.challenge_id);

    let expected_sas =
        derive_sas_verification_code(&created.challenge_id, &client_nonce, &server_nonce, &leaf);
    let pending_list = manager.list_pending_manual_pairings(base + 1);
    assert_eq!(pending_list.len(), 1);
    assert_eq!(
        pending_list
            .first()
            .and_then(|item| item.verification_code.as_deref()),
        Some(expected_sas.as_str())
    );

    manager.approve_pairing_challenge(
        &created.challenge_id,
        None,
        None,
        None,
        Some(leaf),
        base + 2,
    )?;
    let PairingClaimOutcome::Approved(session) = manager.claim_pairing_challenge(
        "192.168.1.20",
        &created.challenge_id,
        &created.claim_secret,
        base + 3,
    )?
    else {
        return Err("expected approved manual SAS session".into());
    };
    assert_eq!(session.summary.client_label, "Client A");

    let cancelled = manager.create_pairing_challenge(
        "192.168.1.21",
        PairingChallengeKind::Manual,
        "Cancelable HTTP",
        TransportSecurityMode::HttpTrustedNetwork,
        None,
        None,
        base + 10,
    )?;
    assert_eq!(manager.list_pending_manual_pairings(base + 10).len(), 1);
    assert!(manager.cancel_pairing_challenge(
        "192.168.1.21",
        &cancelled.challenge_id,
        &cancelled.claim_secret,
        base + 11,
    )?);
    assert_eq!(manager.list_pending_manual_pairings(base + 11), Vec::new());

    let lockout_start = base + 2_000;
    assert_single_client_rate_limit(&mut manager, lockout_start)?;
    let global_start = lockout_start + (DEFAULT_RATE_LIMIT_WINDOW_SECS * 2) + 10;
    assert_global_and_split_rate_limits(&mut manager, global_start)?;
    Ok(())
}

async fn assert_live_sas_rate_limit_lockout(network: NetworkIdentity) -> TestResult {
    let lockout_state = TempTestDir::create("live-sas-lockout-state")?;
    let lockout_storage = TempTestDir::create("live-sas-lockout-storage")?;
    let lockout_config = AuthConfig {
        rate_limit_max_failures: 3,
        rate_limit_global_max_failures: 3,
        ..AuthConfig::secure_default()
    };
    let lockout_server = PcAccessServer::with_state_storage_and_auth_config(
        lockout_state.path(),
        lockout_storage.path(),
        lockout_config,
    )?;
    let _ = lockout_server.enable_with_ephemeral_port(network).await?;
    let lockout_addr = lockout_server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let lockout_tls = build_tls_client(lockout_server.ca_cert_der().await)?;
    let wrong_cert = [0xee_u8; 32];
    let client_nonce = [0x33_u8; 16];
    let bad_commit = compute_sas_client_commit_hex(&client_nonce, &wrong_cert);

    for _ in 0..3 {
        let (create_status, _, created_env): (_, _, Option<ApiEnvelope<PairingChallengeCreated>>) =
            post_json(
                lockout_addr,
                Arc::clone(&lockout_tls),
                PAIRING_CHALLENGE_PATH,
                None,
                None,
                &CreatePairingChallengeRequest {
                    kind: PairingChallengeKind::Manual,
                    client_label: Some(String::from("MITM Probe")),
                    client_commit: Some(bad_commit.clone()),
                },
            )
            .await?;
        assert_eq!(create_status, 200);
        let created = created_env.ok_or("missing created")?.data;
        let (reveal_status, _, _): (_, _, Option<ApiEnvelope<PairingChallengeRevealed>>) =
            post_json(
                lockout_addr,
                Arc::clone(&lockout_tls),
                PAIRING_REVEAL_PATH,
                None,
                None,
                &RevealPairingChallengeRequest {
                    challenge_id: created.challenge_id,
                    claim_secret: created.claim_secret,
                    client_nonce: encode_hex_lower(&client_nonce),
                },
            )
            .await?;
        assert_eq!(reveal_status, 403);
    }

    let (locked_status, locked_headers, _): (_, _, Option<ApiEnvelope<PairingChallengeCreated>>) =
        post_json(
            lockout_addr,
            lockout_tls,
            PAIRING_CHALLENGE_PATH,
            None,
            None,
            &CreatePairingChallengeRequest {
                kind: PairingChallengeKind::Manual,
                client_label: Some(String::from("After Lockout")),
                client_commit: Some(bad_commit),
            },
        )
        .await?;
    assert_eq!(locked_status, 429);
    assert!(locked_headers.to_ascii_lowercase().contains("retry-after:"));
    let _ = lockout_server.disable().await;
    Ok(())
}

#[tokio::test]
async fn live_https_manual_sas_pairing_rate_limit_lockout_cancel_and_ws_session() -> TestResult {
    let network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 51))],
    )?;
    let phone_session = SessionId::new("android-phone")?;
    assert_live_sas_rate_limit_lockout(network.clone()).await?;

    let clean_state = TempTestDir::create("live-sas-clean-state")?;
    let clean_storage = TempTestDir::create("live-sas-clean-storage")?;
    let server =
        PcAccessServer::with_state_and_storage_dir(clean_state.path(), clean_storage.path())?;
    let _ = server.enable_with_ephemeral_port(network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let tls_client = build_tls_client(server.ca_cert_der().await)?;

    let legacy_resp = send_https_request(
        addr,
        Arc::clone(&tls_client),
        "POST",
        "/api/auth/code/exchange",
        None,
        None,
        Some(r#"{"code":"12345678"}"#),
    )
    .await?;
    assert_eq!(legacy_resp.status, 404);

    let leaf = server.leaf_sha256_bytes().await.ok_or("missing leaf")?;
    let cancel_commit = compute_sas_client_commit_hex(&[0x71_u8; 16], &leaf);
    let (_, _, cancel_created): (_, _, Option<ApiEnvelope<PairingChallengeCreated>>) = post_json(
        addr,
        Arc::clone(&tls_client),
        PAIRING_CHALLENGE_PATH,
        None,
        None,
        &CreatePairingChallengeRequest {
            kind: PairingChallengeKind::Manual,
            client_label: Some(String::from("Cancelled PC")),
            client_commit: Some(cancel_commit),
        },
    )
    .await?;
    let cancel_created = cancel_created.ok_or("missing cancel created")?.data;
    let (cancel_status, _, _): (
        _,
        _,
        Option<ApiEnvelope<zeex_protocol::PairingCancelOutcome>>,
    ) = post_json(
        addr,
        Arc::clone(&tls_client),
        PAIRING_CANCEL_PATH,
        None,
        None,
        &zeex_server::server::CancelPairingChallengeRequest {
            challenge_id: cancel_created.challenge_id,
            claim_secret: cancel_created.claim_secret,
        },
    )
    .await?;
    assert_eq!(cancel_status, 200);

    let issued = pair_live_manual_sas_over_https(
        &server,
        addr,
        Arc::clone(&tls_client),
        &phone_session,
        None,
    )
    .await?;
    assert_eq!(issued.summary.client_label, "ZeEx PC");

    let WsConnectOutcome::Connected(mut ws) = connect_wss(
        addr,
        tls_client,
        &format!("/api/ws?token={}", issued.bearer_token),
        None,
    )
    .await?
    else {
        return Err("expected query-token WS upgrade to succeed".into());
    };
    let bound = ws.read_session_bound(Duration::from_secs(2)).await?;
    assert_eq!(bound.session_id, issued.summary.session_id);
    ws.send_text("{\"type\":\"ping\"}").await?;
    let pong = ws.read_frame(Duration::from_secs(2)).await?;
    assert!(matches!(pong, Some(WsFrame::Text(text)) if text.contains("\"type\":\"pong\"")));

    ws.send_close().await?;
    drop(ws);
    wait_until_session_removed(&server, &issued.summary.session_id).await?;

    let _ = server.disable().await;
    Ok(())
}
