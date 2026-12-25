#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder, SamplingFactor};
use png::{BitDepth, ColorType as PngColorType, Compression, Encoder as PngEncoder};
use rustls::version::TLS13;
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::{CertificateDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use zeex_core::{
    ClientKind, ClipboardMode, ConflictActualState, ConflictOperation, ConflictPolicy,
    ConflictResolution, CoreCommand, CoreEvent, DEFAULT_MAX_EDITABLE_TEXT_BYTES, FsChangeKind,
    ImageFormat, JpegRotationMode, LineEndingStyle, OpenedTextDocument, PcAccessTransportSettings,
    PreviewRequest, RotationDirection, SessionEvent, SessionId, TextDocumentSaveMode,
    TransferEntryOutcome, TransportSecurityMode, UTF8_BOM, ZeexError,
};
use zeex_server::api::ApiEnvelope;
use zeex_server::auth::{
    IssuedPcSession, PairingChallengeKind, PairingClaimOutcome, PcAuthManager,
};
use zeex_server::server::{
    ApiErrorResponse, MAX_COMMANDS_BODY_BYTES, MAX_INFLIGHT_RESPONSE_BYTES, PcAccessServer,
    WS_BINDING_HEADER_NAME, WsServerMessage,
};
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
    let cert = (mode == TransportSecurityMode::Tls).then_some([0x5a_u8; 32]);
    let cert_hex = cert.as_ref().map(zeex_protocol::format_cert_sha256_hex);
    let challenge = auth.create_pairing_challenge(
        "127.0.0.1",
        PairingChallengeKind::Qr,
        label,
        mode,
        None,
        cert,
        now_unix_secs,
    )?;
    let nonce = challenge
        .verification_nonce
        .as_deref()
        .ok_or("missing QR verification nonce")?;
    auth.approve_pairing_challenge(
        &challenge.challenge_id,
        Some(nonce),
        cert_hex.as_deref(),
        None,
        cert,
        now_unix_secs,
    )?;
    match auth.claim_pairing_challenge(
        "127.0.0.1",
        &challenge.challenge_id,
        &challenge.claim_secret,
        now_unix_secs,
    )? {
        PairingClaimOutcome::Approved(issued) => Ok(issued),
        other => Err(format!("expected approved QR claim, got {other:?}").into()),
    }
}

async fn read_ws_text_frame(
    stream: &mut TlsStream<TcpStream>,
    buffer: &mut Vec<u8>,
) -> Result<String, Box<dyn Error>> {
    async fn read_exact_buf(
        stream: &mut TlsStream<TcpStream>,
        buffer: &mut Vec<u8>,
        count: usize,
    ) -> Result<Vec<u8>, Box<dyn Error>> {
        let mut chunk = [0_u8; 1024];
        while buffer.len() < count {
            let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut chunk))
                .await
                .map_err(|_| "timed out reading WS frame")??;
            if n == 0 {
                return Err("WS stream closed before initial session_bound frame".into());
            }
            buffer.extend_from_slice(chunk.get(..n).ok_or("invalid WS read slice")?);
        }
        let rest = buffer.split_off(count);
        Ok(std::mem::replace(buffer, rest))
    }

    let header = read_exact_buf(stream, buffer, 2).await?;
    let first = header.first().copied().unwrap_or(0);
    let second = header.get(1).copied().unwrap_or(0);
    let opcode = first & 0x0f;
    if opcode != 0x1 {
        return Err(format!("expected WS text frame, got opcode {opcode}").into());
    }
    let length_code = second & 0x7f;
    let payload_len: usize = match length_code {
        0..=125 => usize::from(length_code),
        126 => {
            let ext = read_exact_buf(stream, buffer, 2).await?;
            usize::from(u16::from_be_bytes([
                ext.first().copied().unwrap_or(0),
                ext.get(1).copied().unwrap_or(0),
            ]))
        }
        _ => {
            let ext = read_exact_buf(stream, buffer, 8).await?;
            let mut bytes = [0_u8; 8];
            bytes.copy_from_slice(&ext);
            usize::try_from(u64::from_be_bytes(bytes))?
        }
    };
    let payload = read_exact_buf(stream, buffer, payload_len).await?;
    Ok(String::from_utf8(payload)?)
}

