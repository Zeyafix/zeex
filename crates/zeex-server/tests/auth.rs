#![forbid(unsafe_code)]

use std::error::Error;

use zeex_core::{SessionId, TransportSecurityMode};
use zeex_server::auth::{
    AuthConfig, AuthError, DEFAULT_DISCONNECT_GRACE_SECS, DEFAULT_DOWNLOAD_TOKEN_TTL_SECS,
    DEFAULT_HEARTBEAT_TIMEOUT_SECS, DEFAULT_MAX_PENDING_QR_CHALLENGES, DEFAULT_PAIRING_CODE_DIGITS,
    DEFAULT_PAIRING_CODE_TTL_SECS, DEFAULT_QR_CHALLENGE_TTL_SECS, DEFAULT_RATE_LIMIT_MAX_FAILURES,
    DEFAULT_RATE_LIMIT_WINDOW_SECS, DownloadAuthorization, IssuedPcSession, PcAuthManager,
    PcSessionSummary, QrChallengeStatus, QrClaimOutcome, QrPairingPayload, constant_time_eq,
    sha256_hex,
};

type TestResult = Result<(), Box<dyn Error>>;

fn pair_via_qr(
    manager: &mut PcAuthManager,
    label: &str,
    mode: TransportSecurityMode,
    now_unix_secs: u64,
) -> Result<IssuedPcSession, Box<dyn Error>> {
    let created = manager.create_qr_challenge(label, mode, now_unix_secs)?;
    let parsed = QrPairingPayload::parse(&created.qr_payload)?;
    manager.approve_qr_challenge(
        &parsed.challenge_id,
        &parsed.verification_nonce,
        now_unix_secs,
    )?;
    match manager.claim_qr_challenge(&created.challenge_id, &created.claim_secret, now_unix_secs)? {
        QrClaimOutcome::Approved(session) => Ok(session),
        other => Err(format!("expected approved QR claim, got {other:?}").into()),
    }
}

fn alternate_code(code: &str, primary: &str, fallback: &str) -> &'static str {
    if code == primary {
        if primary == "00000000" {
            "99999999"
        } else if primary == "11111111" {
            "22222222"
        } else {
            "44444444"
        }
    } else if fallback == "00000000" {
        "00000000"
    } else if fallback == "11111111" {
        "11111111"
    } else {
        "33333333"
    }
}

fn assert_single_client_rate_limit(manager: &mut PcAuthManager, start: u64) -> TestResult {
    let active_code = manager.generate_pairing_code(start)?;
    let wrong_code = alternate_code(&active_code.code, "00000000", "00000000");
    for attempt in 0..DEFAULT_RATE_LIMIT_MAX_FAILURES {
        let attempt_time = start + u64::try_from(attempt)? * 10;
        assert_eq!(
            manager.exchange_pairing_code(
                "192.168.1.99",
                wrong_code,
                "Brute Force Tab",
                TransportSecurityMode::Tls,
                attempt_time,
            ),
            Err(AuthError::InvalidPairingCode)
        );
    }

    assert_eq!(
        manager.exchange_pairing_code(
            "192.168.1.99",
            &active_code.code,
            "Legit Tab During Lockout",
            TransportSecurityMode::Tls,
            start + 50,
        ),
        Err(AuthError::RateLimited {
            retry_after_secs: DEFAULT_RATE_LIMIT_WINDOW_SECS - 50
        })
    );

    let unlocked_time = start + DEFAULT_RATE_LIMIT_WINDOW_SECS;
    let fresh_code = manager.generate_pairing_code(unlocked_time)?;
    let unlocked_session = manager.exchange_pairing_code(
        "192.168.1.99",
        &fresh_code.code,
        "Unlocked Tab",
        TransportSecurityMode::Tls,
        unlocked_time,
    )?;
    assert_eq!(unlocked_session.summary.client_label, "Unlocked Tab");
    Ok(())
}

