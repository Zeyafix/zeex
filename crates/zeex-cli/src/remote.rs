use std::error::Error;
use std::fmt;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http::header::{
    AUTHORIZATION, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, HOST, ORIGIN, SEC_WEBSOCKET_KEY,
    SEC_WEBSOCKET_VERSION, UPGRADE,
};
use http::{HeaderName, HeaderValue, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::version::{TLS12, TLS13};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, OtherError, SignatureScheme};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::error::Error as TungsteniteError;
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use zeex_core::{CoreCommand, CoreEvent, SessionId, ZeexError};
use zeex_server::api::ApiEnvelope;
use zeex_server::auth::{PcSessionSummary, constant_time_eq};
use zeex_server::server::{
    ApiErrorResponse, MAX_INFLIGHT_RESPONSE_BYTES, WS_BINDING_HEADER_NAME, WsServerMessage,
};
use zeex_server::transport::default_crypto_provider;

const REMOTE_IO_TIMEOUT: Duration = Duration::from_secs(30);
const WS_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub(crate) struct RemoteConfig {
    pub(crate) server_url: String,
    pub(crate) bearer_token: String,
    pub(crate) tls_fingerprint: Option<String>,
    pub(crate) ws_binding_token: Option<String>,
}

#[derive(Debug)]
pub(crate) struct RemoteError {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

impl RemoteError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug)]
pub(crate) enum RemoteFailure {
    Core(ZeexError),
    Api {
        status: StatusCode,
        error: ApiErrorResponse,
    },
    Transport(RemoteError),
}

