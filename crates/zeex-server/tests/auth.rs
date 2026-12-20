#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustls::version::TLS13;
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::{CertificateDer, ServerName};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use zeex_core::{
    ClientKind, ClipboardMode, ContractVersion, CoreCommand, CoreEvent, CoreRuntime,
    INTERNAL_TEMP_DIR_NAME, LOCAL_RUNTIME_STATE_FILE_NAME, SessionId, TransportSecurityMode,
    ZeexError,
};
use zeex_server::api::ApiEnvelope;
use zeex_server::auth::{
    AuthConfig, AuthError, DEFAULT_DOWNLOAD_TOKEN_TTL_SECS, DEFAULT_HEARTBEAT_TIMEOUT_SECS,
    DEFAULT_INITIAL_WS_CONNECT_TIMEOUT_SECS, DEFAULT_MAX_PENDING_QR_CHALLENGES,
    DEFAULT_PAIRING_CODE_DIGITS, DEFAULT_PAIRING_CODE_TTL_SECS, DEFAULT_QR_CHALLENGE_TTL_SECS,
    DEFAULT_RATE_LIMIT_MAX_FAILURES, DEFAULT_RATE_LIMIT_WINDOW_SECS, DownloadAuthorization,
    IssuedDownloadToken, IssuedPcSession, PcAuthManager, PcSessionSummary, QrChallengeCreated,
    QrChallengeStatus, QrClaimOutcome, QrPairingPayload, constant_time_eq, sha256_hex,
};
use zeex_server::server::{
    ApiErrorResponse, ClaimQrChallengeRequest, CreateQrChallengeRequest,
    ExchangePairingCodeRequest, IssueDownloadTokenRequest, PcAccessCoordinator, PcAccessServer,
    WS_BINDING_HEADER_NAME, WsServerMessage,
};
use zeex_server::transport::{NetworkIdentity, default_crypto_provider};

type TestResult = Result<(), Box<dyn Error>>;
static AUTH_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn create(label: &str) -> Result<Self, Box<dyn Error>> {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let root = manifest_dir
            .parent()
            .and_then(Path::parent)
            .ok_or("failed to resolve workspace root")?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let seq = AUTH_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = root
            .join("temp")
            .join(format!("zeex-auth-{label}-{}-{nanos}-{seq}", process::id()));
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

struct HttpResponse {
    status: u16,
    headers: String,
    body: String,
}

async fn send_https_request(
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    method: &str,
    path: &str,
    bearer_token: Option<&str>,
    ws_binding_token: Option<&str>,
    json_body: Option<&str>,
) -> Result<HttpResponse, Box<dyn Error>> {
    let host_header = format!("127.0.0.1:{}", addr.port());
    let auth_header = bearer_token.map_or_else(String::new, |token| {
        format!("Authorization: Bearer {token}\r\n")
    });
    let binding_header = ws_binding_token.map_or_else(String::new, |binding| {
        format!("{WS_BINDING_HEADER_NAME}: {binding}\r\n")
    });
    let body_text = json_body.unwrap_or("");
    let content_headers = if json_body.is_some() {
        format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body_text.len()
        )
    } else {
        String::new()
    };
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host_header}\r\nOrigin: https://{host_header}\r\n{auth_header}{binding_header}{content_headers}Connection: close\r\n\r\n{body_text}"
    );
    send_raw_https(addr, client_config, &request).await
}

async fn send_raw_https(
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    request: &str,
) -> Result<HttpResponse, Box<dyn Error>> {
    let tcp = TcpStream::connect(addr).await?;
    let connector = TlsConnector::from(client_config);
    let server_name = ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into());
    let mut tls = connector.connect(server_name, tcp).await?;
    tls.write_all(request.as_bytes()).await?;
    tls.flush().await?;

    let mut raw = Vec::new();
    let _ = tls.read_to_end(&mut raw).await?;
    let text = String::from_utf8(raw)?;
    let (head, resp_body) = text
        .split_once("\r\n\r\n")
        .ok_or("malformed HTTP response")?;
    let status_line = head.lines().next().ok_or("missing HTTP status line")?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or("missing status code")?
        .parse()?;
    Ok(HttpResponse {
        status,
        headers: head.to_owned(),
        body: resp_body.to_owned(),
    })
}

async fn post_json<Req: Serialize, Resp: DeserializeOwned>(
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    path: &str,
    bearer_token: Option<&str>,
    ws_binding_token: Option<&str>,
    payload: &Req,
) -> Result<(u16, String, Option<ApiEnvelope<Resp>>), Box<dyn Error>> {
    let body = serde_json::to_string(payload)?;
    let resp = send_https_request(
        addr,
        client_config,
        "POST",
        path,
        bearer_token,
        ws_binding_token,
        Some(&body),
    )
    .await?;
    let parsed = if resp.status == 200 {
        Some(serde_json::from_str(&resp.body)?)
    } else {
        None
    };
    Ok((resp.status, resp.headers, parsed))
}

#[derive(Debug, PartialEq, Eq)]
enum WsFrame {
    Text(String),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<(u16, String)>),
}

struct LiveWsClient {
    stream: TlsStream<TcpStream>,
    buffer: Vec<u8>,
}

enum WsConnectOutcome {
    Connected(Box<LiveWsClient>),
    Rejected { status: u16, body: String },
}

async fn connect_wss(
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    path: &str,
    bearer_token: Option<&str>,
) -> Result<WsConnectOutcome, Box<dyn Error>> {
    let host_header = format!("127.0.0.1:{}", addr.port());
    let auth_header = bearer_token.map_or_else(String::new, |token| {
        format!("Authorization: Bearer {token}\r\n")
    });
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host_header}\r\nOrigin: https://{host_header}\r\n{auth_header}Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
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
        let read_count = tls.read(&mut chunk).await?;
        if read_count == 0 {
            return Err("connection closed before WebSocket handshake response".into());
        }
        raw.extend_from_slice(chunk.get(..read_count).ok_or("invalid read slice")?);
        if let Some(pos) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos + 4;
        }
    };

    let head = String::from_utf8(
        raw.get(..header_end)
            .ok_or("invalid header slice")?
            .to_vec(),
    )?;
    let status_line = head
        .lines()
        .next()
        .ok_or("missing WS response status line")?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or("missing WS status code")?
        .parse()?;
    let leftover = raw.get(header_end..).unwrap_or(&[]).to_vec();

    if status == 101 {
        Ok(WsConnectOutcome::Connected(Box::new(LiveWsClient {
            stream: tls,
            buffer: leftover,
        })))
    } else {
        let mut body_bytes = leftover;
        let _ = tokio::time::timeout(Duration::from_millis(250), tls.read_to_end(&mut body_bytes))
            .await;
        let body = String::from_utf8_lossy(&body_bytes).into_owned();
        Ok(WsConnectOutcome::Rejected { status, body })
    }
}

struct WsBoundHandshake {
    session_id: SessionId,
    connection_id: zeex_server::auth::WsConnectionId,
    ws_binding_token: String,
    heartbeat_timeout_secs: u64,
}

impl LiveWsClient {
    async fn read_session_bound(
        &mut self,
        timeout: Duration,
    ) -> Result<WsBoundHandshake, Box<dyn Error>> {
        let Some(WsFrame::Text(text)) = self.read_frame(timeout).await? else {
            return Err("expected initial session_bound text frame".into());
        };
        let message: WsServerMessage = serde_json::from_str(&text)?;
        let debug_repr = format!("{message:?}");
        let WsServerMessage::SessionBound {
            session_id,
            connection_id,
            ws_binding_token,
            heartbeat_timeout_secs,
        } = message
        else {
            return Err(format!("expected WsServerMessage::SessionBound, got {text}").into());
        };
        assert_ne!(ws_binding_token, "");
        assert!(!debug_repr.contains(&ws_binding_token));
        Ok(WsBoundHandshake {
            session_id,
            connection_id,
            ws_binding_token,
            heartbeat_timeout_secs,
        })
    }

    async fn send_masked_frame(
        &mut self,
        opcode: u8,
        payload: &[u8],
    ) -> Result<(), Box<dyn Error>> {
        let mask: [u8; 4] = [0x12, 0x34, 0x56, 0x78];
        let mut frame = Vec::with_capacity(14 + payload.len());
        frame.push(0x80 | (opcode & 0x0f));
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | u8::try_from(len)?);
        } else if let Ok(len16) = u16::try_from(len) {
            frame.push(0x80 | 0x7e);
            frame.extend_from_slice(&len16.to_be_bytes());
        } else {
            frame.push(0x80 | 0x7f);
            frame.extend_from_slice(&u64::try_from(len)?.to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (index, &byte) in payload.iter().enumerate() {
            let mask_byte = mask.get(index % 4).copied().unwrap_or(0);
            frame.push(byte ^ mask_byte);
        }
        self.stream.write_all(&frame).await?;
        self.stream.flush().await?;
        Ok(())
    }

    async fn send_text(&mut self, text: &str) -> Result<(), Box<dyn Error>> {
        self.send_masked_frame(0x1, text.as_bytes()).await
    }

    async fn send_close(&mut self) -> Result<(), Box<dyn Error>> {
        self.send_masked_frame(0x8, &1000_u16.to_be_bytes()).await
    }

    async fn read_exact_buffered(
        &mut self,
        count: usize,
    ) -> Result<Option<Vec<u8>>, Box<dyn Error>> {
        let mut chunk = [0_u8; 1024];
        while self.buffer.len() < count {
            let n = self.stream.read(&mut chunk).await?;
            if n == 0 {
                return Ok(None);
            }
            self.buffer
                .extend_from_slice(chunk.get(..n).ok_or("invalid read slice")?);
        }
        let rest = self.buffer.split_off(count);
        let taken = std::mem::replace(&mut self.buffer, rest);
        Ok(Some(taken))
    }

    async fn read_frame(&mut self, timeout: Duration) -> Result<Option<WsFrame>, Box<dyn Error>> {
        let result = tokio::time::timeout(timeout, self.read_frame_inner()).await;
        match result {
            Ok(inner) => inner,
            Err(_) => Err("timed out waiting for WebSocket frame".into()),
        }
    }

    async fn read_frame_inner(&mut self) -> Result<Option<WsFrame>, Box<dyn Error>> {
        let Some(header) = self.read_exact_buffered(2).await? else {
            return Ok(None);
        };
        let first = header.first().copied().unwrap_or(0);
        let second = header.get(1).copied().unwrap_or(0);
        let opcode = first & 0x0f;
        let masked = (second & 0x80) != 0;
        let length_code = second & 0x7f;

        let payload_len: usize = match length_code {
            0..=125 => usize::from(length_code),
            126 => {
                let Some(ext) = self.read_exact_buffered(2).await? else {
                    return Ok(None);
                };
                let b0 = ext.first().copied().unwrap_or(0);
                let b1 = ext.get(1).copied().unwrap_or(0);
                usize::from(u16::from_be_bytes([b0, b1]))
            }
            _ => {
                let Some(ext) = self.read_exact_buffered(8).await? else {
                    return Ok(None);
                };
                let mut bytes = [0_u8; 8];
                bytes.copy_from_slice(&ext);
                usize::try_from(u64::from_be_bytes(bytes))?
            }
        };

        let mask_key = if masked {
            let Some(key_vec) = self.read_exact_buffered(4).await? else {
                return Ok(None);
            };
            let mut key = [0_u8; 4];
            key.copy_from_slice(&key_vec);
            Some(key)
        } else {
            None
        };

        let Some(mut payload) = self.read_exact_buffered(payload_len).await? else {
            return Ok(None);
        };
        if let Some(key) = mask_key {
            for (index, byte) in payload.iter_mut().enumerate() {
                let k = key.get(index % 4).copied().unwrap_or(0);
                *byte ^= k;
            }
        }

        let frame = match opcode {
            0x1 => WsFrame::Text(String::from_utf8(payload)?),
            0x8 => {
                if payload.len() >= 2 {
                    let b0 = payload.first().copied().unwrap_or(0);
                    let b1 = payload.get(1).copied().unwrap_or(0);
                    let code = u16::from_be_bytes([b0, b1]);
                    let reason =
                        String::from_utf8_lossy(payload.get(2..).unwrap_or(&[])).into_owned();
                    WsFrame::Close(Some((code, reason)))
                } else {
                    WsFrame::Close(None)
                }
            }
            0x9 => WsFrame::Ping(payload),
            0xA => WsFrame::Pong(payload),
            _ => WsFrame::Text(String::new()),
        };
        Ok(Some(frame))
    }
}