fn assert_global_and_split_rate_limits(manager: &mut PcAuthManager, start: u64) -> TestResult {
    let global_code = manager.generate_pairing_code(start)?;
    let wrong_global_code = alternate_code(&global_code.code, "11111111", "11111111");
    for index in 0..DEFAULT_RATE_LIMIT_MAX_FAILURES {
        let client_ip = format!("10.0.0.{}", index + 1);
        assert_eq!(
            manager.exchange_pairing_code(
                &client_ip,
                wrong_global_code,
                "Distributed Probe",
                TransportSecurityMode::Tls,
                start + u64::try_from(index)?,
            ),
            Err(AuthError::InvalidPairingCode)
        );
    }
    assert_eq!(
        manager.exchange_pairing_code(
            "10.0.0.99",
            &global_code.code,
            "New IP During Global Lockout",
            TransportSecurityMode::Tls,
            start + 10,
        ),
        Err(AuthError::RateLimited {
            retry_after_secs: DEFAULT_RATE_LIMIT_WINDOW_SECS - 10
        })
    );

    let custom_config = AuthConfig {
        rate_limit_max_failures: 2,
        rate_limit_global_max_failures: 4,
        ..AuthConfig::secure_default()
    };
    let mut split_manager = PcAuthManager::with_config(custom_config)?;
    let split_code = split_manager.generate_pairing_code(1_000)?;
    let wrong_split = alternate_code(&split_code.code, "33333333", "33333333");
    for offset in 1..=2 {
        assert_eq!(
            split_manager.exchange_pairing_code(
                "client-a",
                wrong_split,
                "A",
                TransportSecurityMode::Tls,
                1_000 + offset,
            ),
            Err(AuthError::InvalidPairingCode)
        );
    }
    assert!(matches!(
        split_manager.exchange_pairing_code(
            "client-a",
            &split_code.code,
            "A",
            TransportSecurityMode::Tls,
            1_003,
        ),
        Err(AuthError::RateLimited { .. })
    ));
    let client_b_session = split_manager.exchange_pairing_code(
        "client-b",
        &split_code.code,
        "B",
        TransportSecurityMode::Tls,
        1_004,
    )?;
    assert_eq!(client_b_session.summary.client_label, "B");
    Ok(())
}

fn assert_download_revocation_and_bounds(
    manager: &mut PcAuthManager,
    session_http: &IssuedPcSession,
    now: u64,
) -> TestResult {
    let revoked_session_token = manager.issue_download_token(
        &session_http.bearer_token,
        "music/song.mp3",
        false,
        now + 5,
    )?;
    let _ = manager.revoke_sessions_by_transport(TransportSecurityMode::HttpTrustedNetwork);
    assert_eq!(
        manager.consume_download_token(
            &revoked_session_token.token,
            "music/song.mp3",
            false,
            now + 6,
        ),
        Err(AuthError::InvalidDownloadToken)
    );

    let expired_parent = pair_via_qr(
        manager,
        "Short Lived Parent",
        TransportSecurityMode::Tls,
        now + 10,
    )?;
    let _ = manager.mark_ws_connected(&expired_parent.bearer_token, now + 10)?;
    let _ = manager.mark_ws_disconnected(&expired_parent.bearer_token, now + 11)?;
    let orphan_token = manager.issue_download_token(
        &expired_parent.bearer_token,
        "archive.zip",
        false,
        now + 12,
    )?;
    assert_eq!(
        manager.consume_download_token(
            &orphan_token.token,
            "archive.zip",
            false,
            now + 11 + DEFAULT_DISCONNECT_GRACE_SECS,
        ),
        Err(AuthError::InvalidDownloadToken)
    );

    let bounded_config = AuthConfig {
        max_download_tokens: 2,
        ..AuthConfig::secure_default()
    };
    let mut bounded = PcAuthManager::with_config(bounded_config)?;
    let bounded_session = pair_via_qr(&mut bounded, "Bounded", TransportSecurityMode::Tls, now)?;
    let _ = bounded.issue_download_token(&bounded_session.bearer_token, "a.txt", false, now)?;
    let _ = bounded.issue_download_token(&bounded_session.bearer_token, "b.txt", false, now)?;
    assert_eq!(bounded.active_download_token_count(now), 2);
    assert_eq!(
        bounded.issue_download_token(&bounded_session.bearer_token, "c.txt", false, now),
        Err(AuthError::TooManyDownloadTokens { limit: 2 })
    );
    let after_ttl = now + DEFAULT_DOWNLOAD_TOKEN_TTL_SECS;
    let _ = bounded.record_heartbeat(&bounded_session.bearer_token, after_ttl)?;
    let recovered =
        bounded.issue_download_token(&bounded_session.bearer_token, "c.txt", false, after_ttl)?;
    assert_eq!(recovered.relative_path, "c.txt");
    assert_eq!(bounded.active_download_token_count(after_ttl), 1);
    Ok(())
}