async fn connect_ws_and_bind(
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    bearer_token: &str,
) -> Result<(TlsStream<TcpStream>, String), Box<dyn Error>> {
    let host_header = format!("127.0.0.1:{}", addr.port());
    let request = format!(
        "GET /api/ws HTTP/1.1\r\nHost: {host_header}\r\nOrigin: https://{host_header}\r\nAuthorization: Bearer {bearer_token}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    let tcp = TcpStream::connect(addr).await?;
    let connector = TlsConnector::from(client_config);
    let server_name = ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into());
    let mut tls = connector.connect(server_name, tcp).await?;
    tls.write_all(request.as_bytes()).await?;
    tls.flush().await?;

    let mut raw = Vec::new();
    let mut chunk = [0_u8; 1024];
    let header_end = loop {
        let n = tokio::time::timeout(Duration::from_secs(2), tls.read(&mut chunk))
            .await
            .map_err(|_| "timed out reading WS upgrade response")??;
        if n == 0 {
            return Err("WS connection closed during upgrade".into());
        }
        raw.extend_from_slice(chunk.get(..n).ok_or("invalid WS handshake read slice")?);
        if let Some(pos) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8(raw.get(..header_end).ok_or("invalid head slice")?.to_vec())?;
    let status: u16 = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .ok_or("missing WS status code")?
        .parse()?;
    assert_eq!(status, 101);
    let mut leftover = raw.get(header_end..).unwrap_or(&[]).to_vec();
    let bound_text = read_ws_text_frame(&mut tls, &mut leftover).await?;
    let WsServerMessage::SessionBound {
        ws_binding_token, ..
    } = serde_json::from_str::<WsServerMessage>(&bound_text)?
    else {
        return Err(format!("expected session_bound frame, got {bound_text}").into());
    };
    Ok((tls, ws_binding_token))
}

async fn post_raw_command_https(
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    bearer_token: Option<&str>,
    ws_binding_token: Option<&str>,
    raw_body: &[u8],
) -> Result<(u16, String), Box<dyn Error>> {
    let host_header = format!("127.0.0.1:{}", addr.port());
    let auth_header = bearer_token.map_or_else(String::new, |token| {
        format!("Authorization: Bearer {token}\r\n")
    });
    let binding_header = ws_binding_token.map_or_else(String::new, |binding| {
        format!("{WS_BINDING_HEADER_NAME}: {binding}\r\n")
    });
    let head_prefix = format!(
        "POST /api/commands HTTP/1.1\r\nHost: {host_header}\r\n{auth_header}{binding_header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        raw_body.len()
    );

    let tcp = TcpStream::connect(addr).await?;
    let connector = TlsConnector::from(client_config);
    let server_name = ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into());
    let mut tls = connector.connect(server_name, tcp).await?;
    tls.write_all(head_prefix.as_bytes()).await?;
    tls.write_all(raw_body).await?;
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

async fn post_command_https(
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    bearer_token: Option<&str>,
    ws_binding_token: Option<&str>,
    command: &CoreCommand,
) -> Result<(u16, String), Box<dyn Error>> {
    let body = serde_json::to_vec(command)?;
    post_raw_command_https(addr, client_config, bearer_token, ws_binding_token, &body).await
}

struct LiveCommandClient {
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    session_id: SessionId,
    bearer_token: String,
    ws_binding_token: String,
    _ws_stream: TlsStream<TcpStream>,
}

impl LiveCommandClient {
    async fn execute(&self, command: &CoreCommand) -> Result<CoreEvent, Box<dyn Error>> {
        let (status, body) = post_command_https(
            self.addr,
            Arc::clone(&self.client_config),
            Some(&self.bearer_token),
            Some(&self.ws_binding_token),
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
            Some(&self.ws_binding_token),
            command,
        )
        .await?;
        assert_eq!(status, expected_status);
        let envelope: ApiEnvelope<ZeexError> = serde_json::from_str(&body)?;
        Ok(envelope.data)
    }
}

async fn create_bound_tls_client(
    server: &PcAccessServer,
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    label: &str,
) -> Result<LiveCommandClient, Box<dyn Error>> {
    let now = PcAccessServer::now_unix_secs();
    let issued = server
        .with_auth_mut(|auth| pair_via_qr(auth, label, TransportSecurityMode::Tls, now))
        .await?;
    let (ws_stream, ws_binding_token) =
        connect_ws_and_bind(addr, Arc::clone(&client_config), &issued.bearer_token).await?;
    Ok(LiveCommandClient {
        addr,
        client_config,
        session_id: issued.summary.session_id,
        bearer_token: issued.bearer_token,
        ws_binding_token,
        _ws_stream: ws_stream,
    })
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
    let client = create_bound_tls_client(&server, addr, client_config, "PC Agent").await?;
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
        None,
        &CoreCommand::ListTrash {
            session_id: session_id.clone(),
        },
    )
    .await?;
    assert_eq!(unauth_status, 401);

    let (missing_binding_status, _) = post_command_https(
        client.addr,
        Arc::clone(&client.client_config),
        Some(&client.bearer_token),
        None,
        &CoreCommand::ListTrash {
            session_id: session_id.clone(),
        },
    )
    .await?;
    assert_eq!(missing_binding_status, 403);

    let (wrong_binding_status, _) = post_command_https(
        client.addr,
        Arc::clone(&client.client_config),
        Some(&client.bearer_token),
        Some("zx_wsb_forged_binding"),
        &CoreCommand::ListTrash {
            session_id: session_id.clone(),
        },
    )
    .await?;
    assert_eq!(wrong_binding_status, 403);

    let other = SessionId::new("pc-spoofed-other-client")?;
    for command in [
        CoreCommand::ListTrash {
            session_id: other.clone(),
        },
        CoreCommand::Session {
            session_id: other.clone(),
            action: zeex_core::SessionAction::GetSnapshot,
        },
        CoreCommand::DrainSessionEvents { session_id: other },
    ] {
        let (spoofed_status, _) = post_command_https(
            client.addr,
            Arc::clone(&client.client_config),
            Some(&client.bearer_token),
            Some(&client.ws_binding_token),
            &command,
        )
        .await?;
        assert_eq!(spoofed_status, 403);
    }
    let CoreEvent::SessionState { snapshot } = client
        .execute(&CoreCommand::Session {
            session_id: session_id.clone(),
            action: zeex_core::SessionAction::GetSnapshot,
        })
        .await?
    else {
        return Err("expected PC session state".into());
    };
    assert_eq!(snapshot.client_kind, ClientKind::PcNative);
    assert_eq!(&snapshot.session_id, session_id);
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

    let wrong_session = SessionId::new("other-pc-client")?;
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
    let session_id = client.session_id.clone();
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

async fn open_slow_preview_reader(
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    bearer_token: &str,
    ws_binding_token: &str,
    command: &CoreCommand,
) -> Result<(u16, usize, TlsStream<TcpStream>), Box<dyn Error>> {
    let body = serde_json::to_string(command)?;
    let host_header = format!("127.0.0.1:{}", addr.port());
    let request = format!(
        "POST /api/commands HTTP/1.1\r\nHost: {host_header}\r\nAuthorization: Bearer {bearer_token}\r\n{WS_BINDING_HEADER_NAME}: {ws_binding_token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
        &client.ws_binding_token,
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
        let ws_binding = client.ws_binding_token.clone();
        let cmd = full_preview_command.clone();
        rejected_tasks.push(tokio::spawn(async move {
            post_command_https(addr, tls_cfg, Some(&token), Some(&ws_binding), &cmd)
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
        tokio::time::sleep(Duration::from_millis(50)).await;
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
async fn live_https_commands_accepts_full_two_mib_text_edit_and_rejects_oversized_body()
-> TestResult {
    let state_dir = TempTestDir::create("two-mib-state")?;
    let storage_dir = TempTestDir::create("two-mib-storage")?;
    let note_path = storage_dir.path().join("large-edit.txt");
    fs::write(&note_path, b"seed\n")?;

    let (server, client) = setup_live_server(state_dir.path(), storage_dir.path()).await?;
    let session_id = client.session_id.clone();

    let CoreEvent::TextDocumentOpened {
        outcome: OpenedTextDocument::Editable { document_id, .. },
        ..
    } = client
        .execute(&CoreCommand::OpenTextDocument {
            session_id: session_id.clone(),
            path: String::from("large-edit.txt"),
            max_editable_bytes: None,
            window_bytes: None,
        })
        .await?
    else {
        return Err("expected Editable TextDocumentOpened for large-edit.txt".into());
    };

    let line = "quoted \"line\" payload 0123456789abcdef\n";
    let mut full_two_mib = String::with_capacity(DEFAULT_MAX_EDITABLE_TEXT_BYTES);
    while full_two_mib.len().saturating_add(line.len()) <= DEFAULT_MAX_EDITABLE_TEXT_BYTES {
        full_two_mib.push_str(line);
    }
    while full_two_mib.len() < DEFAULT_MAX_EDITABLE_TEXT_BYTES {
        full_two_mib.push('z');
    }
    assert_eq!(full_two_mib.len(), DEFAULT_MAX_EDITABLE_TEXT_BYTES);

    let CoreEvent::TextDocumentUpdated { snapshot, .. } = client
        .execute(&CoreCommand::UpdateTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.clone(),
            content: full_two_mib.clone(),
        })
        .await?
    else {
        return Err("expected TextDocumentUpdated for full 2 MiB edit".into());
    };
    assert_eq!(snapshot.content.len(), DEFAULT_MAX_EDITABLE_TEXT_BYTES);

    let CoreEvent::TextDocumentSaved { report, .. } = client
        .execute(&CoreCommand::SaveTextDocument {
            session_id,
            document_id,
            mode: TextDocumentSaveMode::StrictRevision,
        })
        .await?
    else {
        return Err("expected TextDocumentSaved for full 2 MiB edit".into());
    };
    assert_eq!(
        report.bytes_written,
        u64::try_from(DEFAULT_MAX_EDITABLE_TEXT_BYTES)?
    );
    assert_eq!(fs::read(&note_path)?, full_two_mib.as_bytes());

    let oversized_body = vec![b'a'; MAX_COMMANDS_BODY_BYTES.saturating_add(1024)];
    let (oversized_status, _) = post_raw_command_https(
        client.addr,
        Arc::clone(&client.client_config),
        Some(&client.bearer_token),
        Some(&client.ws_binding_token),
        &oversized_body,
    )
    .await?;
    assert_eq!(oversized_status, 413);

    let _ = server.disable().await;
    Ok(())
}

async fn post_command_plain_http(
    addr: SocketAddr,
    bearer_token: &str,
    ws_binding_token: &str,
    command: &CoreCommand,
) -> Result<(u16, String), Box<dyn Error>> {
    let body = serde_json::to_vec(command)?;
    let host_header = format!("127.0.0.1:{}", addr.port());
    let head_prefix = format!(
        "POST /api/commands HTTP/1.1\r\nHost: {host_header}\r\nAuthorization: Bearer {bearer_token}\r\n{WS_BINDING_HEADER_NAME}: {ws_binding_token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut stream = TcpStream::connect(addr).await?;
    stream.write_all(head_prefix.as_bytes()).await?;
    stream.write_all(&body).await?;
    stream.flush().await?;

    let mut raw_response = Vec::new();
    let _ = stream.read_to_end(&mut raw_response).await?;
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

async fn verify_network_reset_and_disable_purge_open_text_documents(
    server: &PcAccessServer,
    addr: SocketAddr,
) -> TestResult {
    let http_settings = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("127.0.0.1"),
        port: addr.port(),
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    let _ = server.update_settings(http_settings).await?;
    let now = PcAccessServer::now_unix_secs();
    let (http_session, http_ws_binding) = server
        .with_auth_mut(|auth| {
            let issued = pair_via_qr(
                auth,
                "PC HTTP Client",
                TransportSecurityMode::HttpTrustedNetwork,
                now,
            )?;
            let bound = auth.bind_ws_connection(&issued.bearer_token, now)?;
            Ok::<_, Box<dyn Error>>((issued, bound.ws_binding_token))
        })
        .await?;
    let (http_open_status, _) = post_command_plain_http(
        addr,
        &http_session.bearer_token,
        &http_ws_binding,
        &CoreCommand::OpenTextDocument {
            session_id: http_session.summary.session_id.clone(),
            path: String::from("secret.txt"),
            max_editable_bytes: None,
            window_bytes: None,
        },
    )
    .await?;
    assert_eq!(http_open_status, 200);
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::open_text_document_count)
            .await,
        1
    );

    let new_network = NetworkIdentity::new(
        "wifi:cafe",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 99, 10))],
    )?;
    let transition = server.on_network_changed(new_network).await?;
    assert!(transition.revoked_http_sessions);
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::open_text_document_count)
            .await,
        0
    );

    let disable_client = create_bound_tls_client(
        server,
        addr,
        build_tls_client(server.ca_cert_der().await)?,
        "PC TLS Before Disable",
    )
    .await?;
    let _ = disable_client
        .execute(&CoreCommand::OpenTextDocument {
            session_id: disable_client.session_id.clone(),
            path: String::from("secret.txt"),
            max_editable_bytes: None,
            window_bytes: None,
        })
        .await?;
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::open_text_document_count)
            .await,
        1
    );

    let _ = server.disable().await;
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::open_text_document_count)
            .await,
        0
    );
    Ok(())
}