async fn wait_for_ws_close_frame(
    ws: &mut LiveWsClient,
    timeout: Duration,
) -> Result<Option<(u16, String)>, Box<dyn Error>> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("timed out waiting for server WebSocket close".into());
        }
        match ws.read_frame(remaining).await? {
            Some(WsFrame::Close(info)) => return Ok(info),
            None => return Ok(None),
            Some(WsFrame::Ping(_) | WsFrame::Pong(_) | WsFrame::Text(_)) => {}
        }
    }
}

async fn wait_until_session_removed(server: &PcAccessServer, session_id: &SessionId) -> TestResult {
    for _ in 0..100 {
        let auth_gone = server
            .with_auth(|auth| !auth.has_session_id(session_id))
            .await;
        let runtime_gone = server
            .with_runtime(|runtime| runtime.sessions().session_snapshot(session_id).is_err())
            .await;
        if auth_gone && runtime_gone {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Err(format!("session {session_id} was not cleaned up within timeout").into())
}

fn pair_via_qr(
    manager: &mut PcAuthManager,
    label: &str,
    mode: TransportSecurityMode,
    now_unix_secs: u64,
) -> Result<IssuedPcSession, Box<dyn Error>> {
    let created = manager.create_qr_challenge(label, mode, now_unix_secs)?;
    let parsed = QrPairingPayload::parse(&created.qr_payload)?;
    manager.approve_qr_challenge(
        &parsed.challenge_id,
        &parsed.verification_nonce,
        now_unix_secs,
    )?;
    match manager.claim_qr_challenge(&created.challenge_id, &created.claim_secret, now_unix_secs)? {
        QrClaimOutcome::Approved(session) => Ok(session),
        other => Err(format!("expected approved QR claim, got {other:?}").into()),
    }
}

fn alternate_code(code: &str, primary: &str, fallback: &str) -> &'static str {
    if code == primary {
        if primary == "00000000" {
            "99999999"
        } else if primary == "11111111" {
            "22222222"
        } else {
            "44444444"
        }
    } else if fallback == "00000000" {
        "00000000"
    } else if fallback == "11111111" {
        "11111111"
    } else {
        "33333333"
    }
}

fn assert_single_client_rate_limit(manager: &mut PcAuthManager, start: u64) -> TestResult {
    let active_code = manager.generate_pairing_code(start)?;
    let wrong_code = alternate_code(&active_code.code, "00000000", "00000000");
    for attempt in 0..DEFAULT_RATE_LIMIT_MAX_FAILURES {
        let attempt_time = start + u64::try_from(attempt)? * 10;
        assert_eq!(
            manager.exchange_pairing_code(
                "192.168.1.99",
                wrong_code,
                "Brute Force Client",
                TransportSecurityMode::Tls,
                attempt_time,
            ),
            Err(AuthError::InvalidPairingCode)
        );
    }

    assert_eq!(
        manager.exchange_pairing_code(
            "192.168.1.99",
            &active_code.code,
            "Legit Client During Lockout",
            TransportSecurityMode::Tls,
            start + 50,
        ),
        Err(AuthError::RateLimited {
            retry_after_secs: DEFAULT_RATE_LIMIT_WINDOW_SECS - 50
        })
    );

    let unlocked_time = start + DEFAULT_RATE_LIMIT_WINDOW_SECS;
    let fresh_code = manager.generate_pairing_code(unlocked_time)?;
    let unlocked_session = manager.exchange_pairing_code(
        "192.168.1.99",
        &fresh_code.code,
        "Unlocked Client",
        TransportSecurityMode::Tls,
        unlocked_time,
    )?;
    assert_eq!(unlocked_session.summary.client_label, "Unlocked Client");
    Ok(())
}

fn assert_global_and_split_rate_limits(manager: &mut PcAuthManager, start: u64) -> TestResult {
    let global_code = manager.generate_pairing_code(start)?;
    let wrong_global_code = alternate_code(&global_code.code, "11111111", "11111111");
    for index in 0..DEFAULT_RATE_LIMIT_MAX_FAILURES {
        let client_ip = format!("10.0.0.{}", index + 1);
        assert_eq!(
            manager.exchange_pairing_code(
                &client_ip,
                wrong_global_code,
                "Distributed Probe",
                TransportSecurityMode::Tls,
                start + u64::try_from(index)?,
            ),
            Err(AuthError::InvalidPairingCode)
        );
    }
    assert_eq!(
        manager.exchange_pairing_code(
            "10.0.0.99",
            &global_code.code,
            "New IP During Global Lockout",
            TransportSecurityMode::Tls,
            start + 10,
        ),
        Err(AuthError::RateLimited {
            retry_after_secs: DEFAULT_RATE_LIMIT_WINDOW_SECS - 10
        })
    );

    let custom_config = AuthConfig {
        rate_limit_max_failures: 2,
        rate_limit_global_max_failures: 4,
        ..AuthConfig::secure_default()
    };
    let mut split_manager = PcAuthManager::with_config(custom_config)?;
    let split_code = split_manager.generate_pairing_code(1_000)?;
    let wrong_split = alternate_code(&split_code.code, "33333333", "33333333");
    for offset in 1..=2 {
        assert_eq!(
            split_manager.exchange_pairing_code(
                "client-a",
                wrong_split,
                "A",
                TransportSecurityMode::Tls,
                1_000 + offset,
            ),
            Err(AuthError::InvalidPairingCode)
        );
    }
    assert!(matches!(
        split_manager.exchange_pairing_code(
            "client-a",
            &split_code.code,
            "A",
            TransportSecurityMode::Tls,
            1_003,
        ),
        Err(AuthError::RateLimited { .. })
    ));
    let client_b_session = split_manager.exchange_pairing_code(
        "client-b",
        &split_code.code,
        "B",
        TransportSecurityMode::Tls,
        1_004,
    )?;
    assert_eq!(client_b_session.summary.client_label, "B");
    Ok(())
}

fn assert_download_revocation_and_bounds(
    manager: &mut PcAuthManager,
    session_http: &IssuedPcSession,
    now: u64,
) -> TestResult {
    let bound_http = manager.bind_ws_connection(&session_http.bearer_token, now + 4)?;
    let revoked_session_token = manager.issue_download_token(
        &session_http.bearer_token,
        &bound_http.ws_binding_token,
        "music/song.mp3",
        false,
        now + 5,
    )?;
    let _ = manager.revoke_sessions_by_transport(TransportSecurityMode::HttpTrustedNetwork);
    assert_eq!(
        manager.consume_download_token(
            &revoked_session_token.token,
            "music/song.mp3",
            false,
            now + 6,
        ),
        Err(AuthError::InvalidDownloadToken)
    );

    let disconnected_parent = pair_via_qr(
        manager,
        "Short Lived Parent",
        TransportSecurityMode::Tls,
        now + 10,
    )?;
    let bound = manager.bind_ws_connection(&disconnected_parent.bearer_token, now + 10)?;
    let orphan_token = manager.issue_download_token(
        &disconnected_parent.bearer_token,
        &bound.ws_binding_token,
        "archive.zip",
        false,
        now + 11,
    )?;
    assert!(manager.disconnect_ws(&bound.summary.session_id, &bound.connection_id)?);
    assert_eq!(
        manager.consume_download_token(&orphan_token.token, "archive.zip", false, now + 11),
        Err(AuthError::InvalidDownloadToken)
    );

    let bounded_config = AuthConfig {
        max_download_tokens: 2,
        ..AuthConfig::secure_default()
    };
    let mut bounded = PcAuthManager::with_config(bounded_config)?;
    let bounded_session = pair_via_qr(&mut bounded, "Bounded", TransportSecurityMode::Tls, now)?;
    let bounded_ws = bounded.bind_ws_connection(&bounded_session.bearer_token, now)?;
    let _ = bounded.issue_download_token(
        &bounded_session.bearer_token,
        &bounded_ws.ws_binding_token,
        "a.txt",
        false,
        now,
    )?;
    let _ = bounded.issue_download_token(
        &bounded_session.bearer_token,
        &bounded_ws.ws_binding_token,
        "b.txt",
        false,
        now,
    )?;
    assert_eq!(bounded.active_download_token_count(now), 2);
    assert_eq!(
        bounded.issue_download_token(
            &bounded_session.bearer_token,
            &bounded_ws.ws_binding_token,
            "c.txt",
            false,
            now,
        ),
        Err(AuthError::TooManyDownloadTokens { limit: 2 })
    );
    let after_ttl = now + DEFAULT_DOWNLOAD_TOKEN_TTL_SECS;
    let _ = bounded.record_ws_heartbeat(
        &bounded_ws.summary.session_id,
        &bounded_ws.connection_id,
        after_ttl,
    )?;
    let recovered = bounded.issue_download_token(
        &bounded_session.bearer_token,
        &bounded_ws.ws_binding_token,
        "c.txt",
        false,
        after_ttl,
    )?;
    assert_eq!(recovered.relative_path, "c.txt");
    assert_eq!(bounded.active_download_token_count(after_ttl), 1);
    Ok(())
}

#[test]
fn qr_pairing_requires_phone_approval_and_prevents_replay_or_wrong_secret() -> TestResult {
    let mut manager = PcAuthManager::new();
    let now = 1_700_000_000;

    let created = manager.create_qr_challenge("Work PC", TransportSecurityMode::Tls, now)?;
    assert_eq!(
        created.expires_at_unix_secs,
        now + DEFAULT_QR_CHALLENGE_TTL_SECS
    );
    assert!(!created.qr_payload.contains(&created.claim_secret));
    assert!(!format!("{created:?}").contains(&created.claim_secret));

    let payload = QrPairingPayload::parse(&created.qr_payload)?;
    assert_eq!(payload.version, 1);
    assert_eq!(payload.challenge_id, created.challenge_id);
    assert_ne!(payload.verification_nonce, created.claim_secret);

    assert_eq!(
        manager.inspect_qr_challenge(&created.challenge_id, "wrong-nonce", now),
        Err(AuthError::ChallengeVerificationFailed)
    );
    let details =
        manager.inspect_qr_challenge(&created.challenge_id, &payload.verification_nonce, now)?;
    assert_eq!(details.client_label, "Work PC");
    assert_eq!(details.transport_mode, TransportSecurityMode::Tls);
    assert_eq!(details.status, QrChallengeStatus::Pending);

    assert_eq!(
        manager.claim_qr_challenge(&created.challenge_id, &created.claim_secret, now + 5)?,
        QrClaimOutcome::Pending
    );
    assert_eq!(
        manager.claim_qr_challenge(&created.challenge_id, &payload.verification_nonce, now + 5),
        Err(AuthError::InvalidClaimSecret)
    );
    assert_eq!(
        manager.approve_qr_challenge(&created.challenge_id, "wrong-nonce", now + 10),
        Err(AuthError::ChallengeVerificationFailed)
    );

    manager.approve_qr_challenge(&created.challenge_id, &payload.verification_nonce, now + 10)?;
    assert_eq!(
        manager.approve_qr_challenge(&created.challenge_id, &payload.verification_nonce, now + 11),
        Err(AuthError::ChallengeAlreadyFinalized)
    );

    assert_eq!(
        manager.claim_qr_challenge(&created.challenge_id, "attacker-secret", now + 12),
        Err(AuthError::InvalidClaimSecret)
    );

    let outcome =
        manager.claim_qr_challenge(&created.challenge_id, &created.claim_secret, now + 15)?;
    let QrClaimOutcome::Approved(issued) = outcome else {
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

    let verified = manager.authenticate_bearer(&issued.bearer_token, now + 16)?;
    assert_eq!(verified, issued.summary);

    assert_eq!(
        manager.claim_qr_challenge(&created.challenge_id, &created.claim_secret, now + 16),
        Err(AuthError::ChallengeNotFound)
    );
    Ok(())
}

#[test]
fn qr_pairing_supports_rejection_and_ttl_expiration() -> TestResult {
    let mut manager = PcAuthManager::new();
    let now = 2_000_000_000;

    let rejected_pending =
        manager.create_qr_challenge("Home PC", TransportSecurityMode::Tls, now)?;
    let rejected_payload = QrPairingPayload::parse(&rejected_pending.qr_payload)?;
    manager.reject_qr_challenge(&rejected_pending.challenge_id)?;
    assert_eq!(
        manager.reject_qr_challenge(&rejected_pending.challenge_id),
        Err(AuthError::ChallengeAlreadyFinalized)
    );
    assert_eq!(
        manager.approve_qr_challenge(
            &rejected_pending.challenge_id,
            &rejected_payload.verification_nonce,
            now + 1
        ),
        Err(AuthError::ChallengeAlreadyFinalized)
    );
    assert_eq!(
        manager.claim_qr_challenge(
            &rejected_pending.challenge_id,
            &rejected_pending.claim_secret,
            now + 2
        )?,
        QrClaimOutcome::Rejected
    );
    assert_eq!(
        manager.claim_qr_challenge(
            &rejected_pending.challenge_id,
            &rejected_pending.claim_secret,
            now + 3
        ),
        Err(AuthError::ChallengeNotFound)
    );

    let revoked_before_claim =
        manager.create_qr_challenge("Laptop", TransportSecurityMode::Tls, now)?;
    let revoked_payload = QrPairingPayload::parse(&revoked_before_claim.qr_payload)?;
    manager.approve_qr_challenge(
        &revoked_before_claim.challenge_id,
        &revoked_payload.verification_nonce,
        now + 1,
    )?;
    manager.reject_qr_challenge(&revoked_before_claim.challenge_id)?;
    assert_eq!(
        manager.claim_qr_challenge(
            &revoked_before_claim.challenge_id,
            &revoked_before_claim.claim_secret,
            now + 2
        )?,
        QrClaimOutcome::Rejected
    );

    let expiring = manager.create_qr_challenge("Office PC", TransportSecurityMode::Tls, now)?;
    let expiring_payload = QrPairingPayload::parse(&expiring.qr_payload)?;
    let expiry_time = now + DEFAULT_QR_CHALLENGE_TTL_SECS;
    assert_eq!(
        manager.approve_qr_challenge(
            &expiring.challenge_id,
            &expiring_payload.verification_nonce,
            expiry_time
        ),
        Err(AuthError::ChallengeExpired)
    );
    assert_eq!(
        manager.claim_qr_challenge(&expiring.challenge_id, "wrong-secret", expiry_time),
        Err(AuthError::InvalidClaimSecret)
    );
    assert_eq!(
        manager.claim_qr_challenge(&expiring.challenge_id, &expiring.claim_secret, expiry_time)?,
        QrClaimOutcome::Expired
    );
    assert_eq!(
        manager.claim_qr_challenge(&expiring.challenge_id, &expiring.claim_secret, expiry_time),
        Err(AuthError::ChallengeNotFound)
    );

    let flood_start = expiry_time + 10;
    for index in 0..DEFAULT_MAX_PENDING_QR_CHALLENGES {
        let _ = manager.create_qr_challenge(
            format!("Client {index}"),
            TransportSecurityMode::Tls,
            flood_start,
        )?;
    }
    assert_eq!(
        manager.pending_qr_challenge_count(flood_start),
        DEFAULT_MAX_PENDING_QR_CHALLENGES
    );
    assert_eq!(
        manager.create_qr_challenge("Overflow Client", TransportSecurityMode::Tls, flood_start),
        Err(AuthError::TooManyPendingChallenges {
            limit: DEFAULT_MAX_PENDING_QR_CHALLENGES
        })
    );

    let after_eviction = flood_start + DEFAULT_QR_CHALLENGE_TTL_SECS;
    let recovered =
        manager.create_qr_challenge("Fresh Client", TransportSecurityMode::Tls, after_eviction)?;
    assert_eq!(manager.pending_qr_challenge_count(after_eviction), 1);
    assert_ne!(recovered.challenge_id, "");
    Ok(())
}

#[test]
fn one_time_code_authenticates_once_rotates_and_enforces_rate_limit_lockout() -> TestResult {
    let mut manager = PcAuthManager::new();
    let base = 3_000_000_000;

    let first_code = manager.generate_pairing_code(base)?;
    assert_eq!(first_code.code.len(), DEFAULT_PAIRING_CODE_DIGITS);
    assert!(first_code.code.bytes().all(|byte| byte.is_ascii_digit()));
    assert_eq!(
        first_code.expires_at_unix_secs,
        base + DEFAULT_PAIRING_CODE_TTL_SECS
    );
    assert!(!format!("{first_code:?}").contains(&first_code.code));
    assert!(!format!("{manager:?}").contains(&first_code.code));
    assert!(manager.has_active_pairing_code(base));

    let rotated_code = manager.generate_pairing_code(base + 5)?;
    assert_eq!(
        manager.exchange_pairing_code(
            "192.168.1.20",
            &first_code.code,
            "Client A",
            TransportSecurityMode::Tls,
            base + 6,
        ),
        Err(AuthError::InvalidPairingCode)
    );

    let session = manager.exchange_pairing_code(
        "192.168.1.20",
        &rotated_code.code,
        "Client A",
        TransportSecurityMode::Tls,
        base + 7,
    )?;
    assert_eq!(session.summary.client_label, "Client A");
    assert!(!manager.has_active_pairing_code(base + 7));

    assert_eq!(
        manager.exchange_pairing_code(
            "192.168.1.21",
            &rotated_code.code,
            "Client B",
            TransportSecurityMode::Tls,
            base + 8,
        ),
        Err(AuthError::InvalidPairingCode)
    );

    let cleared_code = manager.generate_pairing_code(base + 10)?;
    assert!(manager.clear_pairing_code());
    assert!(!manager.clear_pairing_code());
    assert_eq!(
        manager.exchange_pairing_code(
            "192.168.1.22",
            &cleared_code.code,
            "Client C",
            TransportSecurityMode::Tls,
            base + 11,
        ),
        Err(AuthError::InvalidPairingCode)
    );

    let expiring_code = manager.generate_pairing_code(base + 500)?;
    assert_eq!(
        manager.exchange_pairing_code(
            "192.168.1.23",
            &expiring_code.code,
            "Expired Client",
            TransportSecurityMode::Tls,
            base + 500 + DEFAULT_PAIRING_CODE_TTL_SECS,
        ),
        Err(AuthError::InvalidPairingCode)
    );

    let lockout_start = base + 2_000;
    assert_single_client_rate_limit(&mut manager, lockout_start)?;
    let global_start = lockout_start + (DEFAULT_RATE_LIMIT_WINDOW_SECS * 2) + 10;
    assert_global_and_split_rate_limits(&mut manager, global_start)?;
    Ok(())
}

fn assert_unbound_and_stale_session_expiry(
    manager: &mut PcAuthManager,
    unbound_client: &IssuedPcSession,
    stale_client: &IssuedPcSession,
    stale_bound_id: &zeex_server::auth::WsConnectionId,
    healthy_client: &IssuedPcSession,
    healthy_bound_id: &zeex_server::auth::WsConnectionId,
    start: u64,
) -> TestResult {
    let before_connect_timeout = start + DEFAULT_INITIAL_WS_CONNECT_TIMEOUT_SECS - 1;
    assert!(
        manager
            .authenticate_bearer(&unbound_client.bearer_token, before_connect_timeout)
            .is_ok()
    );
    let at_connect_timeout = start + DEFAULT_INITIAL_WS_CONNECT_TIMEOUT_SECS;
    assert_eq!(
        manager.authenticate_bearer(&unbound_client.bearer_token, at_connect_timeout),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.bind_ws_connection(&unbound_client.bearer_token, at_connect_timeout),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.sweep_expired(at_connect_timeout),
        vec![unbound_client.summary.session_id.clone()]
    );

    let stale_before_timeout = start + 1 + DEFAULT_HEARTBEAT_TIMEOUT_SECS - 1;
    let _ = manager.record_ws_heartbeat(
        &healthy_client.summary.session_id,
        healthy_bound_id,
        stale_before_timeout,
    )?;
    assert!(
        manager
            .authenticate_bearer(&stale_client.bearer_token, stale_before_timeout)
            .is_ok()
    );

    let stale_timeout = start + 1 + DEFAULT_HEARTBEAT_TIMEOUT_SECS;
    let _ = manager.record_ws_heartbeat(
        &healthy_client.summary.session_id,
        healthy_bound_id,
        stale_timeout,
    )?;
    assert_eq!(
        manager.authenticate_bearer(&stale_client.bearer_token, stale_timeout),
        Err(AuthError::UnauthorizedSession)
    );
    assert!(!manager.is_ws_connection_alive(
        &stale_client.summary.session_id,
        stale_bound_id,
        stale_timeout,
    ));
    let swept_stale = manager.sweep_expired(stale_timeout);
    assert_eq!(swept_stale, vec![stale_client.summary.session_id.clone()]);

    let remaining = manager.list_active_sessions(stale_timeout);
    assert_eq!(remaining.len(), 1);
    let only_session = remaining
        .first()
        .ok_or("expected healthy session to remain")?;
    assert_eq!(only_session.session_id, healthy_client.summary.session_id);
    assert!(only_session.ws_connected);
    Ok(())
}

fn assert_bound_session_token_checks(
    manager: &PcAuthManager,
    closing_client: &IssuedPcSession,
    closing_bound: &zeex_server::auth::BoundWsSession,
    healthy_bound: &zeex_server::auth::BoundWsSession,
    start: u64,
) {
    assert!(!format!("{closing_bound:?}").contains(&closing_bound.ws_binding_token));
    assert_eq!(
        manager.authenticate_bound_session(&closing_client.bearer_token, "zx_wsb_wrong", start + 1),
        Err(AuthError::InvalidWsBinding)
    );
    assert!(
        manager
            .authenticate_bound_session(
                &closing_client.bearer_token,
                &closing_bound.ws_binding_token,
                start + 1,
            )
            .is_ok()
    );
    assert_eq!(
        manager.authenticate_bound_session(
            &closing_client.bearer_token,
            &healthy_bound.ws_binding_token,
            start + 2,
        ),
        Err(AuthError::InvalidWsBinding)
    );
}

#[test]
fn session_lifecycle_enforces_exclusive_ws_binding_immediate_disconnect_and_ttl() -> TestResult {
    let mut manager = PcAuthManager::new();
    let start = 4_000_000_000;

    let unbound_client = pair_via_qr(
        &mut manager,
        "Never Bound Client",
        TransportSecurityMode::Tls,
        start,
    )?;
    let closing_client = pair_via_qr(
        &mut manager,
        "Closing Client",
        TransportSecurityMode::Tls,
        start,
    )?;
    let stale_client = pair_via_qr(
        &mut manager,
        "Stale Client",
        TransportSecurityMode::Tls,
        start,
    )?;
    let healthy_client = pair_via_qr(
        &mut manager,
        "Healthy Client",
        TransportSecurityMode::Tls,
        start,
    )?;

    assert_eq!(
        manager.authenticate_bound_session(&closing_client.bearer_token, "zx_wsb_unused", start),
        Err(AuthError::SessionWsNotBound)
    );

    let closing_bound = manager.bind_ws_connection(&closing_client.bearer_token, start + 1)?;
    assert!(closing_bound.summary.ws_connected);
    assert_eq!(
        manager.bind_ws_connection(&closing_client.bearer_token, start + 2),
        Err(AuthError::SessionAlreadyBound)
    );

    let stale_bound = manager.bind_ws_connection(&stale_client.bearer_token, start + 1)?;
    let healthy_bound = manager.bind_ws_connection(&healthy_client.bearer_token, start + 1)?;
    assert_bound_session_token_checks(
        &manager,
        &closing_client,
        &closing_bound,
        &healthy_bound,
        start,
    );

    assert_eq!(
        manager.record_ws_heartbeat(
            &closing_bound.summary.session_id,
            &healthy_bound.connection_id,
            start + 3,
        ),
        Err(AuthError::WsConnectionMismatch)
    );
    assert_eq!(
        manager.disconnect_ws(
            &closing_bound.summary.session_id,
            &healthy_bound.connection_id,
        ),
        Err(AuthError::WsConnectionMismatch)
    );

    assert!(manager.disconnect_ws(
        &closing_bound.summary.session_id,
        &closing_bound.connection_id,
    )?);
    assert_eq!(
        manager.authenticate_bearer(&closing_client.bearer_token, start + 3),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.authenticate_bound_session(
            &closing_client.bearer_token,
            &closing_bound.ws_binding_token,
            start + 3,
        ),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.bind_ws_connection(&closing_client.bearer_token, start + 3),
        Err(AuthError::UnauthorizedSession)
    );
    assert!(!manager.disconnect_ws(
        &closing_bound.summary.session_id,
        &closing_bound.connection_id,
    )?);

    assert_unbound_and_stale_session_expiry(
        &mut manager,
        &unbound_client,
        &stale_client,
        &stale_bound.connection_id,
        &healthy_client,
        &healthy_bound.connection_id,
        start,
    )
}

#[test]
fn phone_revocation_terminates_single_all_and_http_only_sessions() -> TestResult {
    let mut manager = PcAuthManager::new();
    let now = 5_000_000_000;

    let tls_one = pair_via_qr(
        &mut manager,
        "TLS Client 1",
        TransportSecurityMode::Tls,
        now,
    )?;
    let tls_two = pair_via_qr(
        &mut manager,
        "TLS Client 2",
        TransportSecurityMode::Tls,
        now + 1,
    )?;
    let http_one = pair_via_qr(
        &mut manager,
        "HTTP Trusted 1",
        TransportSecurityMode::HttpTrustedNetwork,
        now + 2,
    )?;
    let http_two = pair_via_qr(
        &mut manager,
        "HTTP Trusted 2",
        TransportSecurityMode::HttpTrustedNetwork,
        now + 3,
    )?;
    let tls_one_bound = manager.bind_ws_connection(&tls_one.bearer_token, now + 4)?;

    assert_eq!(manager.list_active_sessions(now + 4).len(), 4);

    assert!(manager.revoke_session(&tls_one.summary.session_id));
    assert!(!manager.revoke_session(&tls_one.summary.session_id));
    assert!(!manager.revoke_session(&SessionId::new("pc-nonexistent")?));
    assert_eq!(
        manager.authenticate_bearer(&tls_one.bearer_token, now + 5),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.bind_ws_connection(&tls_one.bearer_token, now + 5),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.record_ws_heartbeat(
            &tls_one_bound.summary.session_id,
            &tls_one_bound.connection_id,
            now + 5,
        ),
        Err(AuthError::UnauthorizedSession)
    );
    assert!(!manager.disconnect_ws(
        &tls_one_bound.summary.session_id,
        &tls_one_bound.connection_id,
    )?);

    let revoked_http =
        manager.revoke_sessions_by_transport(TransportSecurityMode::HttpTrustedNetwork);
    let mut expected_http = vec![
        http_one.summary.session_id.clone(),
        http_two.summary.session_id.clone(),
    ];
    expected_http.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    assert_eq!(revoked_http, expected_http);
    assert_eq!(
        manager.authenticate_bearer(&http_one.bearer_token, now + 6),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        manager.authenticate_bearer(&http_two.bearer_token, now + 6),
        Err(AuthError::UnauthorizedSession)
    );
    assert!(
        manager
            .authenticate_bearer(&tls_two.bearer_token, now + 6)
            .is_ok()
    );

    let revoked_all = manager.revoke_all_sessions();
    assert_eq!(revoked_all, vec![tls_two.summary.session_id.clone()]);
    assert_eq!(manager.revoke_all_sessions(), Vec::<SessionId>::new());
    assert_eq!(
        manager.list_active_sessions(now + 7),
        Vec::<PcSessionSummary>::new()
    );
    assert_eq!(
        manager.authenticate_bearer(&tls_two.bearer_token, now + 7),
        Err(AuthError::UnauthorizedSession)
    );
    Ok(())
}

fn assert_download_binding_and_path_guards(
    manager: &mut PcAuthManager,
    session_tls: &IssuedPcSession,
    now: u64,
) -> Result<zeex_server::auth::BoundWsSession, Box<dyn Error>> {
    assert_eq!(
        manager.issue_download_token(
            &session_tls.bearer_token,
            "zx_wsb_unbound",
            "notes/readme.txt",
            false,
            now,
        ),
        Err(AuthError::SessionWsNotBound)
    );
    let bound_tls = manager.bind_ws_connection(&session_tls.bearer_token, now)?;
    assert_eq!(
        manager.issue_download_token(
            &session_tls.bearer_token,
            "zx_wsb_wrong",
            "notes/readme.txt",
            false,
            now,
        ),
        Err(AuthError::InvalidWsBinding)
    );
    for bad_path in [
        "",
        "../secret.txt",
        "/leading.txt",
        "trailing/",
        "a\\b.txt",
        "a//b.txt",
    ] {
        assert!(matches!(
            manager.issue_download_token(
                &session_tls.bearer_token,
                &bound_tls.ws_binding_token,
                bad_path,
                false,
                now,
            ),
            Err(AuthError::InvalidInput { .. })
        ));
    }
    Ok(bound_tls)
}

#[test]
fn download_tokens_are_single_use_path_bound_short_lived_and_invalidated_on_session_revoke()
-> TestResult {
    let mut manager = PcAuthManager::new();
    let now = 6_000_000_000;

    assert_eq!(
        manager.issue_download_token(
            "invalid-bearer",
            "zx_wsb_invalid",
            "notes/readme.txt",
            false,
            now
        ),
        Err(AuthError::UnauthorizedSession)
    );

    let session_tls = pair_via_qr(
        &mut manager,
        "TLS Download",
        TransportSecurityMode::Tls,
        now,
    )?;
    let session_http = pair_via_qr(
        &mut manager,
        "HTTP Download",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;

    let bound_tls = assert_download_binding_and_path_guards(&mut manager, &session_tls, now)?;

    let root_zip_token = manager.issue_download_token(
        &session_tls.bearer_token,
        &bound_tls.ws_binding_token,
        "",
        true,
        now,
    )?;
    let root_zip_auth = manager.consume_download_token(&root_zip_token.token, "", true, now + 1)?;
    assert_eq!(
        root_zip_auth,
        DownloadAuthorization {
            session_id: session_tls.summary.session_id.clone(),
            relative_path: String::new(),
            is_directory: true,
        }
    );

    let file_token = manager.issue_download_token(
        &session_tls.bearer_token,
        &bound_tls.ws_binding_token,
        "docs/report.txt",
        false,
        now,
    )?;
    assert_eq!(
        file_token.expires_at_unix_secs,
        now + DEFAULT_DOWNLOAD_TOKEN_TTL_SECS
    );
    assert!(!format!("{file_token:?}").contains(&file_token.token));
    assert!(!format!("{manager:?}").contains(&file_token.token));

    assert_eq!(
        manager.consume_download_token(&file_token.token, "docs/other.txt", false, now + 2),
        Err(AuthError::DownloadTargetMismatch)
    );
    assert_eq!(
        manager.consume_download_token(&file_token.token, "docs/report.txt", true, now + 2),
        Err(AuthError::DownloadTargetMismatch)
    );

    let auth =
        manager.consume_download_token(&file_token.token, "docs/report.txt", false, now + 3)?;
    assert_eq!(
        auth,
        DownloadAuthorization {
            session_id: session_tls.summary.session_id.clone(),
            relative_path: String::from("docs/report.txt"),
            is_directory: false,
        }
    );
    assert_eq!(
        manager.consume_download_token(&file_token.token, "docs/report.txt", false, now + 4),
        Err(AuthError::InvalidDownloadToken)
    );

    let expiring_token = manager.issue_download_token(
        &session_tls.bearer_token,
        &bound_tls.ws_binding_token,
        "photos/a.jpg",
        false,
        now + 5,
    )?;
    assert_eq!(
        manager.consume_download_token(
            &expiring_token.token,
            "photos/a.jpg",
            false,
            now + 5 + DEFAULT_DOWNLOAD_TOKEN_TTL_SECS,
        ),
        Err(AuthError::InvalidDownloadToken)
    );

    assert_download_revocation_and_bounds(&mut manager, &session_http, now)?;
    Ok(())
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
        qr_challenge_ttl_secs: 0,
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
        QrClaimOutcome::Pending,
        QrClaimOutcome::Rejected,
        QrClaimOutcome::Expired,
        QrClaimOutcome::Approved(session),
    ] {
        let encoded = serde_json::to_string(&outcome)?;
        let decoded: QrClaimOutcome = serde_json::from_str(&encoded)?;
        assert_eq!(decoded, outcome);
    }
    Ok(())
}

async fn pair_live_qr_over_https(
    server: &PcAccessServer,
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    phone_session_id: &SessionId,
    initial_label: &str,
    approved_label: Option<&str>,
) -> Result<IssuedPcSession, Box<dyn Error>> {
    let (status, _, created_env): (_, _, Option<ApiEnvelope<QrChallengeCreated>>) = post_json(
        addr,
        Arc::clone(&client_config),
        "/api/auth/qr/challenge",
        None,
        None,
        &CreateQrChallengeRequest {
            client_label: Some(initial_label.to_owned()),
        },
    )
    .await?;
    assert_eq!(status, 200);
    let created = created_env
        .ok_or("missing QrChallengeCreated response")?
        .data;

    let (pending_status, _, pending_env): (_, _, Option<ApiEnvelope<QrClaimOutcome>>) = post_json(
        addr,
        Arc::clone(&client_config),
        "/api/auth/qr/claim",
        None,
        None,
        &ClaimQrChallengeRequest {
            challenge_id: created.challenge_id.clone(),
            claim_secret: created.claim_secret.clone(),
        },
    )
    .await?;
    assert_eq!(pending_status, 200);
    assert_eq!(
        pending_env.ok_or("missing pending claim response")?.data,
        QrClaimOutcome::Pending
    );

    let parsed = QrPairingPayload::parse(&created.qr_payload)?;
    let approve_event = server
        .execute_phone_command(CoreCommand::ApprovePcQrPairing {
            session_id: phone_session_id.clone(),
            challenge_id: parsed.challenge_id,
            verification_nonce: parsed.verification_nonce,
            client_label: approved_label.map(ToOwned::to_owned),
        })
        .await?;
    assert!(matches!(
        approve_event,
        CoreEvent::PcQrPairingApproved {
            transport_mode: TransportSecurityMode::Tls,
            ..
        }
    ));

    let claim_body = serde_json::to_string(&ClaimQrChallengeRequest {
        challenge_id: created.challenge_id,
        claim_secret: created.claim_secret,
    })?;
    let claim_resp = send_https_request(
        addr,
        client_config,
        "POST",
        "/api/auth/qr/claim",
        None,
        None,
        Some(&claim_body),
    )
    .await?;
    assert_eq!(claim_resp.status, 200);
    assert!(!claim_resp.body.contains("wsBindingToken"));
    assert!(!claim_resp.body.contains("zx_wsb_"));
    let claim_env: ApiEnvelope<QrClaimOutcome> = serde_json::from_str(&claim_resp.body)?;
    match claim_env.data {
        QrClaimOutcome::Approved(issued) => Ok(issued),
        other => Err(format!("expected approved QR claim, got {other:?}").into()),
    }
}

#[tokio::test]
async fn live_file_ranges_require_the_owning_session_and_a_fresh_file_token() -> TestResult {
    use zeex_protocol::{DOWNLOAD_TOKEN_HEADER_NAME, FILE_DOWNLOAD_PATH, FOLDER_DOWNLOAD_PATH};
    let temp = TempTestDir::create("download")?;
    let storage = temp.path().join("storage");
    fs::create_dir(&storage)?;
    fs::write(storage.join("note.txt"), b"abcdef")?;
    let server = PcAccessServer::with_state_and_storage_dir(temp.path().join("state"), storage)?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:download",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50))],
        )?)
        .await?;
    let addr = server.local_addr().await.ok_or("missing listener")?;
    let tls = build_tls_client(server.ca_cert_der().await)?;
    let phone = SessionId::new("android-phone")?;
    let pair = async |label: &str| {
        let issued =
            pair_live_qr_over_https(&server, addr, tls.clone(), &phone, label, None).await?;
        let (ws, bound) = connect_and_bind_ws(addr, tls.clone(), &issued.bearer_token).await?;
        Ok::<_, Box<dyn Error>>((ws, issued.bearer_token, bound.ws_binding_token))
    };
    let (_ws, bearer, binding) = pair("owner").await?;
    let (_other_ws, other_bearer, other_binding) = pair("other").await?;
    let issue = async |directory| {
        server
            .with_auth_mut(|auth| {
                auth.issue_download_token(
                    &bearer,
                    &binding,
                    if directory { "" } else { "note.txt" },
                    directory,
                    PcAccessServer::now_unix_secs(),
                )
            })
            .await
    };
    let request = async |path: &str, token: &str, range: &str, owner: bool| {
        let (auth, ws) = if owner {
            (&bearer, &binding)
        } else {
            (&other_bearer, &other_binding)
        };
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {auth}\r\n{WS_BINDING_HEADER_NAME}: {ws}\r\n{DOWNLOAD_TOKEN_HEADER_NAME}: {token}\r\nRange: bytes={range}\r\nConnection: close\r\n\r\n"
        );
        send_raw_https(addr, tls.clone(), &request).await
    };
    let get = async |token: &str, range: &str, owner: bool| {
        request(FILE_DOWNLOAD_PATH, token, range, owner).await
    };
    let zip =
        async |token: &str, owner: bool| request(FOLDER_DOWNLOAD_PATH, token, "1-", owner).await;
    let folder = issue(true).await?;
    assert_eq!(zip(&folder.token, false).await?.status, 403);
    assert_eq!(zip(&folder.token, true).await?.status, 416);
    assert_eq!(zip(&folder.token, true).await?.status, 401);
    let file = issue(false).await?;
    assert_eq!(zip(&file.token, true).await?.status, 403);
    assert_eq!(get(&file.token, "1-3", false).await?.status, 403);
    let response = get(&file.token, "1-3", true).await?;
    assert_eq!(response.status, 206);
    assert!(
        response
            .headers
            .to_ascii_lowercase()
            .contains("content-range: bytes 1-3/6")
    );
    assert_eq!(response.body, "bcd");
    assert_eq!(get(&file.token, "4-", true).await?.status, 401);
    assert_eq!(
        get(&issue(true).await?.token, "0-", true).await?.status,
        403
    );
    let retry = issue(false).await?;
    let invalid = get(&retry.token, "6-", true).await?;
    assert_eq!(invalid.status, 416);
    assert!(
        invalid
            .headers
            .to_ascii_lowercase()
            .contains("content-range: bytes */6")
    );
    assert_eq!(get(&retry.token, "0-", true).await?.status, 401);
    assert_eq!(
        get(&issue(false).await?.token, "-2", true).await?.body,
        "ef"
    );
    server.disable().await;
    Ok(())
}