impl From<RemoteError> for RemoteFailure {
    fn from(error: RemoteError) -> Self {
        Self::Transport(error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServerScheme {
    Https,
    Http,
}

#[derive(Debug, Clone)]
struct ParsedServerUrl {
    scheme: ServerScheme,
    host: String,
    host_header: String,
    connect_addr: String,
}

enum RemoteIo {
    Tls(Box<TlsStream<TcpStream>>),
    Plain(TcpStream),
}

impl AsyncRead for RemoteIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match &mut *self {
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_read(cx, buf),
            Self::Plain(stream) => Pin::new(stream).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for RemoteIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match &mut *self {
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_write(cx, buf),
            Self::Plain(stream) => Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut *self {
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(cx),
            Self::Plain(stream) => Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut *self {
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(cx),
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(cx),
        }
    }
}

#[derive(Debug)]
struct FingerprintMismatchError;

impl fmt::Display for FingerprintMismatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .write_str("server TLS certificate SHA-256 fingerprint does not match pinned value")
    }
}

impl Error for FingerprintMismatchError {}

#[derive(Debug)]
struct PinnedFingerprintVerifier {
    expected_sha256: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedFingerprintVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let digest = Sha256::digest(end_entity.as_ref());
        if !constant_time_eq(digest.as_slice(), &self.expected_sha256) {
            return Err(rustls::Error::InvalidCertificate(CertificateError::Other(
                OtherError(Arc::new(FingerprintMismatchError)),
            )));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub(crate) fn execute_command(
    config: &RemoteConfig,
    command: &CoreCommand,
) -> Result<CoreEvent, RemoteFailure> {
    let runtime = build_runtime()?;
    runtime.block_on(async {
        validate_remote_tokens(config)?;
        let parsed = parse_server_url(&config.server_url)?;
        if let Some(explicit_ws_binding) = config.ws_binding_token.as_deref() {
            return post_command_bound(&parsed, config, explicit_ws_binding, command).await;
        }
        let (mut ws_stream, _, ws_binding_token) = connect_and_bind_ws(&parsed, config).await?;
        let command_result = post_command_bound(&parsed, config, &ws_binding_token, command).await;
        close_ws_cleanly(&mut ws_stream).await;
        command_result
    })
}

pub(crate) fn execute_command_with_session(
    config: &RemoteConfig,
    explicit_session_id: Option<SessionId>,
    build_command: impl FnOnce(SessionId) -> CoreCommand,
) -> Result<CoreEvent, RemoteFailure> {
    let runtime = build_runtime()?;
    runtime.block_on(async {
        validate_remote_tokens(config)?;
        let parsed = parse_server_url(&config.server_url)?;
        if let Some(explicit_ws_binding) = config.ws_binding_token.as_deref() {
            let session_id = match explicit_session_id {
                Some(session_id) => session_id,
                None => fetch_session_id_bound(&parsed, config, explicit_ws_binding).await?,
            };
            let command = build_command(session_id);
            return post_command_bound(&parsed, config, explicit_ws_binding, &command).await;
        }
        let (mut ws_stream, bound_session_id, ws_binding_token) =
            connect_and_bind_ws(&parsed, config).await?;
        let session_id = explicit_session_id.unwrap_or(bound_session_id);
        let command = build_command(session_id);
        let command_result = post_command_bound(&parsed, config, &ws_binding_token, &command).await;
        close_ws_cleanly(&mut ws_stream).await;
        command_result
    })
}

async fn fetch_session_id_bound(
    parsed: &ParsedServerUrl,
    config: &RemoteConfig,
    ws_binding_token: &str,
) -> Result<SessionId, RemoteFailure> {
    let (status, body) = send_request(
        parsed,
        config,
        ws_binding_token,
        Method::GET,
        "/api/session/status",
        None,
    )
    .await?;
    if status == StatusCode::OK {
        let envelope: ApiEnvelope<PcSessionSummary> =
            serde_json::from_slice(&body).map_err(|error| {
                RemoteError::new(
                    "invalid_server_response",
                    format!("failed to parse session status response: {error}"),
                )
            })?;
        return Ok(envelope.data.session_id);
    }
    Err(parse_error_response(status, &body))
}

async fn post_command_bound(
    parsed: &ParsedServerUrl,
    config: &RemoteConfig,
    ws_binding_token: &str,
    command: &CoreCommand,
) -> Result<CoreEvent, RemoteFailure> {
    let payload = serde_json::to_vec(command).map_err(|error| {
        RemoteError::new(
            "command_serialization_failed",
            format!("failed to serialize command: {error}"),
        )
    })?;
    let (status, body) = send_request(
        parsed,
        config,
        ws_binding_token,
        Method::POST,
        "/api/commands",
        Some(Bytes::from(payload)),
    )
    .await?;
    if status == StatusCode::OK {
        let envelope: ApiEnvelope<CoreEvent> = serde_json::from_slice(&body).map_err(|error| {
            RemoteError::new(
                "invalid_server_response",
                format!("failed to parse command response: {error}"),
            )
        })?;
        return Ok(envelope.data);
    }
    Err(parse_error_response(status, &body))
}

async fn connect_and_bind_ws(
    parsed: &ParsedServerUrl,
    config: &RemoteConfig,
) -> Result<(WebSocketStream<RemoteIo>, SessionId, String), RemoteFailure> {
    let stream = open_remote_stream(parsed, config).await?;
    let (ws_scheme, origin_scheme) = match parsed.scheme {
        ServerScheme::Https => ("wss", "https"),
        ServerScheme::Http => ("ws", "http"),
    };
    let ws_uri = format!("{ws_scheme}://{}/api/ws", parsed.host_header);
    let origin = format!("{origin_scheme}://{}", parsed.host_header);
    let request = Request::builder()
        .method(Method::GET)
        .uri(&ws_uri)
        .header(
            HOST,
            HeaderValue::from_str(&parsed.host_header)
                .map_err(|error| RemoteError::new("invalid_host_header", error.to_string()))?,
        )
        .header(
            ORIGIN,
            HeaderValue::from_str(&origin)
                .map_err(|error| RemoteError::new("invalid_origin_header", error.to_string()))?,
        )
        .header(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", config.bearer_token))
                .map_err(|error| RemoteError::new("invalid_bearer_token", error.to_string()))?,
        )
        .header(CONNECTION, HeaderValue::from_static("Upgrade"))
        .header(UPGRADE, HeaderValue::from_static("websocket"))
        .header(SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13"))
        .header(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_str(&generate_key())
                .map_err(|error| RemoteError::new("ws_handshake_failed", error.to_string()))?,
        )
        .body(())
        .map_err(|error| RemoteError::new("ws_request_build_failed", error.to_string()))?;

    let (mut ws_stream, _) = tokio::time::timeout(
        REMOTE_IO_TIMEOUT,
        tokio_tungstenite::client_async(request, stream),
    )
    .await
    .map_err(|_| {
        RemoteError::new(
            "ws_handshake_timeout",
            String::from("timed out establishing WebSocket session binding"),
        )
    })?
    .map_err(map_tungstenite_handshake_error)?;

    let (session_id, ws_binding_token) = read_session_bound_frame(&mut ws_stream).await?;
    Ok((ws_stream, session_id, ws_binding_token))
}

fn map_tungstenite_handshake_error(error: TungsteniteError) -> RemoteFailure {
    if let TungsteniteError::Http(response) = error {
        let status = response.status();
        let body = response.into_body().unwrap_or_default();
        return parse_error_response(status, &body);
    }
    RemoteFailure::Transport(RemoteError::new(
        "ws_handshake_failed",
        format!("WebSocket handshake failed: {error}"),
    ))
}

async fn read_session_bound_frame(
    ws_stream: &mut WebSocketStream<RemoteIo>,
) -> Result<(SessionId, String), RemoteFailure> {
    loop {
        let next_frame = tokio::time::timeout(REMOTE_IO_TIMEOUT, ws_stream.next())
            .await
            .map_err(|_| {
                RemoteError::new(
                    "ws_bind_timeout",
                    String::from("timed out waiting for initial session_bound WebSocket frame"),
                )
            })?;
        match next_frame {
            Some(Ok(WsMessage::Text(text))) => {
                let parsed: WsServerMessage = serde_json::from_str(&text).map_err(|error| {
                    RemoteError::new(
                        "invalid_ws_handshake",
                        format!("failed to parse session_bound frame: {error}"),
                    )
                })?;
                if let WsServerMessage::SessionBound {
                    session_id,
                    ws_binding_token,
                    ..
                } = parsed
                {
                    return Ok((session_id, ws_binding_token));
                }
                return Err(RemoteError::new(
                    "invalid_ws_handshake",
                    String::from("unexpected initial WebSocket frame; expected session_bound"),
                )
                .into());
            }
            Some(Ok(WsMessage::Ping(payload))) => {
                let _ = ws_stream.send(WsMessage::Pong(payload)).await;
            }
            Some(Ok(WsMessage::Pong(_) | WsMessage::Frame(_))) => {}
            Some(Ok(WsMessage::Binary(_))) => {
                return Err(RemoteError::new(
                    "invalid_ws_handshake",
                    String::from("unexpected binary WebSocket frame before session_bound"),
                )
                .into());
            }
            Some(Ok(WsMessage::Close(_))) | None => {
                return Err(RemoteError::new(
                    "ws_closed_before_bind",
                    String::from("WebSocket closed before receiving session_bound frame"),
                )
                .into());
            }
            Some(Err(error)) => {
                return Err(RemoteError::new(
                    "ws_read_failed",
                    format!("failed to read WebSocket session_bound frame: {error}"),
                )
                .into());
            }
        }
    }
}

async fn close_ws_cleanly(ws_stream: &mut WebSocketStream<RemoteIo>) {
    let _ = tokio::time::timeout(WS_CLOSE_TIMEOUT, ws_stream.close(None)).await;
}

fn validate_remote_tokens(config: &RemoteConfig) -> Result<(), RemoteError> {
    if config.bearer_token.trim().is_empty()
        || config
            .bearer_token
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return Err(RemoteError::new(
            "invalid_bearer_token",
            String::from(
                "bearer token must be non-empty and contain no whitespace or control characters",
            ),
        ));
    }
    if let Some(ws_binding) = config.ws_binding_token.as_deref()
        && (ws_binding.trim().is_empty()
            || ws_binding
                .bytes()
                .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control()))
    {
        return Err(RemoteError::new(
            "invalid_ws_binding",
            String::from(
                "WebSocket binding token must be non-empty and contain no whitespace or control characters",
            ),
        ));
    }
    Ok(())
}

fn build_runtime() -> Result<tokio::runtime::Runtime, RemoteError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| {
            RemoteError::new(
                "runtime_init_failed",
                format!("failed to initialize async runtime: {error}"),
            )
        })
}

fn parse_error_response(status: StatusCode, body: &[u8]) -> RemoteFailure {
    if let Ok(envelope) = serde_json::from_slice::<ApiEnvelope<ZeexError>>(body) {
        return RemoteFailure::Core(envelope.data);
    }
    if let Ok(envelope) = serde_json::from_slice::<ApiEnvelope<ApiErrorResponse>>(body) {
        return RemoteFailure::Api {
            status,
            error: envelope.data,
        };
    }
    let detail = String::from_utf8_lossy(body);
    RemoteFailure::Transport(RemoteError::new(
        "remote_http_error",
        format!("HTTP {}: {}", status.as_u16(), detail.trim()),
    ))
}

fn parse_server_url(raw_url: &str) -> Result<ParsedServerUrl, RemoteError> {
    let trimmed = raw_url.trim();
    let (scheme, rest, default_port) = if let Some(after) = trimmed.strip_prefix("https://") {
        (ServerScheme::Https, after, 443_u16)
    } else if let Some(after) = trimmed.strip_prefix("http://") {
        (ServerScheme::Http, after, 80_u16)
    } else {
        return Err(RemoteError::new(
            "invalid_server_url",
            String::from("server URL must start with https:// or http://"),
        ));
    };

    if rest.is_empty()
        || rest
            .chars()
            .any(|ch| ch.is_ascii_whitespace() || ch.is_control() || ch == '?' || ch == '#')
    {
        return Err(RemoteError::new(
            "invalid_server_url",
            String::from("server URL contains unsupported whitespace, query, or fragment"),
        ));
    }

    let (authority, path) = match rest.find('/') {
        Some(idx) => {
            let authority_part = rest.get(..idx).unwrap_or("");
            let path_part = rest.get(idx..).unwrap_or("");
            (authority_part, path_part)
        }
        None => (rest, ""),
    };
    if !path.is_empty() && path != "/" {
        return Err(RemoteError::new(
            "invalid_server_url",
            String::from("server URL must point to the server base origin without a sub-path"),
        ));
    }
    if authority.is_empty() || authority.contains('@') {
        return Err(RemoteError::new(
            "invalid_server_url",
            String::from("server URL authority must contain only host and optional port"),
        ));
    }

    let (host, explicit_port) = parse_authority(authority)?;
    let port = explicit_port.unwrap_or(default_port);
    let is_ipv6 = host.contains(':');
    let connect_addr = if is_ipv6 {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };

    Ok(ParsedServerUrl {
        scheme,
        host,
        host_header: authority.to_owned(),
        connect_addr,
    })
}

fn parse_authority(authority: &str) -> Result<(String, Option<u16>), RemoteError> {
    if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some(end_bracket) = after_bracket.find(']') else {
            return Err(RemoteError::new(
                "invalid_server_url",
                String::from("unterminated IPv6 host bracket in server URL"),
            ));
        };
        let host = after_bracket.get(..end_bracket).unwrap_or("");
        if host.is_empty() {
            return Err(RemoteError::new(
                "invalid_server_url",
                String::from("empty IPv6 host in server URL"),
            ));
        }
        let suffix = after_bracket.get(end_bracket + 1..).unwrap_or("");
        let port = if suffix.is_empty() {
            None
        } else if let Some(port_str) = suffix.strip_prefix(':') {
            Some(parse_port(port_str)?)
        } else {
            return Err(RemoteError::new(
                "invalid_server_url",
                String::from("invalid port syntax after IPv6 host"),
            ));
        };
        return Ok((host.to_owned(), port));
    }

