#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder, SamplingFactor};
use png::{BitDepth, ColorType as PngColorType, Compression, Encoder as PngEncoder};
use rustls::version::TLS13;
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::{CertificateDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use zeex_core::{
    ClientKind, ClipboardMode, ConflictOperation, ConflictPolicy, ConflictResolution, CoreCommand,
    CoreEvent, FsChangeKind, ImageFormat, JpegRotationMode, PreviewRequest, RotationDirection,
    SessionEvent, SessionId, TransferEntryOutcome, TransportSecurityMode, ZeexError,
};
use zeex_server::api::ApiEnvelope;
use zeex_server::auth::{IssuedPcSession, PcAuthManager, QrClaimOutcome, QrPairingPayload};
use zeex_server::server::{ApiErrorResponse, MAX_INFLIGHT_RESPONSE_BYTES, PcAccessServer};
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

    async fn execute_api_error(
        &self,
        command: &CoreCommand,
        expected_status: u16,
    ) -> Result<ApiErrorResponse, Box<dyn Error>> {
        let (status, body) = post_command_https(
            self.addr,
            Arc::clone(&self.client_config),
            Some(&self.bearer_token),
            command,
        )
        .await?;
        assert_eq!(status, expected_status);
        let envelope: ApiEnvelope<ApiErrorResponse> = serde_json::from_str(&body)?;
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
        session_id: issued.summary.session_id,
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
    let session_id = client.session_id.clone();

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

fn encode_server_test_jpeg(width: u16, height: u16) -> Result<Vec<u8>, Box<dyn Error>> {
    let w = usize::from(width);
    let h = usize::from(height);
    let mut pixels = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        for col in 0..w {
            let color = match (row < h / 2, col < w / 2) {
                (true, true) => [220_u8, 25, 25],
                (true, false) => [25_u8, 220, 25],
                (false, true) => [25_u8, 25, 220],
                (false, false) => [225_u8, 215, 35],
            };
            pixels.extend_from_slice(&color);
        }
    }
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new(&mut out, 88);
    encoder.set_sampling_factor(SamplingFactor::F_1_1);
    encoder.encode(&pixels, width, height, JpegColorType::Rgb)?;
    Ok(out)
}

fn encode_server_test_png(width: u32, height: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let pixel_width = usize::try_from(width)?;
    let pixel_height = usize::try_from(height)?;
    let mut pixels = Vec::with_capacity(pixel_width * pixel_height * 4);
    for row in 0..pixel_height {
        for col in 0..pixel_width {
            let red = u8::try_from((col * 7 + row * 11) % 256)?;
            let green = u8::try_from((row * 5 + col * 13 + 17) % 256)?;
            let blue = u8::try_from((col * 9 + row * 3 + 41) % 256)?;
            pixels.extend_from_slice(&[red, green, blue, 255]);
        }
    }
    let mut out = Vec::new();
    {
        let mut encoder = PngEncoder::new(&mut out, width, height);
        encoder.set_color(PngColorType::Rgba);
        encoder.set_depth(BitDepth::Eight);
        encoder.set_compression(Compression::Fast);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&pixels)?;
    }
    Ok(out)
}

async fn verify_https_image_errors_and_png_rotation(
    client: &LiveCommandClient,
    pc_session: SessionId,
) -> TestResult {
    let CoreEvent::ImageRotated {
        report: png_report, ..
    } = client
        .execute(&CoreCommand::RotateImage {
            session_id: pc_session.clone(),
            path: String::from("gallery/badge.png"),
            direction: RotationDirection::Left90,
        })
        .await?
    else {
        return Err("expected PNG ImageRotated over HTTPS".into());
    };
    assert_eq!(png_report.format, ImageFormat::Png);
    assert_eq!((png_report.width, png_report.height), (16, 32));

    let unsupported = client
        .execute_error(
            &CoreCommand::InspectImage {
                session_id: pc_session.clone(),
                path: String::from("gallery/readme.txt"),
            },
            422,
        )
        .await?;
    assert!(matches!(
        unsupported,
        ZeexError::UnsupportedImageFormat { .. }
    ));

    let invalid_data = client
        .execute_error(
            &CoreCommand::LoadImagePreview {
                session_id: pc_session.clone(),
                path: String::from("gallery/corrupt.png"),
                request: PreviewRequest::new(32, 32),
            },
            422,
        )
        .await?;
    assert!(matches!(invalid_data, ZeexError::InvalidImageData { .. }));

    let missing = client
        .execute_error(
            &CoreCommand::InspectImage {
                session_id: pc_session.clone(),
                path: String::from("gallery/missing.jpg"),
            },
            404,
        )
        .await?;
    assert!(matches!(missing, ZeexError::NotFound { .. }));

    let escape = client
        .execute_error(
            &CoreCommand::InspectImage {
                session_id: pc_session,
                path: String::from("../escape.jpg"),
            },
            400,
        )
        .await?;
    assert!(matches!(escape, ZeexError::InvalidPath { .. }));
    Ok(())
}