async fn assert_live_pc_commands_and_guards(
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    issued: &IssuedPcSession,
    ws_binding_token: &str,
    phone_session: &SessionId,
) -> Result<IssuedDownloadToken, Box<dyn Error>> {
    let (open_tab_status, _, open_tab_env): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        Arc::clone(&client_config),
        "/api/commands",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        &CoreCommand::OpenTab {
            session_id: issued.summary.session_id.clone(),
            path: String::from("notes"),
        },
    )
    .await?;
    assert_eq!(open_tab_status, 200);
    assert!(matches!(
        open_tab_env.ok_or("missing OpenTab event")?.data,
        CoreEvent::TabOpened { .. }
    ));

    let (clip_status, _, clip_env): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        Arc::clone(&client_config),
        "/api/commands",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        &CoreCommand::SetClipboard {
            session_id: issued.summary.session_id.clone(),
            mode: ClipboardMode::Copy,
            paths: vec![String::from("notes/hello.txt")],
        },
    )
    .await?;
    assert_eq!(clip_status, 200);
    assert!(matches!(
        clip_env.ok_or("missing SetClipboard event")?.data,
        CoreEvent::ClipboardUpdated { .. }
    ));

    let (spoof_status, _, _): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        Arc::clone(&client_config),
        "/api/commands",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        &CoreCommand::ListTrash {
            session_id: phone_session.clone(),
        },
    )
    .await?;
    assert_eq!(spoof_status, 403);

    let (pc_phone_cmd_status, _, _): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        Arc::clone(&client_config),
        "/api/commands",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        &CoreCommand::RevokeAllPcSessions {
            session_id: issued.summary.session_id.clone(),
        },
    )
    .await?;
    assert_eq!(pc_phone_cmd_status, 403);

    let (pc_transport_cmd_status, _, _): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        Arc::clone(&client_config),
        "/api/commands",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        &CoreCommand::ResetPcAccessTransport {
            session_id: issued.summary.session_id.clone(),
        },
    )
    .await?;
    assert_eq!(pc_transport_cmd_status, 403);

    let (dl_status, _, dl_env): (_, _, Option<ApiEnvelope<IssuedDownloadToken>>) = post_json(
        addr,
        client_config,
        "/api/auth/download-token",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        &IssueDownloadTokenRequest {
            relative_path: String::from("notes/hello.txt"),
            is_directory: false,
        },
    )
    .await?;
    assert_eq!(dl_status, 200);
    Ok(dl_env.ok_or("missing IssuedDownloadToken")?.data)
}

