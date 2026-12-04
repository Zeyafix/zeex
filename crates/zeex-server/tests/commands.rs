#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rustls::version::TLS13;
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::{CertificateDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use zeex_core::{
    ClipboardMode, ConflictOperation, ConflictPolicy, ConflictResolution, CoreCommand, CoreEvent,
    SessionId, TransferEntryOutcome, TransportSecurityMode,
};
use zeex_server::api::ApiEnvelope;
use zeex_server::auth::{IssuedPcSession, PcAuthManager, QrClaimOutcome, QrPairingPayload};
use zeex_server::server::PcAccessServer;
use zeex_server::transport::{NetworkIdentity, default_crypto_provider};

type TestResult = Result<(), Box<dyn Error>>;
static SERVER_CMD_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn create(label: &str) -> Result<Self, Box<dyn Error>> {
        let root = repo_root()?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let seq = SERVER_CMD_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = root.join("temp").join(format!(
            "zeex-server-cmd-{label}-{}-{nanos}-{seq}",
            process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn repo_root() -> Result<PathBuf, Box<dyn Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("failed to resolve workspace root")?;
    Ok(root.to_path_buf())
}

fn build_tls_client(
    trusted_ca: CertificateDer<'static>,
) -> Result<Arc<ClientConfig>, Box<dyn Error>> {
    let mut roots = RootCertStore::empty();
    roots.add(trusted_ca)?;
    let config = ClientConfig::builder_with_provider(default_crypto_provider())
        .with_protocol_versions(&[&TLS13])?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

fn pair_via_qr(
    auth: &mut PcAuthManager,
    label: &str,
    mode: TransportSecurityMode,
    now_unix_secs: u64,
) -> Result<IssuedPcSession, Box<dyn Error>> {
    let challenge = auth.create_qr_challenge(label, mode, now_unix_secs)?;
    let parsed = QrPairingPayload::parse(&challenge.qr_payload)?;
    auth.approve_qr_challenge(
        &parsed.challenge_id,
        &parsed.verification_nonce,
        now_unix_secs,
    )?;
    match auth.claim_qr_challenge(
        &challenge.challenge_id,
        &challenge.claim_secret,
        now_unix_secs,
    )? {
        QrClaimOutcome::Approved(issued) => Ok(issued),
        other => Err(format!("expected approved QR claim, got {other:?}").into()),
    }
}

async fn post_command_https(
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    bearer_token: Option<&str>,
    command: &CoreCommand,
) -> Result<(u16, String), Box<dyn Error>> {
    let body = serde_json::to_string(command)?;
    let host_header = format!("127.0.0.1:{}", addr.port());
    let auth_header = bearer_token.map_or_else(String::new, |token| {
        format!("Authorization: Bearer {token}\r\n")
    });
    let request = format!(
        "POST /api/commands HTTP/1.1\r\nHost: {host_header}\r\n{auth_header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );

    let tcp = TcpStream::connect(addr).await?;
    let connector = TlsConnector::from(client_config);
    let server_name = ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into());
    let mut tls = connector.connect(server_name, tcp).await?;
    tls.write_all(request.as_bytes()).await?;
    tls.flush().await?;

    let mut raw_response = Vec::new();
    let _ = tls.read_to_end(&mut raw_response).await?;
    let text = String::from_utf8(raw_response)?;
    let (head, resp_body) = text
        .split_once("\r\n\r\n")
        .ok_or("malformed HTTP response")?;
    let status_line = head.lines().next().ok_or("missing HTTP status line")?;
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or("missing status code")?
        .parse()?;
    Ok((status_code, resp_body.to_owned()))
}

struct LiveCommandClient {
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    bearer_token: String,
    session_id: SessionId,
}

impl LiveCommandClient {
    async fn execute(&self, command: &CoreCommand) -> Result<CoreEvent, Box<dyn Error>> {
        let (status, body) = post_command_https(
            self.addr,
            Arc::clone(&self.client_config),
            Some(&self.bearer_token),
            command,
        )
        .await?;
        assert_eq!(status, 200);
        let envelope: ApiEnvelope<CoreEvent> = serde_json::from_str(&body)?;
        Ok(envelope.data)
    }
}

async fn setup_live_server(
    state_dir: &Path,
    storage_dir: &Path,
) -> Result<(PcAccessServer, LiveCommandClient), Box<dyn Error>> {
    let server = PcAccessServer::with_state_and_storage_dir(state_dir, storage_dir)?;
    let network = NetworkIdentity::new(
        "wifi:office",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 2, 10))],
    )?;
    let _ = server.enable_with_ephemeral_port(network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let client_config = build_tls_client(server.ca_cert_der().await)?;
    let now = PcAccessServer::now_unix_secs();
    let issued = server
        .with_auth_mut(|auth| pair_via_qr(auth, "PC Agent", TransportSecurityMode::Tls, now))
        .await?;
    let _ = server
        .with_runtime_mut(|runtime| runtime.register_pc_session(issued.summary.session_id.clone()))
        .await?;
    let client = LiveCommandClient {
        addr,
        client_config,
        bearer_token: issued.bearer_token,
        session_id: issued.summary.session_id,
    };
    Ok((server, client))
}

async fn assert_command_auth_and_session_binding(
    client: &LiveCommandClient,
    session_id: &SessionId,
) -> TestResult {
    let (unauth_status, _) = post_command_https(
        client.addr,
        Arc::clone(&client.client_config),
        None,
        &CoreCommand::ListTrash {
            session_id: session_id.clone(),
        },
    )
    .await?;
    assert_eq!(unauth_status, 401);

    let (spoofed_status, _) = post_command_https(
        client.addr,
        Arc::clone(&client.client_config),
        Some(&client.bearer_token),
        &CoreCommand::ListTrash {
            session_id: SessionId::new("pc-spoofed-other-tab")?,
        },
    )
    .await?;
    assert_eq!(spoofed_status, 403);
    Ok(())
}

#[tokio::test]
async fn live_https_commands_endpoint_executes_conflict_aware_copy_paste_trash_and_restore()
-> TestResult {
    let state_dir = TempTestDir::create("state")?;
    let storage_dir = TempTestDir::create("storage")?;
    fs::create_dir_all(storage_dir.path().join("src"))?;
    fs::create_dir_all(storage_dir.path().join("dst"))?;
    fs::write(storage_dir.path().join("src").join("notes.txt"), b"v2-http")?;
    fs::write(storage_dir.path().join("dst").join("notes.txt"), b"v1-disk")?;

    let (server, client) = setup_live_server(state_dir.path(), storage_dir.path()).await?;
    let session_id = client.session_id.clone();
    assert_command_auth_and_session_binding(&client, &session_id).await?;

    let CoreEvent::TransferCompleted { entries, .. } = client
        .execute(&CoreCommand::CopyEntries {
            session_id: session_id.clone(),
            sources: vec![String::from("src/notes.txt")],
            destination_dir: String::from("dst"),
            conflict_resolution: Some(ConflictResolution {
                policy: ConflictPolicy::Overwrite,
                apply_to_all: false,
            }),
        })
        .await?
    else {
        return Err("expected TransferCompleted over HTTPS".into());
    };
    let Some(TransferEntryOutcome::Copied {
        overwritten_trash_item_id: Some(replaced_trash_id),
        ..
    }) = entries.first()
    else {
        return Err("expected Copied outcome with overwrittenTrashItemId".into());
    };
    assert_eq!(
        fs::read(storage_dir.path().join("dst").join("notes.txt"))?,
        b"v2-http"
    );

    let _ = client
        .execute(&CoreCommand::SetClipboard {
            session_id: session_id.clone(),
            mode: ClipboardMode::Copy,
            paths: vec![String::from("src/notes.txt")],
        })
        .await?;

    let CoreEvent::ConflictRequired {
        conflict_id,
        prompt,
        ..
    } = client
        .execute(&CoreCommand::PasteClipboard {
            session_id: session_id.clone(),
            destination_dir: String::from("dst"),
            conflict_resolution: None,
        })
        .await?
    else {
        return Err("expected ConflictRequired on PasteClipboard".into());
    };
    assert_eq!(prompt.operation, ConflictOperation::Copy);

    let resolved = client
        .execute(&CoreCommand::ResolveConflict {
            session_id: session_id.clone(),
            conflict_id,
            resolution: ConflictResolution {
                policy: ConflictPolicy::Rename,
                apply_to_all: false,
            },
        })
        .await?;
    assert!(matches!(resolved, CoreEvent::TransferCompleted { .. }));
    assert_eq!(
        fs::read(storage_dir.path().join("dst").join("notes (1).txt"))?,
        b"v2-http"
    );

    let restored = client
        .execute(&CoreCommand::RestoreFromTrash {
            session_id,
            item_ids: vec![replaced_trash_id.clone()],
            conflict_resolution: Some(ConflictResolution {
                policy: ConflictPolicy::Overwrite,
                apply_to_all: false,
            }),
        })
        .await?;
    assert!(matches!(restored, CoreEvent::TrashRestored { .. }));
    assert_eq!(
        fs::read(storage_dir.path().join("dst").join("notes.txt"))?,
        b"v1-disk"
    );

    let _ = server.disable().await;
    Ok(())
}
