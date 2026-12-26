use std::fs;
use std::time::Duration;

use tokio::time::{sleep, timeout};
use zeex_client::{Endpoint, RemoteFailure, discover_lan_phones_at};
use zeex_core::{CoreCommand, CoreEvent, SessionAction, SessionId, ZeexError};
use zeex_server::auth::{PairingChallengeKind, QrPairingPayload};
use zeex_server::server::{DiscoveryConfig, PcAccessServer};

use crate::support::{Fixture, Result, action, answer_health, network};

#[tokio::test]
async fn manual_sas_keeps_tabs_selection_and_clipboard_alive_until_disconnect() -> Result {
    let fixture = Fixture::start("commands").await?;
    let pending = Endpoint::start_manual_pairing(&fixture.endpoint.url(), None, None).await?;
    let sas = pending
        .verification_code()
        .ok_or("missing HTTPS SAS verification code")?;
    assert_eq!(sas.len(), 7);
    let phone = SessionId::new("phone")?;
    let CoreEvent::PendingPcPairingsListed { requests, .. } = fixture
        .server
        .execute_phone_command(CoreCommand::ListPendingPcPairings {
            session_id: phone.clone(),
        })
        .await?
    else {
        return Err("expected pending pairings".into());
    };
    assert_eq!(
        requests
            .iter()
            .find(|r| r.challenge_id == pending.challenge_id())
            .and_then(|r| r.verification_code.as_deref()),
        Some(sas)
    );
    fixture
        .server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: phone,
            challenge_id: pending.challenge_id().to_owned(),
            verification_nonce: None,
            observed_cert_sha256: None,
            client_label: None,
        })
        .await?;
    let client = pending.claim().await?.ok_or("expected approved client")?;
    let session_id = client.session_id().clone();
    let root = action(&client, SessionAction::GetSnapshot).await?;
    let event = client
        .execute(&CoreCommand::OpenTab {
            session_id: session_id.clone(),
            path: "docs".into(),
        })
        .await?;
    let CoreEvent::TabOpened { tab_id, .. } = event else {
        return Err("expected opened tab".into());
    };
    action(
        &client,
        SessionAction::SelectOnly {
            path: "docs/a.txt".into(),
        },
    )
    .await?;
    let copied = action(&client, SessionAction::CopySelected).await?;
    assert!(copied.clipboard.is_some());
    assert_eq!(
        action(&client, SessionAction::SwitchPreviousTab)
            .await?
            .active_tab_id,
        root.active_tab_id
    );
    client
        .execute(&CoreCommand::PasteClipboard {
            session_id: session_id.clone(),
            destination_dir: String::new(),
            conflict_resolution: None,
        })
        .await?;
    assert_eq!(fs::read(fixture.root.join("storage/a.txt"))?, b"a");
    client
        .execute(&CoreCommand::CloseTab {
            session_id: session_id.clone(),
            tab_id,
        })
        .await?;
    sleep(Duration::from_secs(5)).await;
    let restored = action(&client, SessionAction::ReopenLastClosedTab).await?;
    assert_eq!(
        restored.active_tab().ok_or("no active tab")?.current_path,
        "docs"
    );
    assert_eq!(restored.session_id, session_id);
    client.disconnect().await;
    timeout(Duration::from_secs(3), async {
        while fixture
            .server
            .with_auth(|auth| auth.has_session_id(&session_id))
            .await
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    assert!(matches!(
        pending.claim().await,
        Err(RemoteFailure::Api { error, .. }) if error.code == "challenge_not_found"
    ));
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test]
async fn qr_requires_phone_approval_verifies_cert_and_revocation_ends_only_the_bound_session()
-> Result {
    let fixture = Fixture::start("qr").await?;
    let url = fixture.endpoint.url();
    let phone = SessionId::new("phone")?;
    let rejected = Endpoint::start_qr_pairing(&url, None, None).await?;
    assert!(rejected.claim().await?.is_none());
    fixture
        .server
        .execute_phone_command(CoreCommand::RejectPcPairing {
            session_id: phone.clone(),
            challenge_id: rejected.challenge_id().to_owned(),
        })
        .await?;
    assert!(matches!(
        rejected.claim().await,
        Err(RemoteFailure::Transport(err)) if err.code == "pairing_rejected"
    ));

    let mitm_challenge = Endpoint::start_qr_pairing(&url, None, Some("MITM Test".into())).await?;
    let mitm_qr = QrPairingPayload::parse(mitm_challenge.qr_payload())?;
    assert!(
        fixture
            .server
            .execute_phone_command(CoreCommand::ApprovePcPairing {
                session_id: phone.clone(),
                challenge_id: mitm_qr.challenge_id,
                verification_nonce: Some(mitm_qr.verification_nonce),
                observed_cert_sha256: Some("00".repeat(32)),
                client_label: None,
            })
            .await
            .is_err()
    );
    assert!(matches!(
        mitm_challenge.claim().await,
        Err(RemoteFailure::Transport(err)) if err.code == "pairing_rejected"
    ));

    let challenge = Endpoint::start_qr_pairing(&url, None, Some("ZeEx Windows".into())).await?;
    assert!(!format!("{challenge:?}").contains("zx_clm_"));
    let qr = QrPairingPayload::parse(challenge.qr_payload())?;
    assert!(qr.cert_sha256.is_some());
    fixture
        .server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: phone,
            challenge_id: qr.challenge_id,
            verification_nonce: Some(qr.verification_nonce),
            observed_cert_sha256: qr.cert_sha256,
            client_label: None,
        })
        .await?;
    let first = challenge.claim().await?.ok_or("expected approved client")?;
    let second = fixture.pair().await?;
    assert_ne!(first.session_id(), second.session_id());
    for command in [
        CoreCommand::ListPendingPcPairings {
            session_id: first.session_id().clone(),
        },
        CoreCommand::Session {
            session_id: second.session_id().clone(),
            action: SessionAction::GetSnapshot,
        },
        CoreCommand::ResetPcAccessTransport {
            session_id: first.session_id().clone(),
        },
    ] {
        assert!(matches!(
            first.execute(&command).await,
            Err(RemoteFailure::Core(ZeexError::PermissionDenied { .. }))
        ));
    }
    assert!(fixture.server.revoke_session(first.session_id()).await);
    assert_eq!(
        timeout(Duration::from_secs(3), first.closed()).await?.code,
        "session_revoked"
    );
    assert!(matches!(
        first.execute(&CoreCommand::GetContractVersion).await,
        Err(RemoteFailure::Transport(err)) if err.code == "session_revoked"
    ));
    action(&second, SessionAction::GetSnapshot).await?;
    let transition = fixture.server.on_network_changed(network(2)?).await?;
    assert!(transition.certificate_reissued);
    assert!(matches!(
        second.execute(&CoreCommand::GetContractVersion).await,
        Err(RemoteFailure::Transport(err)) if err.code == "tls_verification_failed"
    ));
    second.disconnect().await;
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test]
async fn trusted_http_follows_the_phone_network_reset_setting() -> Result {
    use zeex_core::{PcAccessTransportSettings, TransportSecurityMode};
    for reset in [true, false] {
        let fixture = Fixture::start("http").await?;
        let server = &fixture.server;
        let port = server.local_addr().await.ok_or("no listener")?.port();
        server
            .update_settings(PcAccessTransportSettings {
                security_mode: TransportSecurityMode::HttpTrustedNetwork,
                bind_host: "127.0.0.1".into(),
                port,
                allow_http_override_acknowledged: true,
                auto_reset_http_to_tls_on_disable: true,
                auto_reset_http_to_tls_on_network_change: reset,
            })
            .await?;
        let pending = Endpoint::start_manual_pairing(
            &format!("http://127.0.0.1:{port}"),
            None,
            Some("HTTP Client".into()),
        )
        .await?;
        assert!(pending.verification_code().is_none());
        let phone = SessionId::new("phone")?;
        server
            .execute_phone_command(CoreCommand::ApprovePcPairing {
                session_id: phone,
                challenge_id: pending.challenge_id().to_owned(),
                verification_nonce: None,
                observed_cert_sha256: None,
                client_label: None,
            })
            .await?;
        let client = pending.claim().await?.ok_or("expected http client")?;
        let transition = server.on_network_changed(network(2)?).await?;
        assert_eq!(transition.revoked_http_sessions, reset);
        if reset {
            assert_eq!(
                timeout(Duration::from_secs(3), client.closed()).await?.code,
                "session_revoked"
            );
            assert!(
                client
                    .execute(&CoreCommand::GetContractVersion)
                    .await
                    .is_err()
            );
        } else {
            action(&client, SessionAction::GetSnapshot).await?;
        }
        client.disconnect().await;
        server.disable().await;
    }
    Ok(())
}