async fn assert_closed_session_rejected(
    server: &PcAccessServer,
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    issued: &IssuedPcSession,
    ws_binding_token: &str,
    download_token: &IssuedDownloadToken,
) -> TestResult {
    let status_after_close = send_https_request(
        addr,
        Arc::clone(&client_config),
        "GET",
        "/api/session/status",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        None,
    )
    .await?;
    assert_eq!(status_after_close.status, 401);

    let (cmd_after_close, _, _): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        Arc::clone(&client_config),
        "/api/commands",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        &CoreCommand::ListTrash {
            session_id: issued.summary.session_id.clone(),
        },
    )
    .await?;
    assert_eq!(cmd_after_close, 401);

    let (dl_after_close_http, _, _): (_, _, Option<ApiEnvelope<IssuedDownloadToken>>) = post_json(
        addr,
        Arc::clone(&client_config),
        "/api/auth/download-token",
        Some(&issued.bearer_token),
        Some(ws_binding_token),
        &IssueDownloadTokenRequest {
            relative_path: String::from("notes/hello.txt"),
            is_directory: false,
        },
    )
    .await?;
    assert_eq!(dl_after_close_http, 401);

    let reconnect_outcome =
        connect_wss(addr, client_config, "/api/ws", Some(&issued.bearer_token)).await?;
    assert!(matches!(
        reconnect_outcome,
        WsConnectOutcome::Rejected { status: 401, .. }
    ));

    let dl_after_close = server
        .with_auth_mut(|auth| {
            auth.consume_download_token(
                &download_token.token,
                "notes/hello.txt",
                false,
                PcAccessServer::now_unix_secs(),
            )
        })
        .await;
    assert_eq!(dl_after_close, Err(AuthError::InvalidDownloadToken));

    let runtime_snapshot_after_close = server
        .with_runtime(|runtime| {
            runtime
                .sessions()
                .session_snapshot(&issued.summary.session_id)
        })
        .await;
    assert!(matches!(
        runtime_snapshot_after_close,
        Err(ZeexError::NotFound { .. })
    ));
    Ok(())
}

