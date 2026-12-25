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
use zeex_core::{CoreCommand, CoreEvent, SessionId, TransportSecurityMode};
use zeex_protocol::{
    PAIRING_CHALLENGE_PATH, PAIRING_CLAIM_PATH, PAIRING_REVEAL_PATH, PairingChallengeCreated,
    PairingChallengeKind, PairingChallengeRevealed, PairingClaimOutcome,
    compute_sas_client_commit_hex, derive_sas_verification_code, encode_hex_lower, parse_nonce_128,
};
use zeex_server::api::ApiEnvelope;
use zeex_server::auth::{IssuedPcSession, PcAuthManager, QrPairingPayload};
use zeex_server::server::{
    ClaimPairingChallengeRequest, CreatePairingChallengeRequest, PcAccessServer,
    RevealPairingChallengeRequest, WS_BINDING_HEADER_NAME, WsServerMessage,
};
use zeex_server::transport::default_crypto_provider;

pub(crate) type TestResult = Result<(), Box<dyn Error>>;
static AUTH_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    pub(crate) fn create(label: &str) -> Result<Self, Box<dyn Error>> {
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

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub(crate) fn build_tls_client(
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

pub(crate) struct HttpResponse {
    pub(crate) status: u16,
    pub(crate) headers: String,
    pub(crate) body: String,
}

pub(crate) async fn send_https_request(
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

pub(crate) async fn send_raw_https(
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

pub(crate) async fn post_json<Req: Serialize, Resp: DeserializeOwned>(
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
pub(crate) enum WsFrame {
    Text(String),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<(u16, String)>),
}

pub(crate) struct LiveWsClient {
    stream: TlsStream<TcpStream>,
    buffer: Vec<u8>,
}

pub(crate) enum WsConnectOutcome {
    Connected(Box<LiveWsClient>),
    Rejected { status: u16, body: String },
}

pub(crate) async fn connect_wss(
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

pub(crate) struct WsBoundHandshake {
    pub(crate) session_id: SessionId,
    pub(crate) connection_id: zeex_server::auth::WsConnectionId,
    pub(crate) ws_binding_token: String,
    pub(crate) heartbeat_timeout_secs: u64,
}

impl LiveWsClient {
    pub(crate) async fn read_session_bound(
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

    pub(crate) async fn send_text(&mut self, text: &str) -> Result<(), Box<dyn Error>> {
        self.send_masked_frame(0x1, text.as_bytes()).await
    }

    pub(crate) async fn send_close(&mut self) -> Result<(), Box<dyn Error>> {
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

    pub(crate) async fn read_frame(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<WsFrame>, Box<dyn Error>> {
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

pub(crate) async fn wait_for_ws_close_frame(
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

pub(crate) async fn wait_until_session_removed(
    server: &PcAccessServer,
    session_id: &SessionId,
) -> TestResult {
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

pub(crate) fn pair_via_qr(
    manager: &mut PcAuthManager,
    label: &str,
    mode: TransportSecurityMode,
    now_unix_secs: u64,
) -> Result<IssuedPcSession, Box<dyn Error>> {
    let cert = (mode == TransportSecurityMode::Tls).then_some([0x5a_u8; 32]);
    let created = manager.create_pairing_challenge(
        "127.0.0.1",
        PairingChallengeKind::Qr,
        label,
        mode,
        None,
        cert,
        now_unix_secs,
    )?;
    let nonce = created
        .verification_nonce
        .as_deref()
        .ok_or("missing QR verification nonce")?;
    let payload = QrPairingPayload::new(created.challenge_id.clone(), nonce.to_owned(), cert);
    let parsed = QrPairingPayload::parse(&payload.encode())?;
    manager.approve_pairing_challenge(
        &parsed.challenge_id,
        Some(&parsed.verification_nonce),
        parsed.cert_sha256.as_deref(),
        None,
        cert,
        now_unix_secs,
    )?;
    match manager.claim_pairing_challenge(
        "127.0.0.1",
        &created.challenge_id,
        &created.claim_secret,
        now_unix_secs,
    )? {
        PairingClaimOutcome::Approved(session) => Ok(session),
        other => Err(format!("expected approved QR claim, got {other:?}").into()),
    }
}

pub(crate) async fn pair_live_qr_over_https(
    server: &PcAccessServer,
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    phone_session_id: &SessionId,
    initial_label: &str,
    approved_label: Option<&str>,
) -> Result<IssuedPcSession, Box<dyn Error>> {
    let (status, _, created_env): (_, _, Option<ApiEnvelope<PairingChallengeCreated>>) = post_json(
        addr,
        Arc::clone(&client_config),
        PAIRING_CHALLENGE_PATH,
        None,
        None,
        &CreatePairingChallengeRequest {
            kind: PairingChallengeKind::Qr,
            client_label: Some(initial_label.to_owned()),
            client_commit: None,
        },
    )
    .await?;
    assert_eq!(status, 200);
    let created = created_env
        .ok_or("missing PairingChallengeCreated response")?
        .data;
    let nonce = created
        .verification_nonce
        .clone()
        .ok_or("missing QR verification nonce")?;
    let leaf = server.leaf_sha256_bytes().await.ok_or("missing leaf")?;
    let qr_payload = QrPairingPayload::new(created.challenge_id.clone(), nonce, Some(leaf));

    let (pending_status, _, pending_env): (_, _, Option<ApiEnvelope<PairingClaimOutcome>>) =
        post_json(
            addr,
            Arc::clone(&client_config),
            PAIRING_CLAIM_PATH,
            None,
            None,
            &ClaimPairingChallengeRequest {
                challenge_id: created.challenge_id.clone(),
                claim_secret: created.claim_secret.clone(),
            },
        )
        .await?;
    assert_eq!(pending_status, 200);
    assert_eq!(
        pending_env.ok_or("missing pending claim response")?.data,
        PairingClaimOutcome::Pending
    );

    let parsed = QrPairingPayload::parse(&qr_payload.encode())?;
    let approve_event = server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: phone_session_id.clone(),
            challenge_id: parsed.challenge_id,
            verification_nonce: Some(parsed.verification_nonce),
            observed_cert_sha256: parsed.cert_sha256,
            client_label: approved_label.map(ToOwned::to_owned),
        })
        .await?;
    assert!(matches!(
        approve_event,
        CoreEvent::PcPairingApproved {
            transport_mode: TransportSecurityMode::Tls,
            ..
        }
    ));

    let claim_body = serde_json::to_string(&ClaimPairingChallengeRequest {
        challenge_id: created.challenge_id,
        claim_secret: created.claim_secret,
    })?;
    let claim_resp = send_https_request(
        addr,
        client_config,
        "POST",
        PAIRING_CLAIM_PATH,
        None,
        None,
        Some(&claim_body),
    )
    .await?;
    assert_eq!(claim_resp.status, 200);
    assert!(!claim_resp.body.contains("wsBindingToken"));
    assert!(!claim_resp.body.contains("zx_wsb_"));
    let claim_env: ApiEnvelope<PairingClaimOutcome> = serde_json::from_str(&claim_resp.body)?;
    match claim_env.data {
        PairingClaimOutcome::Approved(issued) => Ok(issued),
        other => Err(format!("expected approved QR claim, got {other:?}").into()),
    }
}

pub(crate) async fn pair_live_manual_sas_over_https(
    server: &PcAccessServer,
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    phone_session_id: &SessionId,
    client_label: Option<&str>,
) -> Result<IssuedPcSession, Box<dyn Error>> {
    let leaf = server.leaf_sha256_bytes().await.ok_or("missing leaf")?;
    let client_nonce = [0x55_u8; 16];
    let commit = compute_sas_client_commit_hex(&client_nonce, &leaf);
    let (status, _, created_env): (_, _, Option<ApiEnvelope<PairingChallengeCreated>>) = post_json(
        addr,
        Arc::clone(&client_config),
        PAIRING_CHALLENGE_PATH,
        None,
        None,
        &CreatePairingChallengeRequest {
            kind: PairingChallengeKind::Manual,
            client_label: client_label.map(ToOwned::to_owned),
            client_commit: Some(commit),
        },
    )
    .await?;
    assert_eq!(status, 200);
    let created = created_env
        .ok_or("missing manual PairingChallengeCreated")?
        .data;
    let server_nonce = parse_nonce_128(
        "serverNonce",
        created
            .server_nonce
            .as_deref()
            .ok_or("missing serverNonce")?,
    )?;

    let (reveal_status, _, reveal_env): (_, _, Option<ApiEnvelope<PairingChallengeRevealed>>) =
        post_json(
            addr,
            Arc::clone(&client_config),
            PAIRING_REVEAL_PATH,
            None,
            None,
            &RevealPairingChallengeRequest {
                challenge_id: created.challenge_id.clone(),
                claim_secret: created.claim_secret.clone(),
                client_nonce: encode_hex_lower(&client_nonce),
            },
        )
        .await?;
    assert_eq!(reveal_status, 200);
    assert_eq!(
        reveal_env.ok_or("missing reveal")?.data.challenge_id,
        created.challenge_id
    );

    let expected_sas =
        derive_sas_verification_code(&created.challenge_id, &client_nonce, &server_nonce, &leaf);
    let CoreEvent::PendingPcPairingsListed { requests, .. } = server
        .execute_phone_command(CoreCommand::ListPendingPcPairings {
            session_id: phone_session_id.clone(),
        })
        .await?
    else {
        return Err("expected PendingPcPairingsListed".into());
    };
    assert_eq!(
        requests
            .iter()
            .find(|item| item.challenge_id == created.challenge_id)
            .and_then(|item| item.verification_code.as_deref()),
        Some(expected_sas.as_str())
    );

    server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: phone_session_id.clone(),
            challenge_id: created.challenge_id.clone(),
            verification_nonce: None,
            observed_cert_sha256: None,
            client_label: None,
        })
        .await?;

    let claim_body = serde_json::to_string(&ClaimPairingChallengeRequest {
        challenge_id: created.challenge_id,
        claim_secret: created.claim_secret,
    })?;
    let claim_resp = send_https_request(
        addr,
        client_config,
        "POST",
        PAIRING_CLAIM_PATH,
        None,
        None,
        Some(&claim_body),
    )
    .await?;
    assert_eq!(claim_resp.status, 200);
    assert!(!claim_resp.body.contains("wsBindingToken"));
    assert!(!claim_resp.body.contains("zx_wsb_"));
    let claim_env: ApiEnvelope<PairingClaimOutcome> = serde_json::from_str(&claim_resp.body)?;
    match claim_env.data {
        PairingClaimOutcome::Approved(issued) => Ok(issued),
        other => Err(format!("expected approved manual claim, got {other:?}").into()),
    }
}

pub(crate) async fn connect_and_bind_ws(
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