#[tokio::test]
async fn incompatible_server_is_rejected_before_sending_pairing_credentials() -> Result {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let mut version = zeex_core::ContractVersion::current();
    version.minor += 1;
    let (reply, pair) = tokio::join!(
        answer_health(&listener, version),
        Endpoint::start_manual_pairing(&url, None, None)
    );
    reply?;
    assert!(matches!(
        pair,
        Err(RemoteFailure::Transport(error)) if error.code == "incompatible_contract_version"
    ));
    Ok(())
}

#[tokio::test]
async fn expired_challenges_cancelled_requests_and_wrong_pins_never_open_a_session() -> Result {
    let fixture = Fixture::start("pairing-errors").await?;
    let server = &fixture.server;
    let leaf = server.leaf_sha256_bytes().await.ok_or("missing leaf")?;
    let expired = server
        .with_auth_mut(|auth| {
            auth.create_pairing_challenge(
                "127.0.0.1",
                PairingChallengeKind::Qr,
                "expired",
                zeex_core::TransportSecurityMode::Tls,
                None,
                Some(leaf),
                1,
            )
        })
        .await?;
    assert!(matches!(
        server
            .with_auth_mut(|auth| auth.claim_pairing_challenge(
                "127.0.0.1",
                &expired.challenge_id,
                &expired.claim_secret,
                PcAccessServer::now_unix_secs(),
            ))
            .await?,
        zeex_server::auth::PairingClaimOutcome::Expired
    ));

    let url = fixture.endpoint.url();
    let wrong_pin = "00".repeat(32);
    assert!(matches!(
        Endpoint::start_manual_pairing(&url, Some(&wrong_pin), None).await,
        Err(RemoteFailure::Transport(error)) if error.code == "tls_verification_failed"
    ));
    assert!(server.with_auth(|auth| auth.session_ids().is_empty()).await);

    let cancelled = Endpoint::start_manual_pairing(&url, None, Some("Cancel PC".into())).await?;
    let phone = SessionId::new("phone")?;
    let CoreEvent::PendingPcPairingsListed { requests, .. } = server
        .execute_phone_command(CoreCommand::ListPendingPcPairings {
            session_id: phone.clone(),
        })
        .await?
    else {
        return Err("expected pending list".into());
    };
    assert_eq!(requests.len(), 1);
    assert!(cancelled.cancel().await?);
    let CoreEvent::PendingPcPairingsListed {
        requests: after_cancel,
        ..
    } = server
        .execute_phone_command(CoreCommand::ListPendingPcPairings { session_id: phone })
        .await?
    else {
        return Err("expected pending list after cancel".into());
    };
    assert_eq!(after_cancel, Vec::new());

    let client = fixture.pair().await?;
    client.disconnect().await;
    server.disable().await;
    Ok(())
}