async fn connect_and_bind_ws(
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    bearer_token: &str,
) -> Result<(Box<LiveWsClient>, WsBoundHandshake), Box<dyn Error>> {
    let WsConnectOutcome::Connected(mut ws) =
        connect_wss(addr, client_config, "/api/ws", Some(bearer_token)).await?
    else {
        return Err("expected WebSocket connection to succeed".into());
    };
    let bound = ws.read_session_bound(Duration::from_secs(2)).await?;
    Ok((ws, bound))
}

async fn assert_second_client_ws_conflict(
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    bearer_token: &str,
) -> TestResult {
    let outcome = connect_wss(addr, client_config, "/api/ws", Some(bearer_token)).await?;
    let WsConnectOutcome::Rejected { status, body } = outcome else {
        return Err("expected second WebSocket connection with same token to be rejected".into());
    };
    assert_eq!(status, 409);
    let err: ApiEnvelope<ApiErrorResponse> = serde_json::from_str(&body)?;
    assert_eq!(err.data.code, "session_already_bound");
    Ok(())
}

#[tokio::test]
async fn reopening_pc_state_cannot_restore_access_or_impersonate_the_phone() -> TestResult {
    let state = TempTestDir::create("restart-state")?;
    let storage = TempTestDir::create("restart-storage")?;
    let now = PcAccessServer::now_unix_secs();
    let server = PcAccessServer::with_state_and_storage_dir(state.path(), storage.path())?;
    let issued = server
        .with_auth_mut(|auth| pair_via_qr(auth, "Office", TransportSecurityMode::Tls, now))
        .await?;
    let bound = server
        .with_auth_mut(|auth| auth.bind_ws_connection(&issued.bearer_token, now))
        .await?;
    server
        .with_runtime(CoreRuntime::save_persisted_state)
        .await?;
    drop(server);

    let saved = fs::read_to_string(
        storage
            .path()
            .join(INTERNAL_TEMP_DIR_NAME)
            .join(LOCAL_RUNTIME_STATE_FILE_NAME),
    )?;
    assert!(!saved.contains(&issued.bearer_token));
    assert!(!saved.contains(&bound.ws_binding_token));
    let runtime = CoreRuntime::open_persisted(storage.path())?;
    let id = issued.summary.session_id;
    assert_eq!(runtime.sessions().client_kind(&id)?, ClientKind::PcNative);
    let restarted =
        PcAccessServer::new(PcAccessCoordinator::with_state_dir(state.path())?, runtime);
    restarted
        .with_auth(|auth| {
            assert_eq!(auth.session_ids(), Vec::<SessionId>::new());
            assert_eq!(
                auth.authenticate_bound_session(&issued.bearer_token, &bound.ws_binding_token, now),
                Err(AuthError::UnauthorizedSession)
            );
        })
        .await;
    for command in [
        CoreCommand::IssuePcPairingCode {
            session_id: id.clone(),
        },
        CoreCommand::ResetPcAccessTransport {
            session_id: id.clone(),
        },
    ] {
        assert!(matches!(
            restarted.execute_phone_command(command).await,
            Err(ZeexError::PermissionDenied { .. })
        ));
    }
    let cli = SessionId::new("cli")?;
    restarted
        .with_runtime_mut(|rt| {
            rt.sessions_mut()
                .create_session(cli.clone(), ClientKind::Cli)
        })
        .await?;
    assert!(matches!(
        restarted
            .execute_phone_command(CoreCommand::ListPcSessions {
                session_id: cli.clone()
            })
            .await,
        Err(ZeexError::PermissionDenied { .. })
    ));
    let phone = SessionId::new("phone")?;
    restarted
        .execute_phone_command(CoreCommand::OpenTab {
            session_id: phone.clone(),
            path: String::new(),
        })
        .await?;
    restarted.revoke_all_sessions().await;
    restarted
        .with_runtime(|rt| {
            assert_eq!(
                rt.sessions().list_session_ids(),
                vec![cli.clone(), phone.clone()]
            );
            assert_eq!(rt.sessions().client_kind(&cli), Ok(ClientKind::Cli));
            assert_eq!(rt.sessions().client_kind(&phone), Ok(ClientKind::Android));
        })
        .await;
    Ok(())
}