async fn verify_https_initial_inspect_and_cached_preview(
    client: &LiveCommandClient,
    pc_session: &SessionId,
) -> Result<zeex_core::ImagePreview, Box<dyn Error>> {
    let CoreEvent::ImageInspected { metadata, .. } = client
        .execute(&CoreCommand::InspectImage {
            session_id: pc_session.clone(),
            path: String::from("gallery/shot.jpg"),
        })
        .await?
    else {
        return Err("expected ImageInspected over HTTPS".into());
    };
    assert_eq!(metadata.format, ImageFormat::Jpeg);
    assert_eq!((metadata.display_width, metadata.display_height), (64, 32));

    let CoreEvent::ImagePreviewLoaded {
        preview: first_preview,
        cache_hit: first_hit,
        ..
    } = client
        .execute(&CoreCommand::LoadImagePreview {
            session_id: pc_session.clone(),
            path: String::from("gallery/shot.jpg"),
            request: PreviewRequest::new(32, 32),
        })
        .await?
    else {
        return Err("expected ImagePreviewLoaded over HTTPS".into());
    };
    assert!(!first_hit);
    assert_eq!((first_preview.width, first_preview.height), (32, 16));

    let CoreEvent::ImagePreviewLoaded {
        preview: cached_preview,
        cache_hit: second_hit,
        ..
    } = client
        .execute(&CoreCommand::LoadImagePreview {
            session_id: pc_session.clone(),
            path: String::from("gallery/shot.jpg"),
            request: PreviewRequest::new(32, 32),
        })
        .await?
    else {
        return Err("expected cached ImagePreviewLoaded over HTTPS".into());
    };
    assert!(second_hit);
    assert_eq!(cached_preview, first_preview);
    Ok(first_preview)
}

#[tokio::test]
async fn live_https_commands_endpoint_handles_image_preview_rotation_broadcast_and_errors()
-> TestResult {
    let state_dir = TempTestDir::create("image-state")?;
    let storage_dir = TempTestDir::create("image-storage")?;
    fs::create_dir_all(storage_dir.path().join("gallery"))?;
    fs::write(
        storage_dir.path().join("gallery").join("shot.jpg"),
        encode_server_test_jpeg(64, 32)?,
    )?;
    fs::write(
        storage_dir.path().join("gallery").join("badge.png"),
        encode_server_test_png(32, 16)?,
    )?;
    fs::write(
        storage_dir.path().join("gallery").join("readme.txt"),
        b"plain text",
    )?;
    fs::write(
        storage_dir.path().join("gallery").join("corrupt.png"),
        b"\x89PNG\r\n\x1a\ncorrupt-payload",
    )?;

    let (server, client) = setup_live_server(state_dir.path(), storage_dir.path()).await?;
    let pc_session = client.session_id.clone();
    let android_observer = SessionId::new("android-gallery-observer")?;
    server
        .with_runtime_mut(|rt| {
            rt.sessions_mut()
                .create_session(android_observer.clone(), ClientKind::Android)
        })
        .await?;

    let first_preview =
        verify_https_initial_inspect_and_cached_preview(&client, &pc_session).await?;

    let CoreEvent::ImageRotated { report, .. } = client
        .execute(&CoreCommand::RotateImage {
            session_id: pc_session.clone(),
            path: String::from("gallery/shot.jpg"),
            direction: RotationDirection::Right90,
        })
        .await?
    else {
        return Err("expected ImageRotated over HTTPS".into());
    };
    assert_eq!(
        report.jpeg_rotation_mode,
        Some(JpegRotationMode::LosslessDct)
    );
    assert_eq!((report.width, report.height), (32, 64));
    assert_eq!(report.invalidated_cache_entries, 1);

    let observer_events = server
        .with_runtime_mut(|rt| rt.sessions_mut().drain_events(&android_observer))
        .await?;
    assert!(observer_events.iter().any(|event| matches!(
        event,
        SessionEvent::FsChanged(change)
            if change.kind == FsChangeKind::Modified
                && change.origin_session_id == pc_session
                && change.affected_paths == vec![String::from("gallery/shot.jpg")]
                && change.parent_directories == vec![String::from("gallery")]
    )));

    let CoreEvent::ImagePreviewLoaded {
        preview: after_rotate_preview,
        cache_hit: after_rotate_hit,
        ..
    } = client
        .execute(&CoreCommand::LoadImagePreview {
            session_id: pc_session.clone(),
            path: String::from("gallery/shot.jpg"),
            request: PreviewRequest::new(32, 32),
        })
        .await?
    else {
        return Err("expected refreshed ImagePreviewLoaded after rotation".into());
    };
    assert!(!after_rotate_hit);
    assert_eq!(
        (after_rotate_preview.width, after_rotate_preview.height),
        (16, 32)
    );

    let _ = client
        .execute(&CoreCommand::RotateImage {
            session_id: pc_session.clone(),
            path: String::from("gallery/shot.jpg"),
            direction: RotationDirection::Left90,
        })
        .await?;
    let CoreEvent::ImagePreviewLoaded {
        preview: restored_preview,
        ..
    } = client
        .execute(&CoreCommand::LoadImagePreview {
            session_id: pc_session.clone(),
            path: String::from("gallery/shot.jpg"),
            request: PreviewRequest::new(32, 32),
        })
        .await?
    else {
        return Err("expected restored ImagePreviewLoaded over HTTPS".into());
    };
    assert_eq!(restored_preview.rgba_bytes, first_preview.rgba_bytes);

    verify_https_image_errors_and_png_rotation(&client, pc_session).await?;
    let _ = server.disable().await;
    Ok(())
}