#[test]
fn qr_pairing_requires_phone_approval_and_prevents_replay_or_wrong_secret() -> TestResult {
    let mut manager = PcAuthManager::new();
    let now = 1_700_000_000;

    let created = manager.create_qr_challenge("Chrome Desktop", TransportSecurityMode::Tls, now)?;
    assert_eq!(
        created.expires_at_unix_secs,
        now + DEFAULT_QR_CHALLENGE_TTL_SECS
    );
    assert!(!created.qr_payload.contains(&created.claim_secret));
    assert!(!format!("{created:?}").contains(&created.claim_secret));

    let payload = QrPairingPayload::parse(&created.qr_payload)?;
    assert_eq!(payload.version, 1);
    assert_eq!(payload.challenge_id, created.challenge_id);
    assert_ne!(payload.verification_nonce, created.claim_secret);

    assert_eq!(
        manager.inspect_qr_challenge(&created.challenge_id, "wrong-nonce", now),
        Err(AuthError::ChallengeVerificationFailed)
    );
    let details =
        manager.inspect_qr_challenge(&created.challenge_id, &payload.verification_nonce, now)?;
    assert_eq!(details.client_label, "Chrome Desktop");
    assert_eq!(details.transport_mode, TransportSecurityMode::Tls);
    assert_eq!(details.status, QrChallengeStatus::Pending);

    assert_eq!(
        manager.claim_qr_challenge(&created.challenge_id, &created.claim_secret, now + 5)?,
        QrClaimOutcome::Pending
    );
    assert_eq!(
        manager.claim_qr_challenge(&created.challenge_id, &payload.verification_nonce, now + 5),
        Err(AuthError::InvalidClaimSecret)
    );
    assert_eq!(
        manager.approve_qr_challenge(&created.challenge_id, "wrong-nonce", now + 10),
        Err(AuthError::ChallengeVerificationFailed)
    );

    manager.approve_qr_challenge(&created.challenge_id, &payload.verification_nonce, now + 10)?;
    assert_eq!(
        manager.approve_qr_challenge(&created.challenge_id, &payload.verification_nonce, now + 11),
        Err(AuthError::ChallengeAlreadyFinalized)
    );

    assert_eq!(
        manager.claim_qr_challenge(&created.challenge_id, "attacker-secret", now + 12),
        Err(AuthError::InvalidClaimSecret)
    );

    let outcome =
        manager.claim_qr_challenge(&created.challenge_id, &created.claim_secret, now + 15)?;
    let QrClaimOutcome::Approved(issued) = outcome else {
        return Err("expected approved session on valid claim".into());
    };
    assert_eq!(issued.summary.client_label, "Chrome Desktop");
    assert_eq!(issued.summary.transport_mode, TransportSecurityMode::Tls);
    assert_eq!(issued.summary.created_at_unix_secs, now + 15);
    assert!(!issued.summary.ws_connected);

    assert!(!format!("{issued:?}").contains(&issued.bearer_token));
    assert!(!format!("{manager:?}").contains(&issued.bearer_token));
    let active_json = serde_json::to_string(&manager.list_active_sessions(now + 15))?;
    assert!(!active_json.contains(&issued.bearer_token));

    let verified = manager.authenticate_bearer(&issued.bearer_token, now + 16)?;
    assert_eq!(verified, issued.summary);

    assert_eq!(
        manager.claim_qr_challenge(&created.challenge_id, &created.claim_secret, now + 16),
        Err(AuthError::ChallengeNotFound)
    );
    Ok(())
}

