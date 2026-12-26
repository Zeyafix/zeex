use zeex_core::TransportSecurityMode;
use zeex_protocol::{
    PairingChallengeCreated, PairingChallengeKind, PairingClaimOutcome, format_cert_sha256_hex,
};
use zeex_server::auth::{
    AuthConfig, AuthError, DEFAULT_MAX_PENDING_CHALLENGES, DEFAULT_PAIRING_CHALLENGE_TTL_SECS,
    PairingChallengeStatus, PcAuthManager, QrPairingPayload, constant_time_eq, sha256_hex,
};

use crate::support::{TestResult, pair_via_qr};

fn assert_qr_inspect_checks(
    manager: &PcAuthManager,
    created: &PairingChallengeCreated,
    parsed: &QrPairingPayload,
    leaf: [u8; 32],
    now: u64,
) -> TestResult {
    let wrong_leaf = [0x44_u8; 32];
    assert_eq!(
        manager.inspect_qr_challenge(
            &created.challenge_id,
            "wrong-nonce",
            parsed.cert_sha256.as_deref(),
            Some(leaf),
            now,
        ),
        Err(AuthError::ChallengeVerificationFailed)
    );
    assert_eq!(
        manager.inspect_qr_challenge(
            &created.challenge_id,
            &parsed.verification_nonce,
            Some(&format_cert_sha256_hex(&wrong_leaf)),
            Some(leaf),
            now,
        ),
        Err(AuthError::CertificateMismatch)
    );
    assert_eq!(
        manager.inspect_qr_challenge(
            &created.challenge_id,
            &parsed.verification_nonce,
            None,
            Some(leaf),
            now,
        ),
        Err(AuthError::CertificateMismatch)
    );
    let details = manager.inspect_qr_challenge(
        &created.challenge_id,
        &parsed.verification_nonce,
        parsed.cert_sha256.as_deref(),
        Some(leaf),
        now,
    )?;
    assert_eq!(details.client_label, "Work PC");
    assert_eq!(details.transport_mode, TransportSecurityMode::Tls);
    assert_eq!(details.status, PairingChallengeStatus::PendingApproval);
    Ok(())
}

fn assert_qr_claim_and_redaction(
    manager: &mut PcAuthManager,
    created: &PairingChallengeCreated,
    now: u64,
) -> TestResult {
    assert_eq!(
        manager.claim_pairing_challenge(
            "192.168.1.10",
            &created.challenge_id,
            "attacker-secret",
            now + 12,
        ),
        Err(AuthError::InvalidClaimSecret)
    );

    let PairingClaimOutcome::Approved(issued) = manager.claim_pairing_challenge(
        "192.168.1.10",
        &created.challenge_id,
        &created.claim_secret,
        now + 15,
    )?
    else {
        return Err("expected approved session on valid claim".into());
    };
    assert_eq!(issued.summary.client_label, "Work PC");
    assert_eq!(issued.summary.transport_mode, TransportSecurityMode::Tls);
    assert_eq!(issued.summary.created_at_unix_secs, now + 15);
    assert!(!issued.summary.ws_connected);
    assert!(!format!("{issued:?}").contains(&issued.bearer_token));
    assert!(!format!("{manager:?}").contains(&issued.bearer_token));
    let active_json = serde_json::to_string(&manager.list_active_sessions(now + 15))?;
    assert!(!active_json.contains(&issued.bearer_token));
    assert_eq!(
        manager.authenticate_bearer(&issued.bearer_token, now + 16)?,
        issued.summary
    );
    assert_eq!(
        manager.claim_pairing_challenge(
            "192.168.1.10",
            &created.challenge_id,
            &created.claim_secret,
            now + 16,
        ),
        Err(AuthError::ChallengeNotFound)
    );
    Ok(())
}