#[tokio::test]
async fn lan_discovery_finds_multiple_phones_and_stops_on_disable() -> Result {
    let first = Fixture::start("disc-one").await?;
    let second = Fixture::start("disc-two").await?;
    first.server.set_device_name("Galaxy A32").await;
    second.server.set_device_name("Pixel 8").await;
    first
        .server
        .set_discovery_config(DiscoveryConfig::Custom("127.0.0.1:0".parse()?))
        .await;
    second
        .server
        .set_discovery_config(DiscoveryConfig::Custom("127.0.0.1:0".parse()?))
        .await;
    let addr_a = first
        .server
        .discovery_addr()
        .await
        .ok_or("missing discovery addr a")?;
    let addr_b = second
        .server
        .discovery_addr()
        .await
        .ok_or("missing discovery addr b")?;

    let discovered = discover_lan_phones_at(&[addr_a, addr_b], Duration::from_millis(250)).await?;
    assert_eq!(discovered.len(), 2);
    assert_eq!(
        discovered.first().map(|item| item.device_name.as_str()),
        Some("Galaxy A32")
    );
    assert_eq!(
        discovered.get(1).map(|item| item.device_name.as_str()),
        Some("Pixel 8")
    );

    let first_url = discovered
        .first()
        .map(|item| item.url.clone())
        .ok_or("missing first url")?;
    let qr_pairing =
        Endpoint::start_qr_pairing(&first_url, None, Some("Discovered PC".into())).await?;
    let parsed_qr = QrPairingPayload::parse(qr_pairing.qr_payload())?;
    first
        .server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: SessionId::new("phone")?,
            challenge_id: parsed_qr.challenge_id,
            verification_nonce: Some(parsed_qr.verification_nonce),
            observed_cert_sha256: parsed_qr.cert_sha256,
            client_label: None,
        })
        .await?;
    let client = qr_pairing
        .claim()
        .await?
        .ok_or("expected discovered QR client")?;
    assert!(client.pinned_fingerprint().is_some());
    client.disconnect().await;

    first.server.disable().await;
    assert!(first.server.discovery_addr().await.is_none());
    let remaining = discover_lan_phones_at(&[addr_a, addr_b], Duration::from_millis(200)).await?;
    assert_eq!(remaining.len(), 1);
    assert_eq!(
        remaining.first().map(|item| item.device_name.as_str()),
        Some("Pixel 8")
    );

    second.server.disable().await;
    Ok(())
}