    match authority.rsplit_once(':') {
        Some((host, port_str)) => {
            if host.is_empty() || host.contains(':') {
                return Err(RemoteError::new(
                    "invalid_server_url",
                    String::from("invalid host in server URL"),
                ));
            }
            Ok((host.to_owned(), Some(parse_port(port_str)?)))
        }
        None => Ok((authority.to_owned(), None)),
    }
}

fn parse_port(raw: &str) -> Result<u16, RemoteError> {
    let port: u16 = raw.parse().map_err(|_| {
        RemoteError::new(
            "invalid_server_url",
            format!("invalid port in server URL: {raw}"),
        )
    })?;
    if port == 0 {
        return Err(RemoteError::new(
            "invalid_server_url",
            String::from("server URL port must be greater than zero"),
        ));
    }
    Ok(port)
}

fn parse_sha256_fingerprint(raw: &str) -> Result<[u8; 32], RemoteError> {
    let mut hex_digits = String::with_capacity(64);
    for ch in raw.trim().chars() {
        if ch == ':' || ch == '-' {
            continue;
        }
        if !ch.is_ascii_hexdigit() {
            return Err(RemoteError::new(
                "invalid_tls_fingerprint",
                String::from(
                    "TLS SHA-256 fingerprint must contain only hexadecimal digits and optional ':' separators",
                ),
            ));
        }
        hex_digits.push(ch);
    }
    if hex_digits.len() != 64 {
        return Err(RemoteError::new(
            "invalid_tls_fingerprint",
            String::from(
                "TLS SHA-256 fingerprint must decode to exactly 32 bytes (64 hex characters)",
            ),
        ));
    }

    let mut out = [0_u8; 32];
    let (pairs, _) = hex_digits.as_bytes().as_chunks::<2>();
    for (slot, pair) in out.iter_mut().zip(pairs) {
        let pair_str = std::str::from_utf8(pair).map_err(|_| {
            RemoteError::new(
                "invalid_tls_fingerprint",
                String::from("failed to decode TLS fingerprint hex pair"),
            )
        })?;
        *slot = u8::from_str_radix(pair_str, 16).map_err(|_| {
            RemoteError::new(
                "invalid_tls_fingerprint",
                String::from("failed to parse TLS fingerprint byte"),
            )
        })?;
    }
    Ok(out)
}