async fn assert_last_tab_replaced(
    server: &PcAccessServer,
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    issued: &IssuedPcSession,
    bound: &WsBoundHandshake,
) -> TestResult {
    let initial_snapshot = server
        .with_runtime(|runtime| {
            runtime
                .sessions()
                .session_snapshot(&issued.summary.session_id)
        })
        .await?;
    assert_eq!(initial_snapshot.client_kind, ClientKind::PcNative);
    assert_eq!(initial_snapshot.tabs.len(), 1);
    let (status, _, response): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        client_config,
        "/api/commands",
        Some(&issued.bearer_token),
        Some(&bound.ws_binding_token),
        &CoreCommand::CloseTab {
            session_id: bound.session_id.clone(),
            tab_id: initial_snapshot.active_tab_id.clone(),
        },
    )
    .await?;
    assert_eq!(status, 200);
    let closed = response.ok_or("missing CloseTab event")?;
    assert_eq!(closed.contract_version, ContractVersion::current());
    assert_eq!(
        closed.data,
        CoreEvent::TabClosed {
            session_id: bound.session_id.clone(),
            tab_id: initial_snapshot.active_tab_id.clone(),
        }
    );
    let replacement = server
        .with_runtime(|runtime| runtime.sessions().session_snapshot(&bound.session_id))
        .await?;
    assert_eq!(replacement.tabs.len(), 1);
    assert_ne!(replacement.active_tab_id, initial_snapshot.active_tab_id);
    assert_eq!(
        replacement
            .active_tab()
            .ok_or("missing replacement tab")?
            .current_path,
        ""
    );
    Ok(())
}

#[tokio::test]
async fn live_https_closing_last_folder_tab_keeps_access_until_ws_disconnects() -> TestResult {
    let state_dir = TempTestDir::create("live-qr-state")?;
    let storage_dir = TempTestDir::create("live-qr-storage")?;
    fs::create_dir_all(storage_dir.path().join("notes"))?;
    fs::write(storage_dir.path().join("notes").join("hello.txt"), b"hello")?;

    let server = PcAccessServer::with_state_and_storage_dir(state_dir.path(), storage_dir.path())?;
    let network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50))],
    )?;
    let _ = server.enable_with_ephemeral_port(network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let client_config = build_tls_client(server.ca_cert_der().await)?;
    let phone_session = SessionId::new("android-phone")?;

    let issued = pair_live_qr_over_https(
        &server,
        addr,
        Arc::clone(&client_config),
        &phone_session,
        "Work PC",
        Some("Approved Desktop Client"),
    )
    .await?;
    assert_eq!(issued.summary.client_label, "Approved Desktop Client");
    assert!(!issued.summary.ws_connected);

    let (mut ws, bound) =
        connect_and_bind_ws(addr, Arc::clone(&client_config), &issued.bearer_token).await?;
    assert_eq!(bound.session_id, issued.summary.session_id);
    assert_ne!(bound.connection_id.as_str(), "");
    assert_eq!(bound.heartbeat_timeout_secs, DEFAULT_HEARTBEAT_TIMEOUT_SECS);

    assert_last_tab_replaced(&server, addr, Arc::clone(&client_config), &issued, &bound).await?;

    let status_resp = send_https_request(
        addr,
        Arc::clone(&client_config),
        "GET",
        "/api/session/status",
        Some(&issued.bearer_token),
        Some(&bound.ws_binding_token),
        None,
    )
    .await?;
    assert_eq!(status_resp.status, 200);
    let status_env: ApiEnvelope<PcSessionSummary> = serde_json::from_str(&status_resp.body)?;
    assert!(status_env.data.ws_connected);

    ws.send_text("{\"type\":\"ping\"}").await?;
    let pong = ws.read_frame(Duration::from_secs(2)).await?;
    assert!(matches!(pong, Some(WsFrame::Text(text)) if text.contains("\"type\":\"pong\"")));

    let download_token = assert_live_pc_commands_and_guards(
        addr,
        Arc::clone(&client_config),
        &issued,
        &bound.ws_binding_token,
        &phone_session,
    )
    .await?;

    assert_second_client_ws_conflict(addr, Arc::clone(&client_config), &issued.bearer_token)
        .await?;

    ws.send_text("{\"type\":\"heartbeat\"}").await?;
    let still_alive_pong = ws.read_frame(Duration::from_secs(2)).await?;
    assert!(matches!(
        still_alive_pong,
        Some(WsFrame::Text(text)) if text.contains("\"type\":\"pong\"")
    ));

    ws.send_close().await?;
    drop(ws);

    wait_until_session_removed(&server, &issued.summary.session_id).await?;
    assert_closed_session_rejected(
        &server,
        addr,
        client_config,
        &issued,
        &bound.ws_binding_token,
        &download_token,
    )
    .await?;

    let _ = server.disable().await;
    Ok(())
}

async fn assert_live_code_rate_limit_lockout(
    network: NetworkIdentity,
    phone_session: &SessionId,
) -> TestResult {
    let lockout_state = TempTestDir::create("live-code-lockout-state")?;
    let lockout_storage = TempTestDir::create("live-code-lockout-storage")?;
    let lockout_config = AuthConfig {
        rate_limit_max_failures: 3,
        rate_limit_global_max_failures: 3,
        ..AuthConfig::secure_default()
    };
    let lockout_server = PcAccessServer::with_state_storage_and_auth_config(
        lockout_state.path(),
        lockout_storage.path(),
        lockout_config,
    )?;
    let _ = lockout_server.enable_with_ephemeral_port(network).await?;
    let lockout_addr = lockout_server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let lockout_tls = build_tls_client(lockout_server.ca_cert_der().await)?;

    let CoreEvent::PcPairingCodeIssued {
        pairing_code: first_code,
        ..
    } = lockout_server
        .execute_phone_command(CoreCommand::IssuePcPairingCode {
            session_id: phone_session.clone(),
        })
        .await?
    else {
        return Err("expected PcPairingCodeIssued".into());
    };
    let CoreEvent::PcPairingCodeIssued {
        pairing_code: rotated_code,
        ..
    } = lockout_server
        .execute_phone_command(CoreCommand::IssuePcPairingCode {
            session_id: phone_session.clone(),
        })
        .await?
    else {
        return Err("expected rotated PcPairingCodeIssued".into());
    };

    let wrong_code = alternate_code(&rotated_code.code, "00000000", "00000000");
    for candidate in [first_code.code.as_str(), wrong_code, wrong_code] {
        let (status, _, _): (_, _, Option<ApiEnvelope<IssuedPcSession>>) = post_json(
            lockout_addr,
            Arc::clone(&lockout_tls),
            "/api/auth/code/exchange",
            None,
            None,
            &ExchangePairingCodeRequest {
                code: candidate.to_owned(),
                client_label: Some(String::from("Bad Attempt")),
            },
        )
        .await?;
        assert_eq!(status, 401);
    }

    let (locked_status, locked_headers, _): (_, _, Option<ApiEnvelope<IssuedPcSession>>) =
        post_json(
            lockout_addr,
            lockout_tls,
            "/api/auth/code/exchange",
            None,
            None,
            &ExchangePairingCodeRequest {
                code: rotated_code.code,
                client_label: Some(String::from("Valid After Lockout")),
            },
        )
        .await?;
    assert_eq!(locked_status, 429);
    assert!(locked_headers.to_ascii_lowercase().contains("retry-after:"));
    let _ = lockout_server.disable().await;
    Ok(())
}

#[tokio::test]
async fn live_https_one_time_code_exchange_rate_limit_lockout_and_ws_session() -> TestResult {
    let network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 51))],
    )?;
    let phone_session = SessionId::new("android-phone")?;
    assert_live_code_rate_limit_lockout(network.clone(), &phone_session).await?;

    let clean_state = TempTestDir::create("live-code-clean-state")?;
    let clean_storage = TempTestDir::create("live-code-clean-storage")?;
    let server =
        PcAccessServer::with_state_and_storage_dir(clean_state.path(), clean_storage.path())?;
    let _ = server.enable_with_ephemeral_port(network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let tls_client = build_tls_client(server.ca_cert_der().await)?;

    let CoreEvent::PcPairingCodeIssued { pairing_code, .. } = server
        .execute_phone_command(CoreCommand::IssuePcPairingCode {
            session_id: phone_session,
        })
        .await?
    else {
        return Err("expected PcPairingCodeIssued on clean server".into());
    };

    let exchange_body = serde_json::to_string(&ExchangePairingCodeRequest {
        code: pairing_code.code.clone(),
        client_label: None,
    })?;
    let exchange_resp = send_https_request(
        addr,
        Arc::clone(&tls_client),
        "POST",
        "/api/auth/code/exchange",
        None,
        None,
        Some(&exchange_body),
    )
    .await?;
    assert_eq!(exchange_resp.status, 200);
    assert!(!exchange_resp.body.contains("wsBindingToken"));
    assert!(!exchange_resp.body.contains("zx_wsb_"));
    let exchange_env: ApiEnvelope<IssuedPcSession> = serde_json::from_str(&exchange_resp.body)?;
    let issued = exchange_env.data;
    assert_eq!(issued.summary.client_label, "ZeEx PC");

    let (replay_status, _, _): (_, _, Option<ApiEnvelope<IssuedPcSession>>) = post_json(
        addr,
        Arc::clone(&tls_client),
        "/api/auth/code/exchange",
        None,
        None,
        &ExchangePairingCodeRequest {
            code: pairing_code.code,
            client_label: Some(String::from("Replay Client")),
        },
    )
    .await?;
    assert_eq!(replay_status, 401);

    let WsConnectOutcome::Connected(mut ws) = connect_wss(
        addr,
        tls_client,
        &format!("/api/ws?token={}", issued.bearer_token),
        None,
    )
    .await?
    else {
        return Err("expected query-token WS upgrade to succeed".into());
    };
    let bound = ws.read_session_bound(Duration::from_secs(2)).await?;
    assert_eq!(bound.session_id, issued.summary.session_id);
    ws.send_text("{\"type\":\"ping\"}").await?;
    let pong = ws.read_frame(Duration::from_secs(2)).await?;
    assert!(matches!(pong, Some(WsFrame::Text(text)) if text.contains("\"type\":\"pong\"")));

    ws.send_close().await?;
    drop(ws);
    wait_until_session_removed(&server, &issued.summary.session_id).await?;

    let _ = server.disable().await;
    Ok(())
}

struct ConnectedPcClient {
    session: IssuedPcSession,
    ws_binding_token: String,
    ws: LiveWsClient,
}

async fn setup_two_connected_pc_sessions(
    server: &PcAccessServer,
    addr: SocketAddr,
    tls_client: Arc<ClientConfig>,
    phone_session: &SessionId,
) -> Result<(ConnectedPcClient, ConnectedPcClient), Box<dyn Error>> {
    let pc_a = pair_live_qr_over_https(
        server,
        addr,
        Arc::clone(&tls_client),
        phone_session,
        "PC Client A",
        None,
    )
    .await?;
    let CoreEvent::PcPairingCodeIssued { pairing_code, .. } = server
        .execute_phone_command(CoreCommand::IssuePcPairingCode {
            session_id: phone_session.clone(),
        })
        .await?
    else {
        return Err("expected PcPairingCodeIssued for PC Client B".into());
    };
    let (_, _, pc_b_env): (_, _, Option<ApiEnvelope<IssuedPcSession>>) = post_json(
        addr,
        Arc::clone(&tls_client),
        "/api/auth/code/exchange",
        None,
        None,
        &ExchangePairingCodeRequest {
            code: pairing_code.code,
            client_label: Some(String::from("PC Client B")),
        },
    )
    .await?;
    let pc_b = pc_b_env.ok_or("missing PC Client B session")?.data;

    let WsConnectOutcome::Connected(mut ws_a) = connect_wss(
        addr,
        Arc::clone(&tls_client),
        "/api/ws",
        Some(&pc_a.bearer_token),
    )
    .await?
    else {
        return Err("expected PC Client A WS connect".into());
    };
    let bound_a = ws_a.read_session_bound(Duration::from_secs(2)).await?;
    let WsConnectOutcome::Connected(mut ws_b) =
        connect_wss(addr, tls_client, "/api/ws", Some(&pc_b.bearer_token)).await?
    else {
        return Err("expected PC Client B WS connect".into());
    };
    let bound_b = ws_b.read_session_bound(Duration::from_secs(2)).await?;
    Ok((
        ConnectedPcClient {
            session: pc_a,
            ws_binding_token: bound_a.ws_binding_token,
            ws: *ws_a,
        },
        ConnectedPcClient {
            session: pc_b,
            ws_binding_token: bound_b.ws_binding_token,
            ws: *ws_b,
        },
    ))
}

