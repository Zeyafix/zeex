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
    ClipboardMode, ConflictActualState, ConflictOperation, ConflictPolicy, ConflictResolution,
    CoreCommand, CoreEvent, LineEndingStyle, OpenedTextDocument, SessionId, TextDocumentSaveMode,
    TransferEntryOutcome, TransportSecurityMode, UTF8_BOM, ZeexError,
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

    async fn execute_error(
        &self,
        command: &CoreCommand,
        expected_status: u16,
    ) -> Result<ZeexError, Box<dyn Error>> {
        let (status, body) = post_command_https(
            self.addr,
            Arc::clone(&self.client_config),
            Some(&self.bearer_token),
            command,
        )
        .await?;
        assert_eq!(status, expected_status);
        let envelope: ApiEnvelope<ZeexError> = serde_json::from_str(&body)?;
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
    let client = LiveCommandClient {
        addr,
        client_config,
        bearer_token: issued.bearer_token,
    };
    Ok((server, client))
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
    let session_id = SessionId::new("pc-http-agent")?;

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

async fn verify_https_text_conflict_and_guards(
    client: &LiveCommandClient,
    session_id: &SessionId,
    document_id: &str,
    note_path: &Path,
) -> TestResult {
    fs::write(note_path, b"external-disk-edit\r\n")?;
    let _ = client
        .execute(&CoreCommand::UpdateTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.to_owned(),
            content: String::from("pc-resolved\n"),
        })
        .await?;
    let conflict = client
        .execute(&CoreCommand::SaveTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.to_owned(),
            mode: TextDocumentSaveMode::StrictRevision,
        })
        .await?;
    assert!(matches!(
        conflict,
        CoreEvent::TextDocumentExternalConflict {
            actual_state: ConflictActualState::Modified { .. },
            ..
        }
    ));
    assert_eq!(fs::read(note_path)?, b"external-disk-edit\r\n");

    let forced = client
        .execute(&CoreCommand::SaveTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.to_owned(),
            mode: TextDocumentSaveMode::ForceOverwrite,
        })
        .await?;
    assert!(matches!(forced, CoreEvent::TextDocumentSaved { .. }));

    let mut expected_forced = Vec::from(UTF8_BOM);
    expected_forced.extend_from_slice(b"pc-resolved\r\n");
    assert_eq!(fs::read(note_path)?, expected_forced);

    let wrong_session = SessionId::new("other-pc-tab")?;
    let denied = client
        .execute_error(
            &CoreCommand::UpdateTextDocument {
                session_id: wrong_session,
                document_id: document_id.to_owned(),
                content: String::from("forbidden\n"),
            },
            403,
        )
        .await?;
    assert!(matches!(denied, ZeexError::PermissionDenied { .. }));

    let closed = client
        .execute(&CoreCommand::CloseTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.to_owned(),
        })
        .await?;
    assert!(matches!(closed, CoreEvent::TextDocumentClosed { .. }));

    let missing = client
        .execute_error(
            &CoreCommand::UndoTextDocument {
                session_id: session_id.clone(),
                document_id: document_id.to_owned(),
            },
            404,
        )
        .await?;
    assert!(matches!(missing, ZeexError::NotFound { .. }));
    Ok(())
}

async fn verify_https_text_validation_errors(
    client: &LiveCommandClient,
    session_id: &SessionId,
) -> TestResult {
    let binary_err = client
        .execute_error(
            &CoreCommand::OpenTextDocument {
                session_id: session_id.clone(),
                path: String::from("binary.txt"),
                max_editable_bytes: None,
                window_bytes: None,
            },
            422,
        )
        .await?;
    assert!(matches!(binary_err, ZeexError::BinaryTextFile { .. }));

    let invalid_window_err = client
        .execute_error(
            &CoreCommand::ReadTextWindow {
                session_id: session_id.clone(),
                path: String::from("pc-note.txt"),
                offset_bytes: 0,
                max_bytes: Some(0),
            },
            400,
        )
        .await?;
    assert!(matches!(
        invalid_window_err,
        ZeexError::InvalidTextWindow { .. }
    ));
    Ok(())
}

#[tokio::test]
async fn live_https_commands_endpoint_executes_text_edit_undo_redo_save_and_conflict_detection()
-> TestResult {
    let state_dir = TempTestDir::create("text-state")?;
    let storage_dir = TempTestDir::create("text-storage")?;
    let note_path = storage_dir.path().join("pc-note.txt");
    let mut bom_crlf = Vec::from(UTF8_BOM);
    bom_crlf.extend_from_slice("Строка 1\r\nСтрока 2\r\n".as_bytes());
    fs::write(&note_path, &bom_crlf)?;
    fs::write(
        storage_dir.path().join("binary.txt"),
        [0x89, b'P', b'N', b'G', 0x00, 0x02],
    )?;

    let (server, client) = setup_live_server(state_dir.path(), storage_dir.path()).await?;
    let session_id = SessionId::new("pc-text-session")?;
    verify_https_text_validation_errors(&client, &session_id).await?;

    let CoreEvent::TextDocumentOpened {
        outcome:
            OpenedTextDocument::Editable {
                document_id,
                snapshot: opened,
            },
        ..
    } = client
        .execute(&CoreCommand::OpenTextDocument {
            session_id: session_id.clone(),
            path: String::from("pc-note.txt"),
            max_editable_bytes: None,
            window_bytes: None,
        })
        .await?
    else {
        return Err("expected Editable TextDocumentOpened over HTTPS".into());
    };
    assert_eq!(opened.line_ending, LineEndingStyle::Crlf);
    assert!(opened.has_utf8_bom);

    let _ = client
        .execute(&CoreCommand::UpdateTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.clone(),
            content: String::from("Строка 1\nШаг 1\n"),
        })
        .await?;
    let _ = client
        .execute(&CoreCommand::UpdateTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.clone(),
            content: String::from("Строка 1\nШаг 2\n"),
        })
        .await?;
    let CoreEvent::TextDocumentUpdated {
        snapshot: undone, ..
    } = client
        .execute(&CoreCommand::UndoTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.clone(),
        })
        .await?
    else {
        return Err("expected TextDocumentUpdated after undo".into());
    };
    assert_eq!(undone.content, "Строка 1\nШаг 1\n");

    let CoreEvent::TextDocumentUpdated {
        snapshot: redone, ..
    } = client
        .execute(&CoreCommand::RedoTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.clone(),
        })
        .await?
    else {
        return Err("expected TextDocumentUpdated after redo".into());
    };
    assert_eq!(redone.content, "Строка 1\nШаг 2\n");

    let CoreEvent::TextDocumentSaved { report, .. } = client
        .execute(&CoreCommand::SaveTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.clone(),
            mode: TextDocumentSaveMode::StrictRevision,
        })
        .await?
    else {
        return Err("expected TextDocumentSaved over HTTPS".into());
    };
    assert_eq!(report.line_ending, LineEndingStyle::Crlf);
    assert!(report.has_utf8_bom);

    let mut expected_saved = Vec::from(UTF8_BOM);
    expected_saved.extend_from_slice("Строка 1\r\nШаг 2\r\n".as_bytes());
    assert_eq!(fs::read(&note_path)?, expected_saved);

    verify_https_text_conflict_and_guards(&client, &session_id, &document_id, &note_path).await?;
    let _ = server.disable().await;
    Ok(())
}