fn build_pinned_tls_config(fingerprint_raw: &str) -> Result<Arc<ClientConfig>, RemoteError> {
    let expected_sha256 = parse_sha256_fingerprint(fingerprint_raw)?;
    let provider = default_crypto_provider();
    let verifier = Arc::new(PinnedFingerprintVerifier {
        expected_sha256,
        provider: Arc::clone(&provider),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13, &TLS12])
        .map_err(|error| {
            RemoteError::new(
                "tls_config_failed",
                format!("failed to configure TLS client: {error}"),
            )
        })?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

fn build_server_name(host: &str) -> Result<ServerName<'static>, RemoteError> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(ServerName::IpAddress(ip.into()));
    }
    ServerName::try_from(host.to_owned()).map_err(|error| {
        RemoteError::new(
            "invalid_server_url",
            format!("invalid TLS server host name {host}: {error}"),
        )
    })
}

async fn open_remote_stream(
    parsed: &ParsedServerUrl,
    config: &RemoteConfig,
) -> Result<RemoteIo, RemoteError> {
    let tcp = tokio::time::timeout(REMOTE_IO_TIMEOUT, TcpStream::connect(&parsed.connect_addr))
        .await
        .map_err(|_| {
            RemoteError::new(
                "connection_timeout",
                format!("timed out connecting to {}", parsed.connect_addr),
            )
        })?
        .map_err(|error| {
            RemoteError::new(
                "connection_failed",
                format!("failed to connect to {}: {error}", parsed.connect_addr),
            )
        })?;
    let _ = tcp.set_nodelay(true);

    match parsed.scheme {
        ServerScheme::Https => {
            let Some(fingerprint) = config.tls_fingerprint.as_deref() else {
                return Err(RemoteError::new(
                    "missing_tls_fingerprint",
                    String::from(
                        "HTTPS remote execution requires --tls-fingerprint with the server leaf certificate SHA-256 fingerprint",
                    ),
                ));
            };
            let tls_config = build_pinned_tls_config(fingerprint)?;
            let server_name = build_server_name(&parsed.host)?;
            let connector = TlsConnector::from(tls_config);
            let tls_stream =
                tokio::time::timeout(REMOTE_IO_TIMEOUT, connector.connect(server_name, tcp))
                    .await
                    .map_err(|_| {
                        RemoteError::new(
                            "tls_handshake_timeout",
                            String::from("timed out during TLS handshake"),
                        )
                    })?
                    .map_err(|error| {
                        RemoteError::new(
                            "tls_verification_failed",
                            format!("TLS handshake failed: {error}"),
                        )
                    })?;
            Ok(RemoteIo::Tls(Box::new(tls_stream)))
        }
        ServerScheme::Http => {
            if config.tls_fingerprint.is_some() {
                return Err(RemoteError::new(
                    "invalid_tls_config",
                    String::from("--tls-fingerprint cannot be used with plain http:// URLs"),
                ));
            }
            Ok(RemoteIo::Plain(tcp))
        }
    }
}