async fn assert_single_and_bulk_revocation(
    server: &PcAccessServer,
    addr: SocketAddr,
    tls_client: Arc<ClientConfig>,
    phone_session: &SessionId,
    client_a: &mut ConnectedPcClient,
    dl_a: &IssuedDownloadToken,
    client_b: &mut ConnectedPcClient,
) -> TestResult {
    let CoreEvent::PcSessionRevoked { revoked, .. } = server
        .execute_phone_command(CoreCommand::RevokePcSession {
            session_id: phone_session.clone(),
            target_session_id: client_a.session.summary.session_id.clone(),
        })
        .await?
    else {
        return Err("expected PcSessionRevoked".into());
    };
    assert!(revoked);

    let close_a = wait_for_ws_close_frame(&mut client_a.ws, Duration::from_secs(2)).await?;
    assert_eq!(close_a, Some((4000, String::from("session revoked"))));

    let status_a = send_https_request(
        addr,
        Arc::clone(&tls_client),
        "GET",
        "/api/session/status",
        Some(&client_a.session.bearer_token),
        Some(&client_a.ws_binding_token),
        None,
    )
    .await?;
    assert_eq!(status_a.status, 401);
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::pending_conflict_count)
            .await,
        0
    );
    assert!(
        server
            .with_runtime(|runtime| runtime
                .sessions()
                .session_snapshot(&client_a.session.summary.session_id))
            .await
            .is_err()
    );
    assert_eq!(
        server
            .with_auth_mut(|auth| {
                auth.consume_download_token(
                    &dl_a.token,
                    "src/doc.txt",
                    false,
                    PcAccessServer::now_unix_secs(),
                )
            })
            .await,
        Err(AuthError::InvalidDownloadToken)
    );

    client_b.ws.send_text("{\"type\":\"ping\"}").await?;
    let pong_b = client_b.ws.read_frame(Duration::from_secs(2)).await?;
    assert!(matches!(pong_b, Some(WsFrame::Text(text)) if text.contains("\"type\":\"pong\"")));

    let CoreEvent::AllPcSessionsRevoked {
        revoked_session_ids,
        ..
    } = server
        .execute_phone_command(CoreCommand::RevokeAllPcSessions {
            session_id: phone_session.clone(),
        })
        .await?
    else {
        return Err("expected AllPcSessionsRevoked".into());
    };
    assert_eq!(
        revoked_session_ids,
        vec![client_b.session.summary.session_id.clone()]
    );

    let close_b = wait_for_ws_close_frame(&mut client_b.ws, Duration::from_secs(2)).await?;
    assert_eq!(close_b, Some((4000, String::from("session revoked"))));

    let status_b = send_https_request(
        addr,
        tls_client,
        "GET",
        "/api/session/status",
        Some(&client_b.session.bearer_token),
        Some(&client_b.ws_binding_token),
        None,
    )
    .await?;
    assert_eq!(status_b.status, 401);
    assert!(
        server
            .with_runtime(|runtime| runtime
                .sessions()
                .session_snapshot(&client_b.session.summary.session_id))
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn live_https_phone_revocation_immediately_closes_ws_rejects_http_and_wipes_core_session()
-> TestResult {
    let state_dir = TempTestDir::create("live-revoke-state")?;
    let storage_dir = TempTestDir::create("live-revoke-storage")?;
    fs::create_dir_all(storage_dir.path().join("src"))?;
    fs::create_dir_all(storage_dir.path().join("dst"))?;
    fs::write(storage_dir.path().join("src").join("doc.txt"), b"new")?;
    fs::write(storage_dir.path().join("dst").join("doc.txt"), b"old")?;

    let server = PcAccessServer::with_state_and_storage_dir(state_dir.path(), storage_dir.path())?;
    let network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 52))],
    )?;
    let _ = server.enable_with_ephemeral_port(network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let tls_client = build_tls_client(server.ca_cert_der().await)?;
    let phone_session = SessionId::new("android-phone")?;

    let (mut client_a, mut client_b) =
        setup_two_connected_pc_sessions(&server, addr, Arc::clone(&tls_client), &phone_session)
            .await?;

    let (conflict_status, _, conflict_env): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        Arc::clone(&tls_client),
        "/api/commands",
        Some(&client_a.session.bearer_token),
        Some(&client_a.ws_binding_token),
        &CoreCommand::CopyEntries {
            session_id: client_a.session.summary.session_id.clone(),
            sources: vec![String::from("src/doc.txt")],
            destination_dir: String::from("dst"),
            conflict_resolution: None,
        },
    )
    .await?;
    assert_eq!(conflict_status, 200);
    assert!(matches!(
        conflict_env.ok_or("missing ConflictRequired")?.data,
        CoreEvent::ConflictRequired { .. }
    ));
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::pending_conflict_count)
            .await,
        1
    );

    let (_, _, dl_a_env): (_, _, Option<ApiEnvelope<IssuedDownloadToken>>) = post_json(
        addr,
        Arc::clone(&tls_client),
        "/api/auth/download-token",
        Some(&client_a.session.bearer_token),
        Some(&client_a.ws_binding_token),
        &IssueDownloadTokenRequest {
            relative_path: String::from("src/doc.txt"),
            is_directory: false,
        },
    )
    .await?;
    let dl_a = dl_a_env
        .ok_or("missing download token for PC Client A")?
        .data;

    let CoreEvent::PcSessionsListed { sessions, .. } = server
        .execute_phone_command(CoreCommand::ListPcSessions {
            session_id: phone_session.clone(),
        })
        .await?
    else {
        return Err("expected PcSessionsListed".into());
    };
    assert_eq!(sessions.len(), 2);
    assert!(sessions.iter().all(|session| session.ws_connected));

    let pc_self_revoke = server
        .execute_phone_command(CoreCommand::RevokeAllPcSessions {
            session_id: client_a.session.summary.session_id.clone(),
        })
        .await;
    assert!(matches!(
        pc_self_revoke,
        Err(ZeexError::PermissionDenied { .. })
    ));

    assert_single_and_bulk_revocation(
        &server,
        addr,
        tls_client,
        &phone_session,
        &mut client_a,
        &dl_a,
        &mut client_b,
    )
    .await?;

    let _ = server.disable().await;
    Ok(())
}

#[tokio::test]
async fn live_https_ws_heartbeat_timeout_and_unbound_initial_timeout_terminate_sessions()
-> TestResult {
    let state_dir = TempTestDir::create("live-timeout-state")?;
    let storage_dir = TempTestDir::create("live-timeout-storage")?;
    let short_config = AuthConfig {
        initial_ws_connect_timeout_secs: 1,
        heartbeat_timeout_secs: 2,
        ..AuthConfig::secure_default()
    };
    let server = PcAccessServer::with_state_storage_and_auth_config(
        state_dir.path(),
        storage_dir.path(),
        short_config,
    )?;
    let network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 53))],
    )?;
    let _ = server.enable_with_ephemeral_port(network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let tls_client = build_tls_client(server.ca_cert_der().await)?;
    let phone_session = SessionId::new("android-phone")?;

    let unbound = pair_live_qr_over_https(
        &server,
        addr,
        Arc::clone(&tls_client),
        &phone_session,
        "Unbound Client",
        None,
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(2_200)).await;
    let unbound_status = send_https_request(
        addr,
        Arc::clone(&tls_client),
        "GET",
        "/api/session/status",
        Some(&unbound.bearer_token),
        None,
        None,
    )
    .await?;
    assert_eq!(unbound_status.status, 401);
    wait_until_session_removed(&server, &unbound.summary.session_id).await?;

    let silent = pair_live_qr_over_https(
        &server,
        addr,
        Arc::clone(&tls_client),
        &phone_session,
        "Silent Client",
        None,
    )
    .await?;
    let WsConnectOutcome::Connected(mut ws_silent) = connect_wss(
        addr,
        Arc::clone(&tls_client),
        "/api/ws",
        Some(&silent.bearer_token),
    )
    .await?
    else {
        return Err("expected silent client WS connect".into());
    };
    let silent_bound = ws_silent.read_session_bound(Duration::from_secs(2)).await?;
    assert_eq!(silent_bound.heartbeat_timeout_secs, 2);

    let close_info = wait_for_ws_close_frame(&mut ws_silent, Duration::from_secs(5)).await?;
    assert_eq!(close_info, Some((4001, String::from("session expired"))));
    wait_until_session_removed(&server, &silent.summary.session_id).await?;

    let silent_status = send_https_request(
        addr,
        Arc::clone(&tls_client),
        "GET",
        "/api/session/status",
        Some(&silent.bearer_token),
        Some(&silent_bound.ws_binding_token),
        None,
    )
    .await?;
    assert_eq!(silent_status.status, 401);

    let _ = server.disable().await;
    Ok(())
}

#[tokio::test]
async fn live_https_concurrent_ws_upgrades_bind_exclusively_to_single_client() -> TestResult {
    let state_dir = TempTestDir::create("live-race-state")?;
    let storage_dir = TempTestDir::create("live-race-storage")?;
    let server = PcAccessServer::with_state_and_storage_dir(state_dir.path(), storage_dir.path())?;
    let network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 54))],
    )?;
    let _ = server.enable_with_ephemeral_port(network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let tls_client = build_tls_client(server.ca_cert_der().await)?;
    let phone_session = SessionId::new("android-phone")?;

    let issued = pair_live_qr_over_https(
        &server,
        addr,
        Arc::clone(&tls_client),
        &phone_session,
        "Concurrent Client",
        None,
    )
    .await?;

    let (r1, r2, r3, r4) = tokio::join!(
        connect_wss(
            addr,
            Arc::clone(&tls_client),
            "/api/ws",
            Some(&issued.bearer_token),
        ),
        connect_wss(
            addr,
            Arc::clone(&tls_client),
            "/api/ws",
            Some(&issued.bearer_token),
        ),
        connect_wss(
            addr,
            Arc::clone(&tls_client),
            "/api/ws",
            Some(&issued.bearer_token),
        ),
        connect_wss(
            addr,
            Arc::clone(&tls_client),
            "/api/ws",
            Some(&issued.bearer_token),
        ),
    );

    let mut winner: Option<Box<LiveWsClient>> = None;
    let mut conflict_count = 0_usize;
    for outcome in [r1?, r2?, r3?, r4?] {
        match outcome {
            WsConnectOutcome::Connected(client) => {
                assert!(
                    winner.is_none(),
                    "at most one concurrent WebSocket upgrade may bind a PC session"
                );
                winner = Some(client);
            }
            WsConnectOutcome::Rejected { status, body } => {
                assert_eq!(status, 409);
                let err: ApiEnvelope<ApiErrorResponse> = serde_json::from_str(&body)?;
                assert_eq!(err.data.code, "session_already_bound");
                conflict_count += 1;
            }
        }
    }
    assert_eq!(conflict_count, 3);
    let mut winning_ws = winner.ok_or("expected one concurrent WebSocket upgrade to succeed")?;
    let winning_bound = winning_ws
        .read_session_bound(Duration::from_secs(2))
        .await?;
    assert_eq!(winning_bound.session_id, issued.summary.session_id);

    winning_ws.send_text("{\"type\":\"ping\"}").await?;
    let pong = winning_ws.read_frame(Duration::from_secs(2)).await?;
    assert!(matches!(pong, Some(WsFrame::Text(text)) if text.contains("\"type\":\"pong\"")));

    winning_ws.send_close().await?;
    drop(winning_ws);
    wait_until_session_removed(&server, &issued.summary.session_id).await?;

    let post_close = connect_wss(addr, tls_client, "/api/ws", Some(&issued.bearer_token)).await?;
    assert!(matches!(
        post_close,
        WsConnectOutcome::Rejected { status: 401, .. }
    ));

    let _ = server.disable().await;
    Ok(())
}