async fn open_slow_preview_reader(
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    bearer_token: &str,
    command: &CoreCommand,
) -> Result<(u16, usize, tokio_rustls::client::TlsStream<TcpStream>), Box<dyn Error>> {
    let body = serde_json::to_string(command)?;
    let host_header = format!("127.0.0.1:{}", addr.port());
    let request = format!(
        "POST /api/commands HTTP/1.1\r\nHost: {host_header}\r\nAuthorization: Bearer {bearer_token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let tcp = TcpStream::connect(addr).await?;
    let connector = TlsConnector::from(client_config);
    let server_name = ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into());
    let mut tls = connector.connect(server_name, tcp).await?;
    tls.write_all(request.as_bytes()).await?;
    tls.flush().await?;

    let mut header_buf = Vec::new();
    let mut byte = [0_u8; 1];
    while !header_buf.ends_with(b"\r\n\r\n") {
        let read = tls.read(&mut byte).await?;
        if read == 0 {
            return Err("unexpected EOF while reading slow-reader response headers".into());
        }
        header_buf.push(byte[0]);
        if header_buf.len() > 16 * 1024 {
            return Err("response headers exceeded 16 KiB".into());
        }
    }
    let head = String::from_utf8(header_buf)?;
    let status_line = head.lines().next().ok_or("missing status line")?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or("missing status code")?
        .parse()?;
    let content_length: usize = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    Ok((status, content_length, tls))
}