async fn send_request(
    parsed: &ParsedServerUrl,
    config: &RemoteConfig,
    ws_binding_token: &str,
    method: Method,
    path: &str,
    body: Option<Bytes>,
) -> Result<(StatusCode, Bytes), RemoteError> {
    let stream = open_remote_stream(parsed, config).await?;
    send_http1_over_stream(
        stream,
        &parsed.host_header,
        &config.bearer_token,
        ws_binding_token,
        method,
        path,
        body,
    )
    .await
}

async fn send_http1_over_stream<S>(
    stream: S,
    host_header: &str,
    bearer_token: &str,
    ws_binding_token: &str,
    method: Method,
    path: &str,
    body: Option<Bytes>,
) -> Result<(StatusCode, Bytes), RemoteError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) =
        http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|error| {
                RemoteError::new(
                    "http_handshake_failed",
                    format!("HTTP/1.1 connection handshake failed: {error}"),
                )
            })?;
    let conn_task = tokio::spawn(async move {
        let _ = connection.await;
    });

    let body_bytes = body.unwrap_or_default();
    let content_length = body_bytes.len();
    let binding_header_name = HeaderName::from_static(WS_BINDING_HEADER_NAME);
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(
            HOST,
            HeaderValue::from_str(host_header)
                .map_err(|error| RemoteError::new("invalid_host_header", error.to_string()))?,
        )
        .header(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {bearer_token}"))
                .map_err(|error| RemoteError::new("invalid_bearer_token", error.to_string()))?,
        )
        .header(
            binding_header_name,
            HeaderValue::from_str(ws_binding_token)
                .map_err(|error| RemoteError::new("invalid_ws_binding", error.to_string()))?,
        )
        .header(CONNECTION, HeaderValue::from_static("close"));

    if content_length > 0 {
        builder = builder
            .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
            .header(CONTENT_LENGTH, content_length);
    }

    let request = builder
        .body(Full::new(body_bytes))
        .map_err(|error| RemoteError::new("request_build_failed", error.to_string()))?;

    let response = tokio::time::timeout(REMOTE_IO_TIMEOUT, sender.send_request(request))
        .await
        .map_err(|_| {
            RemoteError::new(
                "request_timeout",
                String::from("timed out waiting for server response headers"),
            )
        })?
        .map_err(|error| {
            RemoteError::new("request_failed", format!("HTTP request failed: {error}"))
        })?;

    let status = response.status();
    let limited = Limited::new(response.into_body(), MAX_INFLIGHT_RESPONSE_BYTES);
    let collected = tokio::time::timeout(REMOTE_IO_TIMEOUT, limited.collect())
        .await
        .map_err(|_| {
            RemoteError::new(
                "response_timeout",
                String::from("timed out reading server response body"),
            )
        })?
        .map_err(|error| {
            RemoteError::new(
                "response_read_failed",
                format!("failed to read HTTP response body: {error}"),
            )
        })?
        .to_bytes();

    let _ = conn_task.await;
    Ok((status, collected))
}