#[test]
fn qr_pairing_supports_rejection_and_ttl_expiration() -> TestResult {
    let mut manager = PcAuthManager::new();
    let now = 2_000_000_000;

    let rejected_pending =
        manager.create_qr_challenge("Firefox Tab", TransportSecurityMode::Tls, now)?;
    let rejected_payload = QrPairingPayload::parse(&rejected_pending.qr_payload)?;
    manager.reject_qr_challenge(&rejected_pending.challenge_id)?;
    assert_eq!(
        manager.reject_qr_challenge(&rejected_pending.challenge_id),
        Err(AuthError::ChallengeAlreadyFinalized)
    );
    assert_eq!(
        manager.approve_qr_challenge(
            &rejected_pending.challenge_id,
            &rejected_payload.verification_nonce,
            now + 1
        ),
        Err(AuthError::ChallengeAlreadyFinalized)
    );
    assert_eq!(
        manager.claim_qr_challenge(
            &rejected_pending.challenge_id,
            &rejected_pending.claim_secret,
            now + 2
        )?,
        QrClaimOutcome::Rejected
    );
    assert_eq!(
        manager.claim_qr_challenge(
            &rejected_pending.challenge_id,
            &rejected_pending.claim_secret,
            now + 3
        ),
        Err(AuthError::ChallengeNotFound)
    );

    let revoked_before_claim =
        manager.create_qr_challenge("Edge Tab", TransportSecurityMode::Tls, now)?;
    let revoked_payload = QrPairingPayload::parse(&revoked_before_claim.qr_payload)?;
    manager.approve_qr_challenge(
        &revoked_before_claim.challenge_id,
        &revoked_payload.verification_nonce,
        now + 1,
    )?;
    manager.reject_qr_challenge(&revoked_before_claim.challenge_id)?;
    assert_eq!(
        manager.claim_qr_challenge(
            &revoked_before_claim.challenge_id,
            &revoked_before_claim.claim_secret,
            now + 2
        )?,
        QrClaimOutcome::Rejected
    );

    let expiring = manager.create_qr_challenge("Safari Tab", TransportSecurityMode::Tls, now)?;
    let expiring_payload = QrPairingPayload::parse(&expiring.qr_payload)?;
    let expiry_time = now + DEFAULT_QR_CHALLENGE_TTL_SECS;
    assert_eq!(
        manager.approve_qr_challenge(
            &expiring.challenge_id,
            &expiring_payload.verification_nonce,
            expiry_time
        ),
        Err(AuthError::ChallengeExpired)
    );
    assert_eq!(
        manager.claim_qr_challenge(&expiring.challenge_id, "wrong-secret", expiry_time),
        Err(AuthError::InvalidClaimSecret)
    );
    assert_eq!(
        manager.claim_qr_challenge(&expiring.challenge_id, &expiring.claim_secret, expiry_time)?,
        QrClaimOutcome::Expired
    );
    assert_eq!(
        manager.claim_qr_challenge(&expiring.challenge_id, &expiring.claim_secret, expiry_time),
        Err(AuthError::ChallengeNotFound)
    );

    let flood_start = expiry_time + 10;
    for index in 0..DEFAULT_MAX_PENDING_QR_CHALLENGES {
        let _ = manager.create_qr_challenge(
            format!("Tab {index}"),
            TransportSecurityMode::Tls,
            flood_start,
        )?;
    }
    assert_eq!(
        manager.pending_qr_challenge_count(flood_start),
        DEFAULT_MAX_PENDING_QR_CHALLENGES
    );
    assert_eq!(
        manager.create_qr_challenge("Overflow Tab", TransportSecurityMode::Tls, flood_start),
        Err(AuthError::TooManyPendingChallenges {
            limit: DEFAULT_MAX_PENDING_QR_CHALLENGES
        })
    );

    let after_eviction = flood_start + DEFAULT_QR_CHALLENGE_TTL_SECS;
    let recovered =
        manager.create_qr_challenge("Fresh Tab", TransportSecurityMode::Tls, after_eviction)?;
    assert_eq!(manager.pending_qr_challenge_count(after_eviction), 1);
    assert_ne!(recovered.challenge_id, "");
    Ok(())
}