#[test]
fn qr_pairing_requires_phone_approval_verifies_cert_and_prevents_replay_or_wrong_secret()
-> TestResult {
    let mut manager = PcAuthManager::new();
    let now = 1_700_000_000;
    let leaf = [0x33_u8; 32];

    let created = manager.create_pairing_challenge(
        "192.168.1.10",
        PairingChallengeKind::Qr,
        "Work PC",
        TransportSecurityMode::Tls,
        None,
        Some(leaf),
        now,
    )?;
    assert_eq!(
        created.expires_at_unix_secs,
        now + DEFAULT_PAIRING_CHALLENGE_TTL_SECS
    );
    let nonce = created
        .verification_nonce
        .as_deref()
        .ok_or("missing QR verification nonce")?;
    let payload = QrPairingPayload::new(created.challenge_id.clone(), nonce.to_owned(), Some(leaf));
    let encoded_qr = payload.encode();
    assert!(!encoded_qr.contains(&created.claim_secret));
    assert!(!format!("{created:?}").contains(&created.claim_secret));

    let parsed = QrPairingPayload::parse(&encoded_qr)?;
    assert_eq!(parsed.version, 2);
    assert_eq!(parsed.challenge_id, created.challenge_id);
    assert_ne!(parsed.verification_nonce, created.claim_secret);
    assert_eq!(
        parsed.cert_sha256.as_deref(),
        Some(format_cert_sha256_hex(&leaf).as_str())
    );
    assert_qr_inspect_checks(&manager, &created, &parsed, leaf, now)?;

    assert_eq!(
        manager.claim_pairing_challenge(
            "192.168.1.10",
            &created.challenge_id,
            &created.claim_secret,
            now + 5,
        )?,
        PairingClaimOutcome::Pending
    );
    assert_eq!(
        manager.claim_pairing_challenge(
            "192.168.1.10",
            &created.challenge_id,
            &parsed.verification_nonce,
            now + 5,
        ),
        Err(AuthError::InvalidClaimSecret)
    );
    assert_eq!(
        manager.approve_pairing_challenge(
            &created.challenge_id,
            Some("wrong-nonce"),
            parsed.cert_sha256.as_deref(),
            None,
            Some(leaf),
            now + 10,
        ),
        Err(AuthError::ChallengeVerificationFailed)
    );
    manager.approve_pairing_challenge(
        &created.challenge_id,
        Some(&parsed.verification_nonce),
        parsed.cert_sha256.as_deref(),
        None,
        Some(leaf),
        now + 10,
    )?;
    assert_eq!(
        manager.approve_pairing_challenge(
            &created.challenge_id,
            Some(&parsed.verification_nonce),
            parsed.cert_sha256.as_deref(),
            None,
            Some(leaf),
            now + 11,
        ),
        Err(AuthError::ChallengeAlreadyFinalized)
    );

    assert_qr_claim_and_redaction(&mut manager, &created, now)
}

fn assert_qr_flood_bounds(leaf: [u8; 32], flood_start: u64) -> TestResult {
    let flood_config = AuthConfig {
        pairing_global_request_max_per_window: 100,
        ..AuthConfig::secure_default()
    };
    let mut flood_manager = PcAuthManager::with_config(flood_config)?;
    for index in 0..DEFAULT_MAX_PENDING_CHALLENGES {
        let client_ip = format!("10.2.0.{}", index + 1);
        let _ = flood_manager.create_pairing_challenge(
            &client_ip,
            PairingChallengeKind::Qr,
            format!("Client {index}"),
            TransportSecurityMode::Tls,
            None,
            Some(leaf),
            flood_start,
        )?;
    }
    assert_eq!(
        flood_manager.pending_pairing_challenge_count(flood_start),
        DEFAULT_MAX_PENDING_CHALLENGES
    );
    assert_eq!(
        flood_manager.create_pairing_challenge(
            "10.2.1.1",
            PairingChallengeKind::Qr,
            "Overflow Client",
            TransportSecurityMode::Tls,
            None,
            Some(leaf),
            flood_start,
        ),
        Err(AuthError::TooManyPendingChallenges {
            limit: DEFAULT_MAX_PENDING_CHALLENGES
        })
    );

    let after_eviction = flood_start + DEFAULT_PAIRING_CHALLENGE_TTL_SECS;
    let recovered = flood_manager.create_pairing_challenge(
        "10.2.1.2",
        PairingChallengeKind::Qr,
        "Fresh Client",
        TransportSecurityMode::Tls,
        None,
        Some(leaf),
        after_eviction,
    )?;
    assert_eq!(
        flood_manager.pending_pairing_challenge_count(after_eviction),
        1
    );
    assert_ne!(recovered.challenge_id, "");
    Ok(())
}

