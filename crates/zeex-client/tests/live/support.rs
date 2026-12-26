use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::time::timeout;
use zeex_client::{Client, Endpoint, SessionUpdate, SessionUpdates};
use zeex_core::{CoreCommand, CoreEvent, SessionAction, SessionId, SessionSnapshot};
use zeex_server::auth::AuthConfig;
use zeex_server::server::PcAccessServer;
use zeex_server::transport::NetworkIdentity;

pub(crate) type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;
static FIXTURE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub(crate) struct Fixture {
    pub(crate) server: PcAccessServer,
    pub(crate) endpoint: Endpoint,
    pub(crate) root: PathBuf,
}

impl Fixture {
    pub(crate) async fn start(label: &str) -> Result<Self> {
        Self::with_auth(
            label,
            AuthConfig {
                heartbeat_timeout_secs: 4,
                ..AuthConfig::secure_default()
            },
        )
        .await
    }

    pub(crate) async fn with_auth(label: &str, config: AuthConfig) -> Result<Self> {
        let temp = if cfg!(target_os = "android") {
            PathBuf::from("temp")
        } else {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../temp")
        };
        let sequence = FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let root = temp.join(format!(
            "client-{label}-{}-{}-{sequence}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        let storage = root.join("storage");
        fs::create_dir_all(storage.join("docs"))?;
        fs::write(storage.join("docs/a.txt"), b"a")?;
        let server = PcAccessServer::with_state_storage_and_auth_config(
            root.join("state"),
            &storage,
            config,
        )?;
        server.enable_with_ephemeral_port(network(1)?).await?;
        let addr = server.local_addr().await.ok_or("missing listener")?;
        let pin = server
            .leaf_sha256_fingerprint()
            .await
            .ok_or("missing fingerprint")?;
        let endpoint = Endpoint::new(&format!("https://127.0.0.1:{}", addr.port()), Some(&pin))?;
        Ok(Self {
            server,
            endpoint,
            root,
        })
    }

    pub(crate) async fn pair(&self) -> Result<Client> {
        let pending = Endpoint::start_manual_pairing(&self.endpoint.url(), None, None).await?;
        let expected_code = pending.verification_code().map(ToOwned::to_owned);
        let phone = SessionId::new("phone")?;
        let CoreEvent::PendingPcPairingsListed { requests, .. } = self
            .server
            .execute_phone_command(CoreCommand::ListPendingPcPairings {
                session_id: phone.clone(),
            })
            .await?
        else {
            return Err("expected pending pairing list".into());
        };
        let matched = requests
            .iter()
            .find(|item| item.challenge_id == pending.challenge_id())
            .ok_or("missing pending manual pairing on phone")?;
        assert_eq!(matched.verification_code, expected_code);
        self.server
            .execute_phone_command(CoreCommand::ApprovePcPairing {
                session_id: phone,
                challenge_id: pending.challenge_id().to_owned(),
                verification_nonce: None,
                observed_cert_sha256: None,
                client_label: None,
            })
            .await?;
        Ok(pending.claim().await?.ok_or("expected approved client")?)
    }
}

pub(crate) fn network(id: u8) -> Result<NetworkIdentity> {
    Ok(NetworkIdentity::new(
        format!("wifi:{id}"),
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, id))],
    )?)
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub(crate) fn download_root(fixture: &Fixture) -> Result<zeex_core::StorageRoot> {
    let root = fixture.root.join("downloads");
    fs::create_dir(&root)?;
    Ok(zeex_core::StorageRoot::new(root)?)
}

pub(crate) fn transfer_files_removed(dir: &Path) -> std::io::Result<bool> {
    if dir.exists() {
        for entry in fs::read_dir(dir)? {
            let name = entry?.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("stage-") || name.ends_with(".tmp") {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(crate) async fn action(client: &Client, action: SessionAction) -> Result<SessionSnapshot> {
    let event = client
        .execute(&CoreCommand::Session {
            session_id: client.session_id().clone(),
            action,
        })
        .await?;
    let CoreEvent::SessionState { snapshot } = event else {
        return Err("expected session state".into());
    };
    Ok(snapshot)
}

pub(crate) async fn receive(updates: &mut SessionUpdates<'_>) -> Result<SessionUpdate> {
    Ok(timeout(Duration::from_secs(3), updates.recv()).await??)
}

pub(crate) async fn answer_health(
    listener: &tokio::net::TcpListener,
    version: zeex_core::ContractVersion,
) -> Result {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (stream, _) = listener.accept().await?;
    let mut stream = BufReader::new(stream);
    let mut request = String::new();
    while !request.ends_with("\r\n\r\n") {
        if stream.read_line(&mut request).await? == 0 {
            return Err("incomplete health request".into());
        }
    }
    assert!(request.starts_with("GET /api/health "));
    assert!(!request.to_ascii_lowercase().contains("authorization:"));
    let body = serde_json::to_string(&zeex_protocol::ApiEnvelope {
        contract_version: version,
        data: (),
    })?;
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.get_mut().write_all(response.as_bytes()).await?;
    Ok(())
}
