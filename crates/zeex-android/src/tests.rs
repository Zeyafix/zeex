use std::fs;
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::time::Duration;

use tokio::time::timeout;
use zeex_client::{Client, Endpoint, SessionUpdate};
use zeex_core::{CoreCommand, CoreEvent, SessionAction, SessionId, TransportSecurityMode};

use crate::phone::Phone;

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
    assert!(
        phone
            .folder(0, None)
            .await?
            .to_string()
            .contains("remote.txt")
    );
    let remote = phone
        .server
        .with_runtime(|core| core.sessions().session_snapshot(client.session_id()))
        .await?;
    assert!(remote.clipboard.is_none());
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
    assert!(phone.folder(0, None).await.is_ok());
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
    assert!(phone.folder(0, None).await.is_ok());
    Ok(())
}
