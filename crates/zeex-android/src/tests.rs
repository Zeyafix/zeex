use std::fs;
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;
use tokio::time::timeout;
use zeex_client::{Client, Endpoint, SessionUpdate};
use zeex_core::{CoreCommand, CoreEvent, SessionAction, SessionId, TransportSecurityMode};

use crate::phone::{FolderQuery, Phone};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(crate) struct Fixture(pub(crate) PathBuf);

impl Fixture {
    pub(crate) fn new(name: &str) -> Result<Self> {
        let temp = if cfg!(target_os = "android") {
            PathBuf::from("temp")
        } else {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../temp")
        };
        fs::create_dir_all(&temp)?;
        let root = temp.join(format!("android-{name}-{}", std::process::id()));
        fs::create_dir(&root)?;
        fs::create_dir(root.join("storage"))?;
        Ok(Self(root))
    }

    async fn phone(&self) -> Result<Phone> {
        let phone = Phone::open(&self.0.join("private"), &self.0.join("storage"))?;
        let mut settings = phone.server.settings().await;
        settings.port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
            .local_addr()?
            .port();
        phone.server.update_settings(settings).await?;
        Ok(phone)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn addresses() -> Vec<IpAddr> {
    vec![Ipv4Addr::LOCALHOST.into()]
}

async fn pair(phone: &Phone) -> Result<Client> {
    let status = phone.status().await;
    let endpoint = Endpoint::new(
        status
            .get("url")
            .and_then(serde_json::Value::as_str)
            .ok_or("no URL")?,
        status
            .get("fingerprint")
            .and_then(serde_json::Value::as_str),
    )?;
    let CoreEvent::PcPairingCodeIssued { pairing_code, .. } = phone
        .execute(CoreCommand::IssuePcPairingCode {
            session_id: phone.session.clone(),
        })
        .await?
    else {
        return Err("no code".into());
    };
    Ok(endpoint.pair_with_code(pairing_code.code, None).await?)
}

#[tokio::test]
async fn failed_folder_read_preserves_location_for_retry_and_back_without_pc_access() -> Result {
    let fixture = Fixture::new("folder-recovery")?;
    let mut phone = fixture.phone().await?;
    let folder = fixture.0.join("storage/Photos");
    fs::create_dir(&folder)?;
    let session = |action| CoreCommand::Session {
        session_id: phone.session.clone(),
        action,
    };
    let back = session(SessionAction::Back);
    phone
        .execute(session(SessionAction::NavigateTo {
            path: "Photos".into(),
        }))
        .await?;
    let read = || FolderQuery::simple(0, 12);
    assert_eq!(phone.folder(read()).await?.get("total"), Some(&json!(0)));
    fs::remove_dir(&folder)?;
    let failed = phone.folder(read()).await?;
    assert!(failed.get("error").is_some());
    assert_eq!(failed.get("path"), Some(&json!("Photos")));
    assert_eq!(failed.get("selected"), Some(&json!(0)));
    assert!(failed.get("rows").is_none());
    fs::create_dir(&folder)?;
    fs::write(folder.join("image.jpeg"), b"")?;
    let recovered = phone.folder(read()).await?;
    assert_eq!(
        recovered.pointer("/rows/0/entry/name"),
        Some(&json!("image.jpeg"))
    );
    fs::remove_file(folder.join("image.jpeg"))?;
    fs::remove_dir(&folder)?;
    assert!(phone.folder(read()).await?.get("error").is_some());
    phone.execute(back).await?;
    assert_eq!(phone.folder(read()).await?.get("path"), Some(&json!("")));
    Ok(())
}

#[tokio::test]
async fn phone_and_https_client_exchange_changes_and_keep_independent_state() -> Result {
    let fixture = Fixture::new("events")?;
    let mut phone = fixture.phone().await?;
    let id = phone.session.clone();
    phone
        .execute(CoreCommand::OpenTab {
            session_id: id.clone(),
            path: String::new(),
        })
        .await?;
    phone.network("wifi".into(), addresses()).await?;
    let client = pair(&phone).await?;
    let mut updates = client.subscribe()?;
    phone
        .execute(CoreCommand::CreateFile {
            session_id: id.clone(),
            path: "local.txt".into(),
        })
        .await?;
    assert!(matches!(
        timeout(Duration::from_secs(5), updates.recv()).await??,
        SessionUpdate::FsChanged {
            own_change: false,
            ..
        }
    ));
    for action in [
        SessionAction::SelectOnly {
            path: "local.txt".into(),
        },
        SessionAction::CopySelected,
    ] {
        phone
            .execute(CoreCommand::Session {
                session_id: id.clone(),
                action,
            })
            .await?;
    }
    phone.changed().await?;
    let foreign = CoreCommand::CreateFile {
        session_id: client.session_id().clone(),
        path: "remote.txt".into(),
    };
    assert!(phone.execute(foreign.clone()).await.is_err());
    client.execute(&foreign).await?;
    assert!(phone.changed().await?);
    assert!(!phone.changed().await?);
    let page = phone.folder(FolderQuery::simple(0, 16)).await?;
    assert_eq!(
        page.pointer("/rows/0/entry/name"),
        Some(&json!("local.txt"))
    );
    assert_eq!(page.pointer("/rows/0/entry/selected"), Some(&json!(true)));
    assert_eq!(
        page.pointer("/rows/1/entry/name"),
        Some(&json!("remote.txt"))
    );
    assert_eq!(page.pointer("/rows/1/entry/selected"), Some(&json!(false)));
    let remote = phone
        .server
        .with_runtime(|core| core.sessions().session_snapshot(client.session_id()))
        .await?;
    assert!(remote.clipboard.is_none());
    assert!(
        remote
            .active_tab()
            .ok_or("missing remote tab")?
            .selection
            .is_empty()
    );
    assert_eq!(remote.tabs.len(), 1);
    phone.disable().await;
    timeout(Duration::from_secs(5), client.closed()).await?;
    let local = phone
        .server
        .with_runtime(|core| core.sessions().session_snapshot(&id))
        .await?;
    assert_eq!(local.tabs.len(), 2);
    assert!(
        local
            .active_tab()
            .ok_or("missing tab")?
            .selection
            .contains("local.txt")
    );
    assert!(local.clipboard.is_some());
    assert!(phone.folder(FolderQuery::simple(0, 16)).await.is_ok());
    phone.network("wifi".into(), addresses()).await?;
    assert_eq!(
        phone.status().await.get("sessions"),
        Some(&serde_json::json!(0))
    );
    phone.disable().await;
    Ok(())
}

async fn http(phone: &Phone, reset_network: bool, reset_disable: bool) -> Result {
    let mut settings = phone.server.settings().await;
    settings.security_mode = TransportSecurityMode::HttpTrustedNetwork;
    settings.allow_http_override_acknowledged = true;
    settings.auto_reset_http_to_tls_on_network_change = reset_network;
    settings.auto_reset_http_to_tls_on_disable = reset_disable;
    phone
        .execute(CoreCommand::UpdatePcAccessTransport {
            session_id: phone.session.clone(),
            settings,
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn duplicate_callback_keeps_http_but_real_changes_and_shutdown_apply_the_policy() -> Result {
    let fixture = Fixture::new("network")?;
    let mut phone = fixture.phone().await?;
    for reset in [false, true] {
        phone.network("wifi".into(), addresses()).await?;
        http(&phone, reset, reset).await?;
        let client = pair(&phone).await?;
        phone.network("wifi".into(), addresses()).await?;
        assert_eq!(
            phone.server.effective_mode().await,
            TransportSecurityMode::HttpTrustedNetwork
        );
        assert_eq!(
            phone.status().await.get("sessions"),
            Some(&serde_json::json!(1))
        );
        phone.network("other".into(), addresses()).await?;
        assert_eq!(
            phone.server.effective_mode().await == TransportSecurityMode::Tls,
            reset
        );
        if reset {
            timeout(Duration::from_secs(5), client.closed()).await?;
        }
        http(&phone, reset, reset).await?;
        let mut ips = addresses();
        ips.push("192.168.1.15".parse()?);
        phone.network("other".into(), ips).await?;
        assert_eq!(
            phone.server.effective_mode().await == TransportSecurityMode::Tls,
            reset
        );
        http(&phone, reset, reset).await?;
        phone.disable().await;
        assert_eq!(
            phone.server.effective_mode().await == TransportSecurityMode::Tls,
            reset
        );
        assert!(phone.server.local_addr().await.is_none());
    }
    assert!(
        phone
            .execute(CoreCommand::OpenTab {
                session_id: SessionId::new("other")?,
                path: String::new()
            })
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn disable_invalidates_unclaimed_pairing_and_bad_network_stops_the_listener() -> Result {
    let fixture = Fixture::new("shutdown")?;
    let mut phone = fixture.phone().await?;
    phone.network("wifi".into(), addresses()).await?;
    let now = zeex_server::server::PcAccessServer::now_unix_secs();
    phone
        .server
        .with_auth_mut(|auth| -> Result {
            auth.create_qr_challenge("test", TransportSecurityMode::Tls, now)?;
            auth.generate_pairing_code(now)?;
            assert_eq!(auth.pending_qr_challenge_count(now), 1);
            assert!(auth.has_active_pairing_code(now));
            Ok(())
        })
        .await?;
    phone.disable().await;
    phone.network("wifi".into(), addresses()).await?;
    phone
        .server
        .with_auth(|auth| {
            assert!(!auth.has_active_pairing_code(now));
            assert_eq!(auth.pending_qr_challenge_count(now), 0);
        })
        .await;
    assert!(phone.network("wifi".into(), vec![]).await.is_err());
    assert!(!phone.server.is_enabled().await);
    assert!(phone.folder(FolderQuery::simple(0, 16)).await.is_ok());
    Ok(())
}

#[tokio::test]
async fn preconfigured_http_and_reenable_follow_network_and_disable_policies() -> Result {
    let fixture = Fixture::new("http-reenable")?;
    let mut phone = fixture.phone().await?;
    let second_loopback = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));
    http(&phone, true, false).await?;
    phone
        .network("wifi-a".into(), vec![second_loopback])
        .await?;
    assert_eq!(
        phone.server.effective_mode().await,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert_eq!(
        phone.server.local_addr().await.map(|addr| addr.ip()),
        Some(second_loopback)
    );
    phone.disable().await;
    assert_eq!(
        phone.server.effective_mode().await,
        TransportSecurityMode::HttpTrustedNetwork
    );
    phone
        .network("wifi-a".into(), vec![second_loopback])
        .await?;
    assert_eq!(
        phone.server.effective_mode().await,
        TransportSecurityMode::HttpTrustedNetwork
    );
    phone.disable().await;
    phone.network("wifi-b".into(), addresses()).await?;
    assert_eq!(
        phone.server.effective_mode().await,
        TransportSecurityMode::Tls
    );
    assert_eq!(
        phone.server.local_addr().await.map(|addr| addr.ip()),
        Some(IpAddr::V4(Ipv4Addr::LOCALHOST))
    );
    assert!(
        phone
            .status()
            .await
            .get("fingerprint")
            .is_some_and(serde_json::Value::is_string)
    );
    phone.disable().await;
    Ok(())
}

#[tokio::test]
async fn live_primary_ip_transition_rebinds_refreshes_tls_and_updates_perimeter() -> Result {
    let fixture = Fixture::new("live-ip")?;
    let mut phone = fixture.phone().await?;
    let ip_a = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let ip_b = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));
    let lan_a: IpAddr = "192.168.10.2".parse()?;
    let lan_b: IpAddr = "192.168.20.2".parse()?;
    let lan_c: IpAddr = "192.168.30.2".parse()?;

    phone.network("wifi-a".into(), vec![ip_a, lan_a]).await?;
    let fp_a = phone
        .server
        .leaf_sha256_fingerprint()
        .await
        .ok_or("no fp a")?;
    let port = phone.server.local_addr().await.ok_or("no addr a")?.port();
    let client_a = pair(&phone).await?;
    client_a
        .execute(&CoreCommand::CreateFile {
            session_id: client_a.session_id().clone(),
            path: "a.txt".into(),
        })
        .await?;

    phone.network("wifi-b".into(), vec![ip_b, lan_b]).await?;
    assert_eq!(
        phone.server.local_addr().await.map(|addr| addr.ip()),
        Some(ip_b)
    );
    let fp_b = phone
        .server
        .leaf_sha256_fingerprint()
        .await
        .ok_or("no fp b")?;
    assert_ne!(fp_a, fp_b);
    let perimeter_b = phone.server.perimeter_policy().await?;
    perimeter_b.validate_host_header(Some(&format!("{lan_b}:{port}")))?;
    assert!(
        perimeter_b
            .validate_host_header(Some(&format!("{lan_a}:{port}")))
            .is_err()
    );
    let client_b = pair(&phone).await?;
    client_b
        .execute(&CoreCommand::CreateFile {
            session_id: client_b.session_id().clone(),
            path: "b.txt".into(),
        })
        .await?;
    client_b.disconnect().await;
    client_a.disconnect().await;

    http(&phone, false, true).await?;
    phone.network("wifi-c".into(), vec![ip_a, lan_c]).await?;
    assert_eq!(
        phone.server.effective_mode().await,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert_eq!(
        phone.server.local_addr().await.map(|addr| addr.ip()),
        Some(ip_a)
    );
    let perimeter_c = phone.server.perimeter_policy().await?;
    perimeter_c.validate_host_header(Some(&format!("{lan_c}:{port}")))?;
    assert!(
        perimeter_c
            .validate_host_header(Some(&format!("{lan_b}:{port}")))
            .is_err()
    );
    let client_c = pair(&phone).await?;
    client_c
        .execute(&CoreCommand::CreateFile {
            session_id: client_c.session_id().clone(),
            path: "c.txt".into(),
        })
        .await?;
    phone.disable().await;
    timeout(Duration::from_secs(5), client_c.closed()).await?;
    assert_eq!(
        phone.server.effective_mode().await,
        TransportSecurityMode::Tls
    );
    Ok(())
}

#[tokio::test]
async fn pairing_code_status_clears_after_fast_pair_and_disconnect_or_disable() -> Result {
    let fixture = Fixture::new("pairing-status")?;
    let mut phone = fixture.phone().await?;
    phone.network("wifi".into(), addresses()).await?;
    assert_eq!(
        phone.status().await.get("pairingCodeActive"),
        Some(&serde_json::json!(false))
    );
    let status = phone.status().await;
    let endpoint = Endpoint::new(
        status
            .get("url")
            .and_then(serde_json::Value::as_str)
            .ok_or("no URL")?,
        status
            .get("fingerprint")
            .and_then(serde_json::Value::as_str),
    )?;
    let CoreEvent::PcPairingCodeIssued { pairing_code, .. } = phone
        .execute(CoreCommand::IssuePcPairingCode {
            session_id: phone.session.clone(),
        })
        .await?
    else {
        return Err("no code".into());
    };
    assert_eq!(
        phone.status().await.get("pairingCodeActive"),
        Some(&serde_json::json!(true))
    );
    let client = endpoint.pair_with_code(pairing_code.code, None).await?;
    client.disconnect().await;
    assert_eq!(
        phone.status().await.get("pairingCodeActive"),
        Some(&serde_json::json!(false))
    );
    phone
        .execute(CoreCommand::IssuePcPairingCode {
            session_id: phone.session.clone(),
        })
        .await?;
    assert_eq!(
        phone.status().await.get("pairingCodeActive"),
        Some(&serde_json::json!(true))
    );
    phone.disable().await;
    assert_eq!(
        phone.status().await.get("pairingCodeActive"),
        Some(&serde_json::json!(false))
    );
    Ok(())
}

#[tokio::test]
async fn transport_reset_and_session_revocation_commands_work_for_settings_screen() -> Result {
    let fixture = Fixture::new("settings-transport-sessions")?;
    let mut phone = fixture.phone().await?;
    let id = phone.session.clone();
    phone.network("wifi".into(), addresses()).await?;
    let initial_addr = phone.server.local_addr().await.ok_or("no initial addr")?;

    let first = pair(&phone).await?;
    let second = pair(&phone).await?;
    let CoreEvent::PcSessionsListed { sessions, .. } = phone
        .execute(CoreCommand::ListPcSessions {
            session_id: id.clone(),
        })
        .await?
    else {
        return Err("expected listed sessions".into());
    };
    assert_eq!(sessions.len(), 2);

    let CoreEvent::PcSessionRevoked { revoked, .. } = phone
        .execute(CoreCommand::RevokePcSession {
            session_id: id.clone(),
            target_session_id: first.session_id().clone(),
        })
        .await?
    else {
        return Err("expected single session revoke".into());
    };
    assert!(revoked);
    timeout(Duration::from_secs(5), first.closed()).await?;
    assert_eq!(phone.status().await.get("sessions"), Some(&json!(1)));

    let CoreEvent::AllPcSessionsRevoked {
        revoked_session_ids,
        ..
    } = phone
        .execute(CoreCommand::RevokeAllPcSessions {
            session_id: id.clone(),
        })
        .await?
    else {
        return Err("expected revoke all".into());
    };
    assert_eq!(revoked_session_ids.len(), 1);
    timeout(Duration::from_secs(5), second.closed()).await?;
    assert_eq!(phone.status().await.get("sessions"), Some(&json!(0)));

    http(&phone, false, false).await?;
    assert_eq!(
        phone.server.effective_mode().await,
        TransportSecurityMode::HttpTrustedNetwork
    );
    let http_client = pair(&phone).await?;
    let CoreEvent::PcAccessTransportUpdated { settings, .. } = phone
        .execute(CoreCommand::ResetPcAccessTransport {
            session_id: id.clone(),
        })
        .await?
    else {
        return Err("expected transport updated".into());
    };
    assert_eq!(settings.security_mode, TransportSecurityMode::Tls);
    assert!(!settings.allow_http_override_acknowledged);
    assert!(settings.auto_reset_http_to_tls_on_disable);
    assert!(settings.auto_reset_http_to_tls_on_network_change);
    assert_eq!(phone.server.local_addr().await, Some(initial_addr));
    timeout(Duration::from_secs(5), http_client.closed()).await?;

    phone.disable().await;
    assert_eq!(phone.status().await.get("enabled"), Some(&json!(false)));
    http(&phone, false, false).await?;
    phone
        .execute(CoreCommand::ResetPcAccessTransport { session_id: id })
        .await?;
    assert_eq!(
        phone.server.settings().await.security_mode,
        TransportSecurityMode::Tls
    );
    assert!(
        phone
            .server
            .settings()
            .await
            .auto_reset_http_to_tls_on_disable
    );
    Ok(())
}

#[tokio::test]
async fn qr_pairing_works_alongside_one_time_code_transport_toggle_and_revocation() -> Result {
    let fixture = Fixture::new("qr-end-to-end")?;
    let mut phone = fixture.phone().await?;
    phone.network("wifi".into(), addresses()).await?;

    let status = phone.status().await;
    let tls_endpoint = Endpoint::new(
        status
            .get("url")
            .and_then(serde_json::Value::as_str)
            .ok_or("missing tls url")?,
        status
            .get("fingerprint")
            .and_then(serde_json::Value::as_str),
    )?;

    let code_client = pair(&phone).await?;
    let challenge = tls_endpoint
        .create_challenge(Some("Windows Companion".into()))
        .await?;
    let qr = crate::qr_decode::test_support::encode_windows_style_qr(&challenge.qr_payload)
        .ok_or("encode qr")?;
    let (w, h, stride, pixels) = crate::qr_decode::test_support::render_qr_grayscale(&qr, 6, 4, 20);

    let scan = phone.scan_qr_frame(w, h, stride, &pixels).await;
    assert_eq!(scan.get("status"), Some(&json!("pending_challenge")));
    assert_eq!(scan.get("clientLabel"), Some(&json!("Windows Companion")));
    assert_eq!(scan.get("transportMode"), Some(&json!("tls")));
    assert!(tls_endpoint.claim_challenge(&challenge).await?.is_none());

    let approved = phone
        .confirm_qr_pairing(challenge.challenge_id.clone(), true)
        .await?;
    assert_eq!(approved.get("type"), Some(&json!("pc_qr_pairing_approved")));
    let qr_client = tls_endpoint
        .claim_challenge(&challenge)
        .await?
        .ok_or("expected claimed tls client")?;
    assert_eq!(phone.status().await.get("sessions"), Some(&json!(2)));

    qr_client
        .execute(&CoreCommand::CreateFile {
            session_id: qr_client.session_id().clone(),
            path: "from-qr.txt".into(),
        })
        .await?;
    assert!(phone.changed().await?);

    phone
        .execute(CoreCommand::RevokePcSession {
            session_id: phone.session.clone(),
            target_session_id: qr_client.session_id().clone(),
        })
        .await?;
    timeout(Duration::from_secs(5), qr_client.closed()).await?;
    assert_eq!(phone.status().await.get("sessions"), Some(&json!(1)));
    code_client.disconnect().await;

    http(&phone, true, true).await?;
    let http_status = phone.status().await;
    let http_endpoint = Endpoint::new(
        http_status
            .get("url")
            .and_then(serde_json::Value::as_str)
            .ok_or("missing http url")?,
        None,
    )?;
    let http_challenge = http_endpoint
        .create_challenge(Some("ZeEx CLI".into()))
        .await?;
    let http_qr = crate::qr_decode::test_support::encode_cli_qr(&http_challenge.qr_payload)
        .ok_or("encode http qr")?;
    let (hw, hh, hstride, hpixels) =
        crate::qr_decode::test_support::render_qr_grayscale(&http_qr, 6, 4, 12);
    let http_scan = phone.scan_qr_frame(hw, hh, hstride, &hpixels).await;
    assert_eq!(http_scan.get("status"), Some(&json!("pending_challenge")));
    assert_eq!(
        http_scan.get("transportMode"),
        Some(&json!("http_trusted_network"))
    );
    phone
        .confirm_qr_pairing(http_challenge.challenge_id.clone(), true)
        .await?;
    let http_client = http_endpoint
        .claim_challenge(&http_challenge)
        .await?
        .ok_or("expected claimed http client")?;
    http_client
        .execute(&CoreCommand::GetContractVersion)
        .await?;

    phone.disable().await;
    timeout(Duration::from_secs(5), http_client.closed()).await?;
    assert_eq!(
        phone.server.effective_mode().await,
        TransportSecurityMode::Tls
    );
    Ok(())
}