#[test]
fn one_time_code_authenticates_once_rotates_and_enforces_rate_limit_lockout() -> TestResult {
    let mut manager = PcAuthManager::new();
    let base = 3_000_000_000;

    let first_code = manager.generate_pairing_code(base)?;
    assert_eq!(first_code.code.len(), DEFAULT_PAIRING_CODE_DIGITS);
    assert!(first_code.code.bytes().all(|byte| byte.is_ascii_digit()));
    assert_eq!(
        first_code.expires_at_unix_secs,
        base + DEFAULT_PAIRING_CODE_TTL_SECS
    );
    assert!(!format!("{first_code:?}").contains(&first_code.code));
    assert!(!format!("{manager:?}").contains(&first_code.code));
    assert!(manager.has_active_pairing_code(base));

    let rotated_code = manager.generate_pairing_code(base + 5)?;
    assert_eq!(
        manager.exchange_pairing_code(
            "192.168.1.20",
            &first_code.code,
            "Tab A",
            TransportSecurityMode::Tls,
            base + 6,
        ),
        Err(AuthError::InvalidPairingCode)
    );

    let session = manager.exchange_pairing_code(
        "192.168.1.20",
        &rotated_code.code,
        "Tab A",
        TransportSecurityMode::Tls,
        base + 7,
    )?;
    assert_eq!(session.summary.client_label, "Tab A");
    assert!(!manager.has_active_pairing_code(base + 7));

    assert_eq!(
        manager.exchange_pairing_code(
            "192.168.1.21",
            &rotated_code.code,
            "Tab B",
            TransportSecurityMode::Tls,
            base + 8,
        ),
        Err(AuthError::InvalidPairingCode)
    );

    let cleared_code = manager.generate_pairing_code(base + 10)?;
    assert!(manager.clear_pairing_code());
    assert!(!manager.clear_pairing_code());
    assert_eq!(
        manager.exchange_pairing_code(
            "192.168.1.22",
            &cleared_code.code,
            "Tab C",
            TransportSecurityMode::Tls,
            base + 11,
        ),
        Err(AuthError::InvalidPairingCode)
    );

    let expiring_code = manager.generate_pairing_code(base + 500)?;
    assert_eq!(
        manager.exchange_pairing_code(
            "192.168.1.23",
            &expiring_code.code,
            "Expired Tab",
            TransportSecurityMode::Tls,
            base + 500 + DEFAULT_PAIRING_CODE_TTL_SECS,
        ),
        Err(AuthError::InvalidPairingCode)
    );

    let lockout_start = base + 2_000;
    assert_single_client_rate_limit(&mut manager, lockout_start)?;
    let global_start = lockout_start + (DEFAULT_RATE_LIMIT_WINDOW_SECS * 2) + 10;
    assert_global_and_split_rate_limits(&mut manager, global_start)?;
    Ok(())
}

