use std::error::Error;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustls::version::{TLS12, TLS13};
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::{CertificateDer, ServerName};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream as TokioTcpStream;
use tokio_rustls::TlsConnector;
use zeex_core::{PcAccessTransportSettings, TransportSecurityMode};
use zeex_server::auth::{
    IssuedPcSession, PairingChallengeKind, PairingClaimOutcome, PcAuthManager,
};
use zeex_server::server::{PcAccessServer, WS_BINDING_HEADER_NAME};
use zeex_server::transport::default_crypto_provider;

pub(crate) type TestResult = Result<(), Box<dyn Error>>;

static TEMP_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub(crate) struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    pub(crate) fn create(name: &str) -> Result<Self, Box<dyn Error>> {
        let root = repo_root()?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let sequence = TEMP_DIR_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = root
            .join("temp")
            .join(format!("{name}-{}-{nanos}-{sequence}", process::id()));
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

fn repo_root() -> Result<PathBuf, Box<dyn Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("failed to resolve workspace root")?;
    Ok(root.to_path_buf())
}

pub(crate) fn build_client_config(
    trusted_ca: CertificateDer<'static>,
    versions: &[&'static rustls::SupportedProtocolVersion],
) -> Result<Arc<ClientConfig>, Box<dyn Error>> {
    let mut roots = RootCertStore::empty();
    roots.add(trusted_ca)?;
    let config = ClientConfig::builder_with_provider(default_crypto_provider())
        .with_protocol_versions(versions)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

pub(crate) fn pair_session_via_qr(
    auth: &mut PcAuthManager,
    label: &str,
    mode: TransportSecurityMode,
    now_unix_secs: u64,
) -> Result<IssuedPcSession, Box<dyn Error>> {
    let cert = (mode == TransportSecurityMode::Tls).then_some([0x5a_u8; 32]);
    let cert_hex = cert.as_ref().map(zeex_protocol::format_cert_sha256_hex);
    let created = auth.create_pairing_challenge(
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
    auth.approve_pairing_challenge(
        &created.challenge_id,
        Some(nonce),
        cert_hex.as_deref(),
        None,
        cert,
        now_unix_secs,
    )?;
    match auth.claim_pairing_challenge(
        "127.0.0.1",
        &created.challenge_id,
        &created.claim_secret,
        now_unix_secs,
    )? {
        PairingClaimOutcome::Approved(session) => Ok(session),
        other => Err(format!("expected approved QR claim, got {other:?}").into()),
    }
}

pub(crate) struct RawHttpResponse {
    pub(crate) status: u16,
    pub(crate) body: String,
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

fn parse_status_code(header_section: &str) -> Result<u16, Box<dyn Error>> {
    let status_line = header_section
        .lines()
        .next()
        .ok_or("missing HTTP status line")?;
    let mut parts = status_line.split_whitespace();
    let _version = parts.next().ok_or("missing HTTP version")?;
    let code_str = parts.next().ok_or("missing HTTP status code")?;
    Ok(code_str.parse::<u16>()?)
}

fn parse_content_length(header_section: &str) -> Result<Option<usize>, Box<dyn Error>> {
    for line in header_section.lines().skip(1) {
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            return Ok(Some(value.trim().parse::<usize>()?));
        }
    }
    Ok(None)
}

async fn read_http1_response<S>(stream: &mut S) -> Result<RawHttpResponse, Box<dyn Error>>
where
    S: AsyncRead + Unpin,
{
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 2048];
    let header_end = loop {
        if let Some(end) = find_header_end(&buffer) {
            break end;
        }
        let read_count = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .map_err(|_| "timed out reading HTTP response headers")??;
        if read_count == 0 {
            return Err("connection closed before HTTP response headers completed".into());
        }
        if let Some(slice) = chunk.get(..read_count) {
            buffer.extend_from_slice(slice);
        }
    };

    let header_bytes = buffer
        .get(..header_end)
        .ok_or("header boundary out of range")?;
    let header_section = std::str::from_utf8(header_bytes)?;
    let status = parse_status_code(header_section)?;
    let content_length = parse_content_length(header_section)?;

    let mut body_bytes = buffer.get(header_end..).unwrap_or_default().to_vec();
    if let Some(expected_len) = content_length {
        while body_bytes.len() < expected_len {
            let read_count = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
                .await
                .map_err(|_| "timed out reading HTTP response body")??;
            if read_count == 0 {
                return Err("connection closed before HTTP response body completed".into());
            }
            if let Some(slice) = chunk.get(..read_count) {
                body_bytes.extend_from_slice(slice);
            }
        }
        body_bytes.truncate(expected_len);
    }

    Ok(RawHttpResponse {
        status,
        body: String::from_utf8(body_bytes)?,
    })
}

pub(crate) async fn send_http1_request<S>(
    stream: &mut S,
    raw_request: &str,
) -> Result<RawHttpResponse, Box<dyn Error>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    tokio::time::timeout(
        Duration::from_secs(5),
        stream.write_all(raw_request.as_bytes()),
    )
    .await
    .map_err(|_| "timed out writing HTTP request")??;
    tokio::time::timeout(Duration::from_secs(5), stream.flush())
        .await
        .map_err(|_| "timed out flushing HTTP request")??;
    read_http1_response(stream).await
}

pub(crate) async fn send_https_once(
    addr: SocketAddr,
    trusted_ca: CertificateDer<'static>,
    server_name: ServerName<'static>,
    raw_request: &str,
) -> Result<RawHttpResponse, Box<dyn Error>> {
    let client_config = build_client_config(trusted_ca, &[&TLS13, &TLS12])?;
    let connector = TlsConnector::from(client_config);
    let tcp = tokio::time::timeout(Duration::from_secs(5), TokioTcpStream::connect(addr))
        .await
        .map_err(|_| "timed out connecting TCP for HTTPS")??;
    let mut tls = tokio::time::timeout(Duration::from_secs(5), connector.connect(server_name, tcp))
        .await
        .map_err(|_| "timed out during TLS handshake")??;
    send_http1_request(&mut tls, raw_request).await
}

pub(crate) async fn send_plain_http_once(
    addr: SocketAddr,
    raw_request: &str,
) -> Result<RawHttpResponse, Box<dyn Error>> {
    let mut tcp = tokio::time::timeout(Duration::from_secs(5), TokioTcpStream::connect(addr))
        .await
        .map_err(|_| "timed out connecting TCP for HTTP")??;
    send_http1_request(&mut tcp, raw_request).await
}

pub(crate) struct BoundServerSession {
    pub(crate) issued: IssuedPcSession,
    pub(crate) ws_binding_token: String,
}

pub(crate) async fn pair_server_session(
    server: &PcAccessServer,
    label: &str,
    mode: TransportSecurityMode,
) -> Result<BoundServerSession, Box<dyn Error>> {
    let now = PcAccessServer::now_unix_secs();
    server
        .with_auth_mut(|auth| {
            let issued = pair_session_via_qr(auth, label, mode, now)?;
            let bound = auth.bind_ws_connection(&issued.bearer_token, now)?;
            Ok(BoundServerSession {
                issued,
                ws_binding_token: bound.ws_binding_token,
            })
        })
        .await
}

pub(crate) fn loopback_http_settings(port: u16, acknowledged: bool) -> PcAccessTransportSettings {
    PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("127.0.0.1"),
        port,
        allow_http_override_acknowledged: acknowledged,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    }
}

pub(crate) fn loopback_tls_settings(port: u16) -> PcAccessTransportSettings {
    PcAccessTransportSettings {
        security_mode: TransportSecurityMode::Tls,
        bind_host: String::from("127.0.0.1"),
        port,
        allow_http_override_acknowledged: false,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    }
}

pub(crate) fn status_request(
    host: &str,
    bearer_token: &str,
    ws_binding_token: &str,
    connection: &str,
) -> String {
    format!(
        "GET /api/session/status HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {bearer_token}\r\n{WS_BINDING_HEADER_NAME}: {ws_binding_token}\r\nConnection: {connection}\r\n\r\n"
    )
}
