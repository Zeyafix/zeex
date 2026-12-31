use std::fs;
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;
use tokio::time::timeout;
use zeex_client::{Client, Endpoint, SessionUpdate, discover_lan_phones_at};
use zeex_core::{CoreCommand, CoreEvent, SessionAction, SessionId, TransportSecurityMode};
use zeex_server::auth::PairingChallengeKind;
use zeex_server::server::DiscoveryConfig;

use crate::phone::{FolderQuery, Phone};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

static FIXTURE_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) struct Fixture(pub(crate) PathBuf);

impl Fixture {
    pub(crate) fn new(name: &str) -> Result<Self> {
        let temp = if cfg!(target_os = "android") {
            PathBuf::from("temp")
        } else {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../temp")
        };
        fs::create_dir_all(&temp)?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let seq = FIXTURE_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = temp.join(format!(
            "android-{name}-{}-{nanos}-{seq}",
            std::process::id()
        ));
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
    let url = status
        .get("url")
        .and_then(serde_json::Value::as_str)
        .ok_or("no URL")?;
    let pending = Endpoint::start_manual_pairing(url, None, Some("Paired PC".into())).await?;
    let CoreEvent::PendingPcPairingsListed { requests, .. } = phone
        .execute(CoreCommand::ListPendingPcPairings {
            session_id: phone.session.clone(),
        })
        .await?
    else {
        return Err("missing pending pairing list".into());
    };
    let entry = requests
        .iter()
        .find(|item| item.challenge_id == pending.challenge_id())
        .ok_or("pending manual pairing not listed on phone")?;
    assert_eq!(
        entry.verification_code.as_deref(),
        pending.verification_code()
    );
    phone
        .execute(CoreCommand::ApprovePcPairing {
            session_id: phone.session.clone(),
            challenge_id: pending.challenge_id().to_owned(),
            verification_nonce: None,
            observed_cert_sha256: None,
            client_label: None,
        })
        .await?;
    Ok(pending.claim().await?.ok_or("expected approved client")?)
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
    phone.network("wifi".into(), addresses(), None).await?;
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
    phone.network("wifi".into(), addresses(), None).await?;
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
        phone.network("wifi".into(), addresses(), None).await?;
        http(&phone, reset, reset).await?;
        let client = pair(&phone).await?;
        phone.network("wifi".into(), addresses(), None).await?;
        assert_eq!(
            phone.server.effective_mode().await,
            TransportSecurityMode::HttpTrustedNetwork
        );
        assert_eq!(
            phone.status().await.get("sessions"),
            Some(&serde_json::json!(1))
        );
        phone.network("other".into(), addresses(), None).await?;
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
        phone.network("other".into(), ips, None).await?;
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
    phone.network("wifi".into(), addresses(), None).await?;
    let now = zeex_server::server::PcAccessServer::now_unix_secs();
    let leaf = phone.server.leaf_sha256_bytes().await;
    phone
        .server
        .with_auth_mut(|auth| -> Result {
            auth.create_pairing_challenge(
                "127.0.0.1",
                PairingChallengeKind::Qr,
                "test",
                TransportSecurityMode::Tls,
                None,
                leaf,
                now,
            )?;
            assert_eq!(auth.pending_pairing_challenge_count(now), 1);
            Ok(())
        })
        .await?;
    phone.disable().await;
    phone.network("wifi".into(), addresses(), None).await?;
    phone
        .server
        .with_auth(|auth| {
            assert_eq!(auth.pending_pairing_challenge_count(now), 0);
        })
        .await;
    assert!(phone.network("wifi".into(), vec![], None).await.is_err());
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
        .network("wifi-a".into(), vec![second_loopback], None)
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
        .network("wifi-a".into(), vec![second_loopback], None)
        .await?;
    assert_eq!(
        phone.server.effective_mode().await,
        TransportSecurityMode::HttpTrustedNetwork
    );
    phone.disable().await;
    phone.network("wifi-b".into(), addresses(), None).await?;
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

    phone
        .network("wifi-a".into(), vec![ip_a, lan_a], None)
        .await?;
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

    phone
        .network("wifi-b".into(), vec![ip_b, lan_b], None)
        .await?;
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
    phone
        .network("wifi-c".into(), vec![ip_a, lan_c], None)
        .await?;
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
async fn pending_manual_pairing_status_tracks_approval_cancel_and_disable() -> Result {
    let fixture = Fixture::new("pairing-status")?;
    let mut phone = fixture.phone().await?;
    phone
        .server
        .set_discovery_config(DiscoveryConfig::Custom("127.0.0.1:0".parse()?))
        .await;
    phone
        .network("wifi".into(), addresses(), Some("Galaxy A32".into()))
        .await?;
    let disc_addr = phone
        .server
        .discovery_addr()
        .await
        .ok_or("missing discovery addr")?;
    let found = discover_lan_phones_at(&[disc_addr], Duration::from_millis(200)).await?;
    assert_eq!(found.len(), 1);
    assert_eq!(
        found.first().map(|item| item.device_name.as_str()),
        Some("Galaxy A32")
    );
    assert_eq!(
        phone.status().await.get("pendingPairings"),
        Some(&serde_json::json!([]))
    );
    let url = phone
        .status()
        .await
        .get("url")
        .and_then(serde_json::Value::as_str)
        .ok_or("no URL")?
        .to_owned();

    let pending = Endpoint::start_manual_pairing(&url, None, Some("Desk PC".into())).await?;
    let sas = pending
        .verification_code()
        .ok_or("missing SAS verification code")?;
    let status = phone.status().await;
    assert_eq!(
        status.pointer("/pendingPairings/0/challengeId"),
        Some(&json!(pending.challenge_id()))
    );
    assert_eq!(
        status.pointer("/pendingPairings/0/verificationCode"),
        Some(&json!(sas))
    );
    assert!(pending.cancel().await?);
    assert_eq!(
        phone.status().await.get("pendingPairings"),
        Some(&serde_json::json!([]))
    );

    let second = Endpoint::start_manual_pairing(&url, None, Some("Laptop".into())).await?;
    assert_eq!(
        phone
            .status()
            .await
            .get("pendingPairings")
            .and_then(serde_json::Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    phone.disable().await;
    assert_eq!(
        phone.status().await.get("pendingPairings"),
        Some(&serde_json::json!([]))
    );
    assert!(phone.server.discovery_addr().await.is_none());
    assert!(second.claim().await.is_err());
    Ok(())
}

#[tokio::test]
async fn transport_reset_command_restores_tls_for_settings_screen() -> Result {
    let fixture = Fixture::new("settings-transport-reset")?;
    let mut phone = fixture.phone().await?;
    let id = phone.session.clone();
    phone.network("wifi".into(), addresses(), None).await?;
    let initial_addr = phone.server.local_addr().await.ok_or("no initial addr")?;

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
async fn qr_pairing_works_alongside_sas_and_in_http_mode() -> Result {
    let fixture = Fixture::new("qr-end-to-end")?;
    let mut phone = fixture.phone().await?;
    phone
        .network("wifi".into(), addresses(), Some("Galaxy A32".into()))
        .await?;

    let status = phone.status().await;
    let tls_url = status
        .get("url")
        .and_then(serde_json::Value::as_str)
        .ok_or("missing tls url")?
        .to_owned();

    let sas_client = pair(&phone).await?;
    let challenge =
        Endpoint::start_qr_pairing(&tls_url, None, Some("Windows Companion".into())).await?;
    let qr = crate::qr_decode::test_support::encode_windows_style_qr(challenge.qr_payload())
        .ok_or("encode qr")?;
    let (w, h, stride, pixels) = crate::qr_decode::test_support::render_qr_grayscale(&qr, 6, 4, 20);

    let scan = phone.scan_qr_frame(w, h, stride, &pixels).await;
    assert_eq!(scan.get("status"), Some(&json!("pending_challenge")));
    assert_eq!(scan.get("clientLabel"), Some(&json!("Windows Companion")));
    assert_eq!(scan.get("transportMode"), Some(&json!("tls")));
    assert!(challenge.claim().await?.is_none());

    let approved = phone
        .confirm_qr_pairing(challenge.challenge_id().to_owned(), true)
        .await?;
    assert_eq!(approved.get("type"), Some(&json!("pc_pairing_approved")));
    let qr_client = challenge
        .claim()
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

    qr_client.disconnect().await;
    sas_client.disconnect().await;

    http(&phone, true, true).await?;
    let http_status = phone.status().await;
    let http_url = http_status
        .get("url")
        .and_then(serde_json::Value::as_str)
        .ok_or("missing http url")?
        .to_owned();
    let http_challenge =
        Endpoint::start_qr_pairing(&http_url, None, Some("ZeEx CLI".into())).await?;
    let http_qr = crate::qr_decode::test_support::encode_cli_qr(http_challenge.qr_payload())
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
        .confirm_qr_pairing(http_challenge.challenge_id().to_owned(), true)
        .await?;
    let http_client = http_challenge
        .claim()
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

async fn assert_phone_animated_format(phone: &mut Phone, animated_name: &str) -> Result {
    let (header, bytes) = phone
        .image_preview(animated_name.into(), 256, 256, false)
        .await?;
    assert_eq!(header.get("animated"), Some(&json!(true)));
    assert_eq!(header.get("staticFallback"), Some(&json!(false)));
    let frames = header
        .get("frames")
        .and_then(serde_json::Value::as_array)
        .ok_or("missing animation frames")?;
    assert_eq!(frames.len(), 3);
    let expected_total: usize = frames
        .iter()
        .map(|item| {
            usize::try_from(
                item.get("byteLength")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
            )
            .unwrap_or(0)
        })
        .sum();
    assert_eq!(bytes.len(), expected_total);

    let (reduced_header, reduced_bytes) = phone
        .image_preview(animated_name.into(), 256, 256, true)
        .await?;
    assert_eq!(reduced_header.get("animated"), Some(&json!(true)));
    assert_eq!(reduced_header.get("staticFallback"), Some(&json!(true)));
    assert_eq!(
        reduced_header
            .get("frames")
            .and_then(serde_json::Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(reduced_bytes.len(), 24 * 16 * 4);
    Ok(())
}

#[tokio::test]
async fn phone_image_viewer_supports_non_rotatable_svg_and_bounded_animation() -> Result {
    let fixture = Fixture::new("image-formats")?;
    let mut phone = fixture.phone().await?;
    let fixtures_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/images");
    let storage = fixture.0.join("storage");
    for name in ["valid.svg", "animated.webp"] {
        fs::copy(fixtures_dir.join(name), storage.join(name))?;
    }

    let page = phone.folder(FolderQuery::simple(0, 32)).await?;
    let rows = page
        .get("rows")
        .and_then(serde_json::Value::as_array)
        .ok_or("missing folder rows")?;
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row.get("viewer"), Some(&json!("image")));
    }

    let (header, rgba) = phone
        .image_preview("valid.svg".into(), 256, 256, false)
        .await?;
    assert_eq!(header.get("format"), Some(&json!("svg")));
    assert_eq!(header.get("width"), Some(&json!(256)));
    assert_eq!(header.get("height"), Some(&json!(128)));
    assert_eq!(
        header.pointer("/meta/supportsLosslessRotation"),
        Some(&json!(false))
    );
    assert_eq!(header.pointer("/meta/canRotate"), Some(&json!(false)));
    assert_eq!(header.pointer("/meta/isVector"), Some(&json!(true)));
    assert_eq!(u64::try_from(rgba.len())?, 256 * 128 * 4);
    assert!(
        phone
            .rotate_image(
                "valid.svg".into(),
                zeex_core::RotationDirection::Right90,
                256,
                256
            )
            .await
            .is_err()
    );

    assert_phone_animated_format(&mut phone, "animated.webp").await?;

    Ok(())
}

#[tokio::test]
async fn pc_upload_remains_visible_in_current_folder_after_disconnect_and_disable() -> Result {
    let fixture = Fixture::new("pc-upload-return")?;
    let mut phone = fixture.phone().await?;
    let storage = fixture.0.join("storage");
    let inbox = storage.join("Inbox");
    fs::create_dir(&inbox)?;
    for idx in 1..=5_u32 {
        fs::write(inbox.join(format!("item-{idx:02}.txt")), format!("v{idx}"))?;
    }

    let id = phone.session.clone();
    phone
        .execute(CoreCommand::Session {
            session_id: id.clone(),
            action: SessionAction::NavigateTo {
                path: "Inbox".into(),
            },
        })
        .await?;
    phone
        .execute(CoreCommand::Session {
            session_id: id.clone(),
            action: SessionAction::SelectOnly {
                path: "Inbox/item-02.txt".into(),
            },
        })
        .await?;
    let before = phone.folder(FolderQuery::simple(0, 16)).await?;
    assert_eq!(before.get("path"), Some(&json!("Inbox")));
    assert_eq!(before.get("total"), Some(&json!(5)));
    let _ = phone.changed().await?;

    phone.network("wifi".into(), addresses(), None).await?;
    let client = pair(&phone).await?;

    let pc_dir = fixture.0.join("pc-local");
    fs::create_dir(&pc_dir)?;
    let payload: Vec<u8> = (0..14_800_usize)
        .map(|i| b'a' + u8::try_from(i % 26).unwrap_or(0))
        .collect();
    fs::write(pc_dir.join("upload-06.txt"), &payload)?;
    let pc_root = zeex_core::StorageRoot::new(&pc_dir)?;
    let outcome = client
        .upload_file(
            &pc_root,
            "upload-06.txt",
            "Inbox/upload-06.txt",
            None,
            |_| Ok(()),
        )
        .await?;
    assert!(matches!(
        outcome,
        zeex_core::UploadOutcome::Stored { ref path, .. } if path == "Inbox/upload-06.txt"
    ));

    client
        .download_file(
            "Inbox/upload-06.txt",
            &pc_root,
            "roundtrip-06.txt",
            None,
            |_| Ok(()),
        )
        .await?;
    assert_eq!(fs::read(pc_dir.join("roundtrip-06.txt"))?, payload);

    drop(client);
    phone.disable().await;

    assert!(phone.changed().await?);
    let mut reload = FolderQuery::simple(0, 16);
    reload.force_reload = true;
    let after = phone.folder(reload).await?;
    assert_eq!(after.get("path"), Some(&json!("Inbox")));
    assert_eq!(after.get("total"), Some(&json!(6)));
    let rows = after
        .get("rows")
        .and_then(serde_json::Value::as_array)
        .ok_or("missing rows")?;
    assert_eq!(rows.len(), 6);
    assert_eq!(
        rows.iter()
            .find(|row| row.pointer("/entry/name") == Some(&json!("item-02.txt")))
            .and_then(|row| row.pointer("/entry/selected")),
        Some(&json!(true))
    );
    assert_eq!(
        rows.iter()
            .find(|row| row.pointer("/entry/name") == Some(&json!("upload-06.txt")))
            .and_then(|row| row.pointer("/entry/selected")),
        Some(&json!(false))
    );
    Ok(())
}

#[tokio::test]
async fn rename_entry_clears_android_selection_mode_and_supports_reselection() -> Result {
    let fixture = Fixture::new("rename-clears-selection")?;
    let storage = fixture.0.join("storage");
    std::fs::create_dir_all(storage.join("Inbox"))?;
    std::fs::write(storage.join("Inbox/alpha.txt"), b"alpha")?;
    std::fs::write(storage.join("Inbox/taken.txt"), b"taken")?;

    let mut phone = fixture.phone().await?;
    phone
        .execute(CoreCommand::Session {
            session_id: phone.session.clone(),
            action: SessionAction::NavigateTo {
                path: "Inbox".into(),
            },
        })
        .await?;
    phone
        .execute(CoreCommand::Session {
            session_id: phone.session.clone(),
            action: SessionAction::SelectOnly {
                path: "Inbox/alpha.txt".into(),
            },
        })
        .await?;

    let reload_query = || {
        let mut query = FolderQuery::simple(0, 16);
        query.force_reload = true;
        query
    };
    let before = phone.folder(reload_query()).await?;
    assert_eq!(before.get("selected"), Some(&json!(1)));
    assert_eq!(before.pointer("/toolbar/selectionMode"), Some(&json!(true)));
    assert_eq!(
        before.pointer("/toolbar/selectedPaths"),
        Some(&json!(["Inbox/alpha.txt"]))
    );
    assert_eq!(
        before.pointer("/toolbar/renameSelection"),
        Some(&json!({ "start": 0, "end": 5 }))
    );

    let failed = phone
        .execute(CoreCommand::RenameEntry {
            session_id: phone.session.clone(),
            from_path: "Inbox/alpha.txt".into(),
            to_path: "Inbox/taken.txt".into(),
        })
        .await;
    assert!(failed.is_err());
    let after_failed = phone.folder(reload_query()).await?;
    assert_eq!(after_failed.get("selected"), Some(&json!(1)));
    assert_eq!(
        after_failed.pointer("/toolbar/selectedPaths"),
        Some(&json!(["Inbox/alpha.txt"]))
    );

    phone
        .execute(CoreCommand::RenameEntry {
            session_id: phone.session.clone(),
            from_path: "Inbox/alpha.txt".into(),
            to_path: "Inbox/renamed.txt".into(),
        })
        .await?;
    let after = phone.folder(reload_query()).await?;
    assert_eq!(after.get("selected"), Some(&json!(0)));
    assert_eq!(after.pointer("/toolbar/selectionMode"), Some(&json!(false)));
    assert_eq!(after.pointer("/toolbar/selectedPaths"), Some(&json!([])));
    assert_eq!(after.pointer("/toolbar/renameSelection"), None);
    assert_eq!(
        after.pointer("/toolbar/primaryGroups/0/kind"),
        Some(&json!("create"))
    );
    let rows = after
        .get("rows")
        .and_then(serde_json::Value::as_array)
        .ok_or("missing rows")?;
    assert!(
        rows.iter()
            .all(|row| row.pointer("/entry/selected") == Some(&json!(false)))
    );
    assert!(
        rows.iter()
            .any(|row| row.pointer("/entry/name") == Some(&json!("renamed.txt")))
    );

    phone
        .execute(CoreCommand::Session {
            session_id: phone.session.clone(),
            action: SessionAction::SelectOnly {
                path: "Inbox/renamed.txt".into(),
            },
        })
        .await?;
    let reselected = phone.folder(reload_query()).await?;
    assert_eq!(reselected.get("selected"), Some(&json!(1)));
    assert_eq!(
        reselected.pointer("/toolbar/selectionMode"),
        Some(&json!(true))
    );
    assert_eq!(
        reselected.pointer("/toolbar/selectedPaths"),
        Some(&json!(["Inbox/renamed.txt"]))
    );
    Ok(())
}

#[tokio::test]
async fn back_action_navigates_up_from_selected_subfolder_and_keeps_root_selection() -> Result {
    let fixture = Fixture::new("back-navigates-up")?;
    let storage = fixture.0.join("storage");
    fs::create_dir_all(storage.join("Photos"))?;
    fs::write(storage.join("Photos/pic.txt"), b"pic")?;
    fs::write(storage.join("root.txt"), b"root")?;

    let mut phone = fixture.phone().await?;
    let session_id = phone.session.clone();
    let session = |action| CoreCommand::Session {
        session_id: session_id.clone(),
        action,
    };
    let reload = || {
        let mut query = FolderQuery::simple(0, 16);
        query.force_reload = true;
        query
    };

    phone
        .execute(session(SessionAction::NavigateTo {
            path: "Photos".into(),
        }))
        .await?;
    phone
        .execute(session(SessionAction::SelectOnly {
            path: "Photos/pic.txt".into(),
        }))
        .await?;
    let selected = phone.folder(reload()).await?;
    assert_eq!(selected.get("path"), Some(&json!("Photos")));
    assert_eq!(selected.get("selected"), Some(&json!(1)));

    let back_from_sub = phone.execute(session(SessionAction::Back)).await?;
    assert!(matches!(
        back_from_sub,
        CoreEvent::BackHandled {
            outcome: zeex_core::BackActionOutcome::NavigatedUp { ref path },
            ..
        } if path.is_empty()
    ));
    let after_up = phone.folder(reload()).await?;
    assert_eq!(after_up.get("path"), Some(&json!("")));
    assert_eq!(after_up.get("selected"), Some(&json!(0)));

    phone
        .execute(session(SessionAction::SelectOnly {
            path: "root.txt".into(),
        }))
        .await?;
    let back_at_root = phone.execute(session(SessionAction::Back)).await?;
    assert!(matches!(
        back_at_root,
        CoreEvent::BackHandled {
            outcome: zeex_core::BackActionOutcome::AtRoot,
            ..
        }
    ));
    let still_selected = phone.folder(reload()).await?;
    assert_eq!(still_selected.get("path"), Some(&json!("")));
    assert_eq!(still_selected.get("selected"), Some(&json!(1)));

    phone
        .execute(session(SessionAction::ClearSelection))
        .await?;
    let cleared = phone.folder(reload()).await?;
    assert_eq!(cleared.get("selected"), Some(&json!(0)));
    Ok(())
}

#[tokio::test]
async fn phone_navigation_restores_parent_scroll_and_top_px_across_back_up_and_breadcrumb() -> Result
{
    let fixture = Fixture::new("scroll-restore")?;
    let storage = fixture.0.join("storage");
    fs::create_dir_all(storage.join("000-A/000-B"))?;
    for i in 0..35_u32 {
        fs::write(storage.join(format!("root-{i:02}.txt")), b"r")?;
        fs::write(storage.join(format!("000-A/a-{i:02}.txt")), b"a")?;
        fs::write(storage.join(format!("000-A/000-B/b-{i:02}.txt")), b"b")?;
    }

    let mut phone = fixture.phone().await?;
    let reload = || {
        let mut query = FolderQuery::simple(0, 16);
        query.force_reload = true;
        query
    };

    let root_initial = phone.folder(reload()).await?;
    assert_eq!(root_initial.get("first"), Some(&json!(0)));
    assert_eq!(root_initial.get("topPx"), Some(&json!(0)));

    phone
        .navigate(
            zeex_ui::NavigationAction::NavigateTo {
                path: "000-A".into(),
            },
            14,
            -18,
        )
        .await?;
    let inside_a = phone.folder(reload()).await?;
    assert_eq!(inside_a.get("path"), Some(&json!("000-A")));
    assert_eq!(inside_a.get("first"), Some(&json!(0)));
    assert_eq!(inside_a.get("topPx"), Some(&json!(0)));
    assert_eq!(inside_a.get("restoredScroll"), Some(&json!(false)));

    phone
        .navigate(
            zeex_ui::NavigationAction::NavigateTo {
                path: "000-A/000-B".into(),
            },
            9,
            -7,
        )
        .await?;
    let inside_b = phone.folder(reload()).await?;
    assert_eq!(inside_b.get("path"), Some(&json!("000-A/000-B")));
    assert_eq!(inside_b.get("first"), Some(&json!(0)));

    phone
        .navigate(zeex_ui::NavigationAction::Back, 34, -24)
        .await?;
    let back_to_a = phone.folder(reload()).await?;
    assert_eq!(back_to_a.get("path"), Some(&json!("000-A")));
    assert_eq!(back_to_a.get("first"), Some(&json!(9)));
    assert_eq!(back_to_a.get("topPx"), Some(&json!(-7)));
    assert_eq!(back_to_a.get("restoredScroll"), Some(&json!(true)));

    phone
        .navigate(zeex_ui::NavigationAction::NavigateUp, 20, -12)
        .await?;
    let up_to_root = phone.folder(reload()).await?;
    assert_eq!(up_to_root.get("path"), Some(&json!("")));
    assert_eq!(up_to_root.get("first"), Some(&json!(14)));
    assert_eq!(up_to_root.get("topPx"), Some(&json!(-18)));
    assert_eq!(up_to_root.get("restoredScroll"), Some(&json!(true)));

    phone
        .navigate(
            zeex_ui::NavigationAction::NavigateTo {
                path: "000-A".into(),
            },
            0,
            0,
        )
        .await?;
    let reentered_a = phone.folder(reload()).await?;
    assert_eq!(reentered_a.get("first"), Some(&json!(0)));

    phone
        .navigate(zeex_ui::NavigationAction::Breadcrumb { index: 0 }, 30, -10)
        .await?;
    let crumb_root = phone.folder(reload()).await?;
    assert_eq!(crumb_root.get("path"), Some(&json!("")));
    assert_eq!(crumb_root.get("first"), Some(&json!(0)));
    assert_eq!(crumb_root.get("topPx"), Some(&json!(0)));
    assert_eq!(crumb_root.get("restoredScroll"), Some(&json!(true)));
    Ok(())
}