#[test]
fn session_lifecycle_expires_closed_browser_tab_and_stale_heartbeats() -> TestResult {
    let mut manager = PcAuthManager::new();
    let start = 4_000_000_000;

    let closing_tab = pair_via_qr(
        &mut manager,
        "Closing Tab",
        TransportSecurityMode::Tls,
        start,
    )?;
    let stale_tab = pair_via_qr(&mut manager, "Stale Tab", TransportSecurityMode::Tls, start)?;
    let healthy_tab = pair_via_qr(
        &mut manager,
        "Healthy Tab",
        TransportSecurityMode::Tls,
        start,
    )?;

    let connected = manager.mark_ws_connected(&closing_tab.bearer_token, start + 1)?;
    assert!(connected.ws_connected);
    let _ = manager.mark_ws_connected(&stale_tab.bearer_token, start + 1)?;
    let _ = manager.mark_ws_connected(&healthy_tab.bearer_token, start + 1)?;

    let disconnected = manager.mark_ws_disconnected(&closing_tab.bearer_token, start + 5)?;
    assert!(!disconnected.ws_connected);
    let reconnected = manager.mark_ws_connected(
        &closing_tab.bearer_token,
        start + 5 + DEFAULT_DISCONNECT_GRACE_SECS - 1,
    )?;
    assert!(reconnected.ws_connected);

    let close_at = start + 25;
    let _ = manager.mark_ws_disconnected(&closing_tab.bearer_token, close_at)?;
    let _ = manager.mark_ws_disconnected(&closing_tab.bearer_token, close_at + 10)?;
    let _ = manager.record_heartbeat(&healthy_tab.bearer_token, close_at + 10)?;

    let before_grace_end = close_at + DEFAULT_DISCONNECT_GRACE_SECS - 1;
    assert!(
        manager
            .authenticate_bearer(&closing_tab.bearer_token, before_grace_end)
            .is_ok()
    );
    assert_eq!(
        manager.sweep_expired(before_grace_end),
        Vec::<SessionId>::new()
    );

    let grace_end = close_at + DEFAULT_DISCONNECT_GRACE_SECS;
    assert_eq!(
        manager.authenticate_bearer(&closing_tab.bearer_token, grace_end),
        Err(AuthError::UnauthorizedSession)
    );
    let swept_closed = manager.sweep_expired(grace_end);
    assert_eq!(swept_closed, vec![closing_tab.summary.session_id.clone()]);
    assert_eq!(manager.sweep_expired(grace_end), Vec::<SessionId>::new());

    let stale_before_timeout = start + 1 + DEFAULT_HEARTBEAT_TIMEOUT_SECS - 1;
    assert!(
        manager
            .authenticate_bearer(&stale_tab.bearer_token, stale_before_timeout)
            .is_ok()
    );

    let stale_timeout = start + 1 + DEFAULT_HEARTBEAT_TIMEOUT_SECS;
    let _ = manager.record_heartbeat(&healthy_tab.bearer_token, stale_timeout)?;
    assert_eq!(
        manager.authenticate_bearer(&stale_tab.bearer_token, stale_timeout),
        Err(AuthError::UnauthorizedSession)
    );
    let swept_stale = manager.sweep_expired(stale_timeout);
    assert_eq!(swept_stale, vec![stale_tab.summary.session_id.clone()]);

    let remaining = manager.list_active_sessions(stale_timeout);
    assert_eq!(remaining.len(), 1);
    let only_session = remaining
        .first()
        .ok_or("expected healthy session to remain")?;
    assert_eq!(only_session.session_id, healthy_tab.summary.session_id);
    assert!(only_session.ws_connected);
    Ok(())
}