async fn assert_session_b_cannot_hijack_session_a_draft(
    client_b: &LiveCommandClient,
    session_a_id: &SessionId,
    doc_a: &str,
) -> TestResult {
    let spoofed_session = client_b
        .execute_error(
            &CoreCommand::UpdateTextDocument {
                session_id: session_a_id.clone(),
                document_id: doc_a.to_owned(),
                content: String::from("hijacked\n"),
            },
            403,
        )
        .await?;
    assert!(matches!(
        spoofed_session,
        ZeexError::PermissionDenied { .. }
    ));

    let spoofed_doc = client_b
        .execute_error(
            &CoreCommand::UpdateTextDocument {
                session_id: client_b.session_id.clone(),
                document_id: doc_a.to_owned(),
                content: String::from("hijacked-by-doc\n"),
            },
            403,
        )
        .await?;
    assert!(matches!(spoofed_doc, ZeexError::PermissionDenied { .. }));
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
        .execute_error(
            &CoreCommand::InspectImage {
                session_id: android_session.clone(),
                path: String::from("gallery/shot.jpg"),
            },
            403,
        )
        .await?;
    assert!(matches!(
        spoofed_inspect,
        ZeexError::PermissionDenied { .. }
    ));

    let spoofed_rotate_android = client_a
        .execute_error(
            &CoreCommand::RotateImage {
                session_id: android_session.clone(),
                path: String::from("gallery/shot.jpg"),
                direction: RotationDirection::Right90,
            },
            403,
        )
        .await?;
    assert!(matches!(
        spoofed_rotate_android,
        ZeexError::PermissionDenied { .. }
    ));

    let spoofed_rotate_peer = client_a
        .execute_error(
            &CoreCommand::RotateImage {
                session_id: issued_b.summary.session_id,
                path: String::from("gallery/shot.jpg"),
                direction: RotationDirection::Left90,
            },
            403,
        )
        .await?;
    assert!(matches!(
        spoofed_rotate_peer,
        ZeexError::PermissionDenied { .. }
    ));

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
            .execute_error(
                &CoreCommand::InspectImage {
                    session_id: SessionId::new(invented)?,
                    path: String::from("gallery/miss-1.jpg"),
                },
                403,
            )
            .await?;
        assert!(matches!(mismatch, ZeexError::PermissionDenied { .. }));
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
        .with_auth_mut(|auth| pair_via_qr(auth, "PC Client 2", TransportSecurityMode::Tls, now))
        .await?;
    let issued_three = server
        .with_auth_mut(|auth| pair_via_qr(auth, "PC Client 3", TransportSecurityMode::Tls, now))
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
        Some(&client_one.ws_binding_token),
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

#[tokio::test]
async fn live_https_commands_binds_session_id_and_purges_open_text_documents_on_revocation()
-> TestResult {
    let state_dir = TempTestDir::create("session-bind-state")?;
    let storage_dir = TempTestDir::create("session-bind-storage")?;
    fs::write(storage_dir.path().join("secret.txt"), b"draft-seed\n")?;

    let (server, client_a) = setup_live_server(state_dir.path(), storage_dir.path()).await?;
    let client_b = create_bound_tls_client(
        &server,
        client_a.addr,
        Arc::clone(&client_a.client_config),
        "PC Peer B",
    )
    .await?;

    let CoreEvent::TextDocumentOpened {
        outcome: OpenedTextDocument::Editable {
            document_id: doc_a, ..
        },
        ..
    } = client_a
        .execute(&CoreCommand::OpenTextDocument {
            session_id: client_a.session_id.clone(),
            path: String::from("secret.txt"),
            max_editable_bytes: None,
            window_bytes: None,
        })
        .await?
    else {
        return Err("expected Session A to open secret.txt".into());
    };
    let _ = client_a
        .execute(&CoreCommand::UpdateTextDocument {
            session_id: client_a.session_id.clone(),
            document_id: doc_a.clone(),
            content: String::from("session-a-unsaved-secret\n"),
        })
        .await?;
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::open_text_document_count)
            .await,
        1
    );

    assert_session_b_cannot_hijack_session_a_draft(&client_b, &client_a.session_id, &doc_a).await?;

    assert!(server.revoke_session(&client_a.session_id).await);
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::open_text_document_count)
            .await,
        0
    );

    let (revoked_status, _) = post_command_https(
        client_a.addr,
        Arc::clone(&client_a.client_config),
        Some(&client_a.bearer_token),
        Some(&client_a.ws_binding_token),
        &CoreCommand::ListTrash {
            session_id: client_a.session_id.clone(),
        },
    )
    .await?;
    assert_eq!(revoked_status, 401);

    let spoofed_after_revoke = client_b
        .execute_error(
            &CoreCommand::UndoTextDocument {
                session_id: client_a.session_id.clone(),
                document_id: doc_a,
            },
            403,
        )
        .await?;
    assert!(matches!(
        spoofed_after_revoke,
        ZeexError::PermissionDenied { .. }
    ));

    let _ = client_b
        .execute(&CoreCommand::OpenTextDocument {
            session_id: client_b.session_id.clone(),
            path: String::from("secret.txt"),
            max_editable_bytes: None,
            window_bytes: None,
        })
        .await?;
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::open_text_document_count)
            .await,
        1
    );
    let revoked_all = server.revoke_all_sessions().await;
    assert_eq!(revoked_all, vec![client_b.session_id]);
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::open_text_document_count)
            .await,
        0
    );

    verify_network_reset_and_disable_purge_open_text_documents(&server, client_a.addr).await
}