fn assert_qr_expiration_and_flood_bounds(leaf: [u8; 32], leaf_hex: &str, now: u64) -> TestResult {
    let mut manager = PcAuthManager::new();
    let expiring = manager.create_pairing_challenge(
        "10.1.0.3",
        PairingChallengeKind::Qr,
        "Office PC",
        TransportSecurityMode::Tls,
        None,
        Some(leaf),
        now,
    )?;
    let expiring_nonce = expiring
        .verification_nonce
        .as_deref()
        .ok_or("missing nonce")?;
    let expiry_time = now + DEFAULT_PAIRING_CHALLENGE_TTL_SECS;
    assert_eq!(
        manager.approve_pairing_challenge(
            &expiring.challenge_id,
            Some(expiring_nonce),
            Some(leaf_hex),
            None,
            Some(leaf),
            expiry_time,
        ),
        Err(AuthError::ChallengeExpired)
    );
    assert_eq!(
        manager.claim_pairing_challenge(
            "10.1.0.3",
            &expiring.challenge_id,
            "wrong-secret",
            expiry_time,
        ),
        Err(AuthError::InvalidClaimSecret)
    );
    assert_eq!(
        manager.claim_pairing_challenge(
            "10.1.0.3",
            &expiring.challenge_id,
            &expiring.claim_secret,
            expiry_time,
        )?,
        PairingClaimOutcome::Expired
    );
    assert_eq!(
        manager.claim_pairing_challenge(
            "10.1.0.3",
            &expiring.challenge_id,
            &expiring.claim_secret,
            expiry_time,
        ),
        Err(AuthError::ChallengeNotFound)
    );

    assert_qr_flood_bounds(leaf, expiry_time + 100)
}

#[test]
fn qr_pairing_supports_rejection_and_ttl_expiration() -> TestResult {
    let mut manager = PcAuthManager::new();
    let now = 2_000_000_000;
    let leaf = [0x77_u8; 32];
    let leaf_hex = format_cert_sha256_hex(&leaf);

    let rejected_pending = manager.create_pairing_challenge(
        "10.1.0.1",
        PairingChallengeKind::Qr,
        "Home PC",
        TransportSecurityMode::Tls,
        None,
        Some(leaf),
        now,
    )?;
    let rejected_nonce = rejected_pending
        .verification_nonce
        .as_deref()
        .ok_or("missing nonce")?;
    manager.reject_pairing_challenge(&rejected_pending.challenge_id)?;
    assert_eq!(
        manager.reject_pairing_challenge(&rejected_pending.challenge_id),
        Err(AuthError::ChallengeAlreadyFinalized)
    );
    assert_eq!(
        manager.approve_pairing_challenge(
            &rejected_pending.challenge_id,
            Some(rejected_nonce),
            Some(&leaf_hex),
            None,
            Some(leaf),
            now + 1,
        ),
        Err(AuthError::ChallengeAlreadyFinalized)
    );
    assert_eq!(
        manager.claim_pairing_challenge(
            "10.1.0.1",
            &rejected_pending.challenge_id,
            &rejected_pending.claim_secret,
            now + 2,
        )?,
        PairingClaimOutcome::Rejected
    );
    assert_eq!(
        manager.claim_pairing_challenge(
            "10.1.0.1",
            &rejected_pending.challenge_id,
            &rejected_pending.claim_secret,
            now + 3,
        ),
        Err(AuthError::ChallengeNotFound)
    );

    let revoked_before_claim = manager.create_pairing_challenge(
        "10.1.0.2",
        PairingChallengeKind::Qr,
        "Laptop",
        TransportSecurityMode::Tls,
        None,
        Some(leaf),
        now,
    )?;
    let revoked_nonce = revoked_before_claim
        .verification_nonce
        .as_deref()
        .ok_or("missing nonce")?;
    manager.approve_pairing_challenge(
        &revoked_before_claim.challenge_id,
        Some(revoked_nonce),
        Some(&leaf_hex),
        None,
        Some(leaf),
        now + 1,
    )?;
    manager.reject_pairing_challenge(&revoked_before_claim.challenge_id)?;
    assert_eq!(
        manager.claim_pairing_challenge(
            "10.1.0.2",
            &revoked_before_claim.challenge_id,
            &revoked_before_claim.claim_secret,
            now + 2,
        )?,
        PairingClaimOutcome::Rejected
    );

    assert_qr_expiration_and_flood_bounds(leaf, &leaf_hex, now)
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
        pairing_challenge_ttl_secs: 0,
        ..AuthConfig::secure_default()
    };
    assert!(matches!(
        PcAuthManager::with_config(invalid_config),
        Err(AuthError::InvalidConfig { .. })
    ));

    let mut manager = PcAuthManager::new();
    let session = pair_via_qr(
        &mut manager,
        "Serde Client",
        TransportSecurityMode::Tls,
        100,
    )?;
    for outcome in [
        PairingClaimOutcome::Pending,
        PairingClaimOutcome::Rejected,
        PairingClaimOutcome::Expired,
        PairingClaimOutcome::Approved(session),
    ] {
        let encoded = serde_json::to_string(&outcome)?;
        let decoded: PairingClaimOutcome = serde_json::from_str(&encoded)?;
        assert_eq!(decoded, outcome);
    }
    Ok(())
}