#[test]
fn phone_revocation_terminates_single_all_and_http_only_sessions() -> TestResult {
    let mut manager = PcAuthManager::new();
    let now = 5_000_000_000;

    let tls_one = pair_via_qr(
        &mut manager,
        "TLS Browser 1",
        TransportSecurityMode::Tls,
        now,
    )?;
    let tls_two = pair_via_qr(
        &mut manager,
        "TLS Browser 2",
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

    assert_eq!(manager.list_active_sessions(now + 4).len(), 4);

    assert!(manager.revoke_session(&tls_one.summary.session_id));
    assert!(!manager.revoke_session(&tls_one.summary.session_id));
    assert!(!manager.revoke_session(&SessionId::new("pc-nonexistent")?));
    assert_eq!(
        manager.authenticate_bearer(&tls_one.bearer_token, now + 5),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.mark_ws_connected(&tls_one.bearer_token, now + 5),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.record_heartbeat(&tls_one.bearer_token, now + 5),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.mark_ws_disconnected(&tls_one.bearer_token, now + 5),
        Err(AuthError::UnauthorizedSession)
    );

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

#[test]
fn download_tokens_are_single_use_path_bound_short_lived_and_invalidated_on_session_revoke()
-> TestResult {
    let mut manager = PcAuthManager::new();
    let now = 6_000_000_000;

    assert_eq!(
        manager.issue_download_token("invalid-bearer", "notes/readme.txt", false, now),
        Err(AuthError::UnauthorizedSession)
    );

    let session_tls = pair_via_qr(
        &mut manager,
        "TLS Download",
        TransportSecurityMode::Tls,
        now,
    )?;
    let session_http = pair_via_qr(
        &mut manager,
        "HTTP Download",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;

    for bad_path in [
        "",
        "../secret.txt",
        "/leading.txt",
        "trailing/",
        "a\\b.txt",
        "a//b.txt",
    ] {
        assert!(matches!(
            manager.issue_download_token(&session_tls.bearer_token, bad_path, false, now),
            Err(AuthError::InvalidInput { .. })
        ));
    }

    let root_zip_token = manager.issue_download_token(&session_tls.bearer_token, "", true, now)?;
    let root_zip_auth = manager.consume_download_token(&root_zip_token.token, "", true, now + 1)?;
    assert_eq!(
        root_zip_auth,
        DownloadAuthorization {
            session_id: session_tls.summary.session_id.clone(),
            relative_path: String::new(),
            is_directory: true,
        }
    );

    let file_token =
        manager.issue_download_token(&session_tls.bearer_token, "docs/report.txt", false, now)?;
    assert_eq!(
        file_token.expires_at_unix_secs,
        now + DEFAULT_DOWNLOAD_TOKEN_TTL_SECS
    );
    assert!(!format!("{file_token:?}").contains(&file_token.token));
    assert!(!format!("{manager:?}").contains(&file_token.token));

    assert_eq!(
        manager.consume_download_token(&file_token.token, "docs/other.txt", false, now + 2),
        Err(AuthError::DownloadTargetMismatch)
    );
    assert_eq!(
        manager.consume_download_token(&file_token.token, "docs/report.txt", true, now + 2),
        Err(AuthError::DownloadTargetMismatch)
    );

    let auth =
        manager.consume_download_token(&file_token.token, "docs/report.txt", false, now + 3)?;
    assert_eq!(
        auth,
        DownloadAuthorization {
            session_id: session_tls.summary.session_id.clone(),
            relative_path: String::from("docs/report.txt"),
            is_directory: false,
        }
    );
    assert_eq!(
        manager.consume_download_token(&file_token.token, "docs/report.txt", false, now + 4),
        Err(AuthError::InvalidDownloadToken)
    );

    let expiring_token =
        manager.issue_download_token(&session_tls.bearer_token, "photos/a.jpg", false, now + 5)?;
    assert_eq!(
        manager.consume_download_token(
            &expiring_token.token,
            "photos/a.jpg",
            false,
            now + 5 + DEFAULT_DOWNLOAD_TOKEN_TTL_SECS,
        ),
        Err(AuthError::InvalidDownloadToken)
    );

    assert_download_revocation_and_bounds(&mut manager, &session_http, now)?;
    Ok(())
}

#[test]
fn crypto_primitives_config_validation_and_serde_roundtrips_work() -> TestResult {
    assert!(constant_time_eq(b"", b""));
    assert!(constant_time_eq(b"12345678", b"12345678"));
    assert!(!constant_time_eq(b"12345678", b"12345679"));
    assert!(!constant_time_eq(b"12345678", b"1234567"));

    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    let invalid_config = AuthConfig {
        qr_challenge_ttl_secs: 0,
        ..AuthConfig::secure_default()
    };
    assert!(matches!(
        PcAuthManager::with_config(invalid_config),
        Err(AuthError::InvalidConfig { .. })
    ));

    let mut manager = PcAuthManager::new();
    let session = pair_via_qr(&mut manager, "Serde Tab", TransportSecurityMode::Tls, 100)?;
    for outcome in [
        QrClaimOutcome::Pending,
        QrClaimOutcome::Rejected,
        QrClaimOutcome::Expired,
        QrClaimOutcome::Approved(session),
    ] {
        let encoded = serde_json::to_string(&outcome)?;
        let decoded: QrClaimOutcome = serde_json::from_str(&encoded)?;
        assert_eq!(decoded, outcome);
    }

    let rate_err = AuthError::RateLimited {
        retry_after_secs: 42,
    };
    let encoded_err = serde_json::to_string(&rate_err)?;
    let decoded_err: AuthError = serde_json::from_str(&encoded_err)?;
    assert_eq!(decoded_err, rate_err);
    Ok(())
}