fn assert_http_error_code(
    resp: &HttpResponse,
    expected_status: u16,
    expected_code: &str,
) -> TestResult {
    assert_eq!(resp.status, expected_status);
    let err: ApiEnvelope<ApiErrorResponse> = serde_json::from_str(&resp.body)?;
    assert_eq!(err.data.code, expected_code);
    Ok(())
}

async fn assert_pre_ws_http_rejected(
    server: &PcAccessServer,
    addr: SocketAddr,
    tls_client: Arc<ClientConfig>,
    issued: &IssuedPcSession,
) -> TestResult {
    let status_resp = send_https_request(
        addr,
        Arc::clone(&tls_client),
        "GET",
        "/api/session/status",
        Some(&issued.bearer_token),
        None,
        None,
    )
    .await?;
    assert_http_error_code(&status_resp, 403, "session_ws_not_bound")?;

    let open_tab_body = serde_json::to_string(&CoreCommand::OpenTab {
        session_id: issued.summary.session_id.clone(),
        path: String::from("notes"),
    })?;
    let cmd_resp = send_https_request(
        addr,
        Arc::clone(&tls_client),
        "POST",
        "/api/commands",
        Some(&issued.bearer_token),
        None,
        Some(&open_tab_body),
    )
    .await?;
    assert_http_error_code(&cmd_resp, 403, "session_ws_not_bound")?;

    let dl_body = serde_json::to_string(&IssueDownloadTokenRequest {
        relative_path: String::from("notes/hello.txt"),
        is_directory: false,
    })?;
    let dl_resp = send_https_request(
        addr,
        tls_client,
        "POST",
        "/api/auth/download-token",
        Some(&issued.bearer_token),
        None,
        Some(&dl_body),
    )
    .await?;
    assert_http_error_code(&dl_resp, 403, "session_ws_not_bound")?;

    let snapshot = server
        .with_runtime(|runtime| {
            runtime
                .sessions()
                .session_snapshot(&issued.summary.session_id)
        })
        .await?;
    assert_eq!(snapshot.tabs.len(), 1);
    assert_eq!(
        server
            .with_auth(|auth| auth.active_download_token_count(PcAccessServer::now_unix_secs()))
            .await,
        0
    );
    Ok(())
}

async fn assert_client_b_http_hijack_rejected(
    server: &PcAccessServer,
    addr: SocketAddr,
    tls_client: Arc<ClientConfig>,
    client_a: &IssuedPcSession,
    other_session_binding: &str,
    expected_tabs: usize,
    expected_dl_count: usize,
) -> TestResult {
    let open_tab_body = serde_json::to_string(&CoreCommand::OpenTab {
        session_id: client_a.summary.session_id.clone(),
        path: String::from("notes"),
    })?;
    let dl_body = serde_json::to_string(&IssueDownloadTokenRequest {
        relative_path: String::from("notes/hello.txt"),
        is_directory: false,
    })?;

    for bad_binding in [
        None,
        Some("zx_wsb_forged_token"),
        Some(other_session_binding),
    ] {
        let cmd_resp = send_https_request(
            addr,
            Arc::clone(&tls_client),
            "POST",
            "/api/commands",
            Some(&client_a.bearer_token),
            bad_binding,
            Some(&open_tab_body),
        )
        .await?;
        assert_http_error_code(&cmd_resp, 403, "invalid_ws_binding")?;

        let dl_resp = send_https_request(
            addr,
            Arc::clone(&tls_client),
            "POST",
            "/api/auth/download-token",
            Some(&client_a.bearer_token),
            bad_binding,
            Some(&dl_body),
        )
        .await?;
        assert_http_error_code(&dl_resp, 403, "invalid_ws_binding")?;

        let status_resp = send_https_request(
            addr,
            Arc::clone(&tls_client),
            "GET",
            "/api/session/status",
            Some(&client_a.bearer_token),
            bad_binding,
            None,
        )
        .await?;
        assert_http_error_code(&status_resp, 403, "invalid_ws_binding")?;
    }

    let snapshot = server
        .with_runtime(|runtime| {
            runtime
                .sessions()
                .session_snapshot(&client_a.summary.session_id)
        })
        .await?;
    assert_eq!(snapshot.tabs.len(), expected_tabs);
    assert_eq!(
        server
            .with_auth(|auth| auth.active_download_token_count(PcAccessServer::now_unix_secs()))
            .await,
        expected_dl_count
    );
    Ok(())
}

async fn execute_client_a_bound_actions(
    addr: SocketAddr,
    tls_client: Arc<ClientConfig>,
    client_a: &IssuedPcSession,
    ws_binding_token: &str,
) -> Result<IssuedDownloadToken, Box<dyn Error>> {
    let (open_status, _, open_env): (_, _, Option<ApiEnvelope<CoreEvent>>) = post_json(
        addr,
        Arc::clone(&tls_client),
        "/api/commands",
        Some(&client_a.bearer_token),
        Some(ws_binding_token),
        &CoreCommand::OpenTab {
            session_id: client_a.summary.session_id.clone(),
            path: String::from("notes"),
        },
    )
    .await?;
    assert_eq!(open_status, 200);
    assert!(matches!(
        open_env.ok_or("missing Client A TabOpened")?.data,
        CoreEvent::TabOpened { .. }
    ));

    let (dl_status, _, dl_env): (_, _, Option<ApiEnvelope<IssuedDownloadToken>>) = post_json(
        addr,
        tls_client,
        "/api/auth/download-token",
        Some(&client_a.bearer_token),
        Some(ws_binding_token),
        &IssueDownloadTokenRequest {
            relative_path: String::from("notes/hello.txt"),
            is_directory: false,
        },
    )
    .await?;
    assert_eq!(dl_status, 200);
    Ok(dl_env.ok_or("missing Client A download token")?.data)
}

#[tokio::test]
async fn live_https_second_client_cannot_reuse_session_over_http_without_active_ws_binding()
-> TestResult {
    let state_dir = TempTestDir::create("live-ws-binding-state")?;
    let storage_dir = TempTestDir::create("live-ws-binding-storage")?;
    fs::create_dir_all(storage_dir.path().join("notes"))?;
    fs::write(storage_dir.path().join("notes").join("hello.txt"), b"hello")?;

    let server = PcAccessServer::with_state_and_storage_dir(state_dir.path(), storage_dir.path())?;
    let network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 55))],
    )?;
    let _ = server.enable_with_ephemeral_port(network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let tls_client = build_tls_client(server.ca_cert_der().await)?;
    let phone_session = SessionId::new("android-phone")?;

    let client_a = pair_live_qr_over_https(
        &server,
        addr,
        Arc::clone(&tls_client),
        &phone_session,
        "Client A",
        None,
    )
    .await?;
    assert_pre_ws_http_rejected(&server, addr, Arc::clone(&tls_client), &client_a).await?;

    let (mut ws_a, bound_a) =
        connect_and_bind_ws(addr, Arc::clone(&tls_client), &client_a.bearer_token).await?;
    assert_eq!(bound_a.session_id, client_a.summary.session_id);
    let dl_a = execute_client_a_bound_actions(
        addr,
        Arc::clone(&tls_client),
        &client_a,
        &bound_a.ws_binding_token,
    )
    .await?;

    let client_c = pair_live_qr_over_https(
        &server,
        addr,
        Arc::clone(&tls_client),
        &phone_session,
        "Client C",
        None,
    )
    .await?;
    let (mut ws_c, bound_c) =
        connect_and_bind_ws(addr, Arc::clone(&tls_client), &client_c.bearer_token).await?;

    assert_second_client_ws_conflict(addr, Arc::clone(&tls_client), &client_a.bearer_token).await?;
    assert_client_b_http_hijack_rejected(
        &server,
        addr,
        Arc::clone(&tls_client),
        &client_a,
        &bound_c.ws_binding_token,
        2,
        1,
    )
    .await?;

    ws_a.send_close().await?;
    drop(ws_a);
    wait_until_session_removed(&server, &client_a.summary.session_id).await?;
    assert_closed_session_rejected(
        &server,
        addr,
        Arc::clone(&tls_client),
        &client_a,
        &bound_a.ws_binding_token,
        &dl_a,
    )
    .await?;

    ws_c.send_close().await?;
    drop(ws_c);
    let _ = server.disable().await;
    Ok(())
}

#[tokio::test]
async fn live_folder_upload_enforces_auth_media_type_framing_and_confined_paths() -> TestResult {
    use zeex_protocol::{FILE_UPLOAD_MEDIA_TYPE, FOLDER_UPLOAD_MEDIA_TYPE, FOLDER_UPLOAD_PATH};
    let temp = TempTestDir::create("folder-upload-auth")?;
    let storage = temp.path().join("storage");
    fs::create_dir(&storage)?;
    let server = PcAccessServer::with_state_and_storage_dir(temp.path().join("state"), &storage)?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:upload-auth",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 51))],
        )?)
        .await?;
    let addr = server.local_addr().await.ok_or("missing listener")?;
    let tls = build_tls_client(server.ca_cert_der().await)?;
    let phone = SessionId::new("android-phone")?;
    let issued =
        pair_live_qr_over_https(&server, addr, tls.clone(), &phone, "uploader", None).await?;
    let (_ws, bound) = connect_and_bind_ws(addr, tls.clone(), &issued.bearer_token).await?;
    let auth = format!(
        "Authorization: Bearer {}\r\n{WS_BINDING_HEADER_NAME}: {}\r\n",
        issued.bearer_token, bound.ws_binding_token
    );
    let send = async |headers: &str, body: &str| {
        let raw = format!(
            "POST {FOLDER_UPLOAD_PATH} HTTP/1.1\r\nHost: {addr}\r\n{headers}Connection: close\r\n\r\n{body}"
        );
        send_raw_https(addr, tls.clone(), &raw).await
    };
    assert_eq!(
        send(
            &format!("Content-Type: {FOLDER_UPLOAD_MEDIA_TYPE}\r\nContent-Length: 0\r\n"),
            ""
        )
        .await?
        .status,
        401
    );
    assert_eq!(
        send(
            &format!("{auth}Content-Type: {FILE_UPLOAD_MEDIA_TYPE}\r\nContent-Length: 0\r\n"),
            ""
        )
        .await?
        .status,
        415
    );
    assert_eq!(
        send(
            &format!("{auth}Content-Type: {FOLDER_UPLOAD_MEDIA_TYPE}\r\n"),
            ""
        )
        .await?
        .status,
        400
    );
    let traversal_entry = "{\"type\":\"file\",\"path\":\"../escape\",\"sizeBytes\":0}\n";
    let traversal_body = format!(
        "{{\"destination\":\"bad\",\"sizeBytes\":{}}}\n{traversal_entry}",
        traversal_entry.len()
    );
    assert_eq!(
        send(
            &format!(
                "{auth}Content-Type: {FOLDER_UPLOAD_MEDIA_TYPE}\r\nContent-Length: {}\r\n",
                traversal_body.len()
            ),
            &traversal_body
        )
        .await?
        .status,
        400
    );
    let empty_body = "{\"destination\":\"empty\",\"sizeBytes\":0}\n";
    assert_eq!(
        send(
            &format!(
                "{auth}Content-Type: {FOLDER_UPLOAD_MEDIA_TYPE}\r\nContent-Length: {}\r\n",
                empty_body.len()
            ),
            empty_body
        )
        .await?
        .status,
        200
    );
    assert!(storage.join("empty").is_dir());
    assert!(!storage.join("bad").exists());
    server.disable().await;
    Ok(())
}