#[tokio::test]
async fn live_https_preview_enforces_aggregate_inflight_response_memory_budget() -> TestResult {
    let state_dir = TempTestDir::create("budget-state")?;
    let storage_dir = TempTestDir::create("budget-storage")?;
    fs::create_dir_all(storage_dir.path().join("gallery"))?;
    fs::write(
        storage_dir.path().join("gallery").join("large.jpg"),
        encode_server_test_jpeg(4096, 1536)?,
    )?;

    let (server, client) = setup_live_server(state_dir.path(), storage_dir.path()).await?;
    assert_eq!(
        server.max_inflight_response_bytes(),
        MAX_INFLIGHT_RESPONSE_BYTES
    );
    assert_eq!(server.inflight_response_bytes_used(), 0);

    let full_preview_command = CoreCommand::LoadImagePreview {
        session_id: client.session_id.clone(),
        path: String::from("gallery/large.jpg"),
        request: PreviewRequest::new(u32::MAX, u32::MAX),
    };

    let (first_status, content_length, slow_reader) = open_slow_preview_reader(
        client.addr,
        Arc::clone(&client.client_config),
        &client.bearer_token,
        &full_preview_command,
    )
    .await?;
    assert_eq!(first_status, 200);
    assert!(content_length > 32 * 1024 * 1024);
    assert!(server.inflight_response_bytes_used() >= 32 * 1024 * 1024);
    assert!(server.inflight_response_bytes_used() <= MAX_INFLIGHT_RESPONSE_BYTES);

    let mut rejected_tasks = Vec::new();
    for _ in 0..4 {
        let addr = client.addr;
        let tls_cfg = Arc::clone(&client.client_config);
        let token = client.bearer_token.clone();
        let cmd = full_preview_command.clone();
        rejected_tasks.push(tokio::spawn(async move {
            post_command_https(addr, tls_cfg, Some(&token), &cmd)
                .await
                .map_err(|error| error.to_string())
        }));
    }
    for handle in rejected_tasks {
        let (status, body) = handle.await??;
        assert_eq!(status, 503);
        let envelope: ApiEnvelope<ApiErrorResponse> = serde_json::from_str(&body)?;
        assert_eq!(envelope.data.code, "memory_budget_exhausted");
    }

    let inspect_during_stall = client
        .execute(&CoreCommand::InspectImage {
            session_id: client.session_id.clone(),
            path: String::from("gallery/large.jpg"),
        })
        .await?;
    assert!(matches!(
        inspect_during_stall,
        CoreEvent::ImageInspected { .. }
    ));

    drop(slow_reader);
    let mut released = false;
    for _ in 0..40 {
        if server.inflight_response_bytes_used() == 0 {
            released = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(released);

    let CoreEvent::ImagePreviewLoaded { preview, .. } =
        client.execute(&full_preview_command).await?
    else {
        return Err("expected ImagePreviewLoaded after slow reader closed".into());
    };
    assert_eq!((preview.width, preview.height), (4096, 1536));
    assert_eq!(preview.rgba_bytes.len(), 24 * 1024 * 1024);

    let _ = server.disable().await;
    Ok(())
}

#[tokio::test]
async fn live_https_commands_reject_mismatched_session_ownership_with_forbidden() -> TestResult {
    let state_dir = TempTestDir::create("ownership-state")?;
    let storage_dir = TempTestDir::create("ownership-storage")?;
    fs::create_dir_all(storage_dir.path().join("gallery"))?;
    let initial_bytes = encode_server_test_jpeg(64, 32)?;
    fs::write(
        storage_dir.path().join("gallery").join("shot.jpg"),
        &initial_bytes,
    )?;

    let (server, client_a) = setup_live_server(state_dir.path(), storage_dir.path()).await?;
    let android_session = SessionId::new("android-primary")?;
    server
        .with_runtime_mut(|rt| {
            rt.sessions_mut()
                .create_session(android_session.clone(), ClientKind::Android)
        })
        .await?;
    let now = PcAccessServer::now_unix_secs();
    let issued_b = server
        .with_auth_mut(|auth| pair_via_qr(auth, "PC Peer B", TransportSecurityMode::Tls, now))
        .await?;

    let spoofed_inspect = client_a
        .execute_api_error(
            &CoreCommand::InspectImage {
                session_id: android_session.clone(),
                path: String::from("gallery/shot.jpg"),
            },
            403,
        )
        .await?;
    assert_eq!(spoofed_inspect.code, "session_mismatch");

    let spoofed_rotate_android = client_a
        .execute_api_error(
            &CoreCommand::RotateImage {
                session_id: android_session.clone(),
                path: String::from("gallery/shot.jpg"),
                direction: RotationDirection::Right90,
            },
            403,
        )
        .await?;
    assert_eq!(spoofed_rotate_android.code, "session_mismatch");

    let spoofed_rotate_peer = client_a
        .execute_api_error(
            &CoreCommand::RotateImage {
                session_id: issued_b.summary.session_id,
                path: String::from("gallery/shot.jpg"),
                direction: RotationDirection::Left90,
            },
            403,
        )
        .await?;
    assert_eq!(spoofed_rotate_peer.code, "session_mismatch");

    assert_eq!(
        fs::read(storage_dir.path().join("gallery").join("shot.jpg"))?,
        initial_bytes
    );
    let android_events_before = server
        .with_runtime_mut(|rt| rt.sessions_mut().drain_events(&android_session))
        .await?;
    assert_eq!(android_events_before.len(), 0);

    let CoreEvent::ImageRotated { session_id, report } = client_a
        .execute(&CoreCommand::RotateImage {
            session_id: client_a.session_id.clone(),
            path: String::from("gallery/shot.jpg"),
            direction: RotationDirection::Right90,
        })
        .await?
    else {
        return Err("expected ImageRotated for own authenticated session".into());
    };
    assert_eq!(session_id, client_a.session_id);
    assert_eq!((report.width, report.height), (32, 64));

    let android_events_after = server
        .with_runtime_mut(|rt| rt.sessions_mut().drain_events(&android_session))
        .await?;
    assert!(android_events_after.iter().any(|event| matches!(
        event,
        SessionEvent::FsChanged(change)
            if change.kind == FsChangeKind::Modified
                && change.origin_session_id == client_a.session_id
    )));

    let _ = server.disable().await;
    Ok(())
}

async fn assert_missing_image_requests_do_not_leak_sessions(
    server: &PcAccessServer,
    client: &LiveCommandClient,
) -> TestResult {
    for missing in [
        "gallery/miss-1.jpg",
        "gallery/miss-2.png",
        "gallery/miss-3.jpg",
    ] {
        let missing_err = client
            .execute_error(
                &CoreCommand::InspectImage {
                    session_id: client.session_id.clone(),
                    path: String::from(missing),
                },
                404,
            )
            .await?;
        assert!(matches!(missing_err, ZeexError::NotFound { .. }));
    }

    for invented in ["invented-1", "invented-2", "invented-3"] {
        let mismatch = client
            .execute_api_error(
                &CoreCommand::InspectImage {
                    session_id: SessionId::new(invented)?,
                    path: String::from("gallery/miss-1.jpg"),
                },
                403,
            )
            .await?;
        assert_eq!(mismatch.code, "session_mismatch");
    }

    let direct_missing = server
        .with_runtime_mut(|rt| {
            rt.execute(CoreCommand::LoadImagePreview {
                session_id: SessionId::new("direct-invented")?,
                path: String::from("gallery/miss-1.jpg"),
                request: PreviewRequest::new(64, 64),
            })
        })
        .await;
    assert!(matches!(direct_missing, Err(ZeexError::NotFound { .. })));
    Ok(())
}

#[tokio::test]
async fn live_https_session_lifecycle_prevents_missing_file_leaks_and_tears_down_on_revoke_and_disable()
-> TestResult {
    let state_dir = TempTestDir::create("lifecycle-state")?;
    let storage_dir = TempTestDir::create("lifecycle-storage")?;
    fs::create_dir_all(storage_dir.path().join("gallery"))?;

    let (server, client_one) = setup_live_server(state_dir.path(), storage_dir.path()).await?;
    let android_session = SessionId::new("android-primary")?;
    server
        .with_runtime_mut(|rt| {
            rt.sessions_mut()
                .create_session(android_session.clone(), ClientKind::Android)
        })
        .await?;

    assert_eq!(
        server
            .with_runtime(|rt| rt.sessions().list_session_ids().len())
            .await,
        2
    );

    assert_missing_image_requests_do_not_leak_sessions(&server, &client_one).await?;
    assert_eq!(
        server
            .with_runtime(|rt| rt.sessions().list_session_ids().len())
            .await,
        2
    );

    let now = PcAccessServer::now_unix_secs();
    let issued_two = server
        .with_auth_mut(|auth| pair_via_qr(auth, "PC Tab 2", TransportSecurityMode::Tls, now))
        .await?;
    let issued_three = server
        .with_auth_mut(|auth| pair_via_qr(auth, "PC Tab 3", TransportSecurityMode::Tls, now))
        .await?;
    assert_eq!(
        server
            .with_runtime(|rt| rt.sessions().list_session_ids().len())
            .await,
        4
    );

    assert!(server.revoke_session(&client_one.session_id).await);
    assert_eq!(
        server
            .with_runtime(|rt| rt.sessions().list_session_ids().len())
            .await,
        3
    );
    let (revoked_status, _) = post_command_https(
        client_one.addr,
        Arc::clone(&client_one.client_config),
        Some(&client_one.bearer_token),
        &CoreCommand::InspectImage {
            session_id: client_one.session_id.clone(),
            path: String::from("gallery/miss-1.jpg"),
        },
    )
    .await?;
    assert_eq!(revoked_status, 401);

    let revoked_via_auth_mut = server
        .with_auth_mut(|auth| auth.revoke_session(&issued_two.summary.session_id))
        .await;
    assert!(revoked_via_auth_mut);
    assert_eq!(
        server
            .with_runtime(|rt| rt.sessions().list_session_ids().len())
            .await,
        2
    );

    let _ = server.disable().await;
    let remaining_sessions = server
        .with_runtime(|rt| rt.sessions().list_session_ids())
        .await;
    assert_eq!(remaining_sessions, vec![android_session]);
    assert!(
        server
            .authenticate_bearer(&issued_three.bearer_token, PcAccessServer::now_unix_secs())
            .await
            .is_err()
    );
    Ok(())
}
