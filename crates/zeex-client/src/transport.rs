use std::error::Error;
use std::fmt;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use crate::{Credentials, REMOTE_IO_TIMEOUT, RemoteError, RemoteFailure};
use bytes::Bytes;
use http::header::{AUTHORIZATION, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, HOST};
use http::{HeaderValue, Method, Request, StatusCode};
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
use zeex_core::TransportSecurityMode;
use zeex_protocol::{
    MAX_INFLIGHT_RESPONSE_BYTES, WS_BINDING_HEADER_NAME, format_cert_sha256_colon,
    parse_cert_sha256,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ServerScheme {
    Https,
    Http,
}

#[derive(Debug, Clone)]
pub struct Endpoint {
    pub(crate) scheme: ServerScheme,
    tls: Option<(ServerName<'static>, Arc<ClientConfig>)>,
    pinned_sha256: Option<[u8; 32]>,
    pub(crate) host_header: String,
    connect_addr: String,
}

pub(crate) type ObservedCertSlot = Arc<Mutex<Option<[u8; 32]>>>;

pub(crate) enum RemoteIo {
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
        if digest.as_slice() != self.expected_sha256 {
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

#[derive(Debug)]
struct CapturingCertVerifier {
    expected_sha256: Option<[u8; 32]>,
    observed: ObservedCertSlot,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for CapturingCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let digest: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        if let Some(expected) = self.expected_sha256
            && digest != expected
        {
            return Err(rustls::Error::InvalidCertificate(CertificateError::Other(
                OtherError(Arc::new(FingerprintMismatchError)),
            )));
        }
        let mut slot = self
            .observed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = Some(digest);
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

pub(crate) fn authorization(token: &str) -> Result<HeaderValue, RemoteError> {
    let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| RemoteError::new("invalid_bearer_token", "invalid session credential"))?;
    value.set_sensitive(true);
    Ok(value)
}

struct ParsedUrl {
    scheme: ServerScheme,
    host: String,
    authority: String,
    connect_addr: String,
}

fn parse_endpoint_url(raw_url: &str) -> Result<ParsedUrl, RemoteError> {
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

    Ok(ParsedUrl {
        scheme,
        host,
        authority: authority.to_owned(),
        connect_addr,
    })
}

impl Endpoint {
    pub fn new(raw_url: &str, fingerprint: Option<&str>) -> Result<Self, RemoteError> {
        let parsed = parse_endpoint_url(raw_url)?;
        let (tls, pinned_sha256) = match (parsed.scheme, fingerprint) {
            (ServerScheme::Https, Some(pin)) => {
                let expected = parse_sha256_fingerprint(pin)?;
                let tls_config = build_pinned_tls_config(expected)?;
                (
                    Some((build_server_name(&parsed.host)?, tls_config)),
                    Some(expected),
                )
            }
            (ServerScheme::Https, None) => {
                return Err(RemoteError::new(
                    "missing_tls_fingerprint",
                    "HTTPS requires the server certificate SHA-256 fingerprint",
                ));
            }
            (ServerScheme::Http, Some(_)) => {
                return Err(RemoteError::new(
                    "invalid_tls_config",
                    "TLS fingerprint cannot be used with plain HTTP",
                ));
            }
            (ServerScheme::Http, None) => (None, None),
        };
        Ok(Self {
            scheme: parsed.scheme,
            tls,
            pinned_sha256,
            host_header: parsed.authority,
            connect_addr: parsed.connect_addr,
        })
    }

    pub(crate) fn from_pinned_sha256(raw_url: &str, sha256: [u8; 32]) -> Result<Self, RemoteError> {
        let parsed = parse_endpoint_url(raw_url)?;
        if parsed.scheme != ServerScheme::Https {
            return Err(RemoteError::new(
                "invalid_tls_config",
                "TLS fingerprint cannot be used with plain HTTP",
            ));
        }
        let tls_config = build_pinned_tls_config(sha256)?;
        Ok(Self {
            scheme: ServerScheme::Https,
            tls: Some((build_server_name(&parsed.host)?, tls_config)),
            pinned_sha256: Some(sha256),
            host_header: parsed.authority,
            connect_addr: parsed.connect_addr,
        })
    }

    pub fn validate_url(raw_url: &str) -> Result<TransportSecurityMode, RemoteError> {
        let parsed = parse_endpoint_url(raw_url)?;
        if parsed.scheme == ServerScheme::Https {
            let _ = build_server_name(&parsed.host)?;
            Ok(TransportSecurityMode::Tls)
        } else {
            Ok(TransportSecurityMode::HttpTrustedNetwork)
        }
    }

    pub(crate) fn for_pairing_probe(
        raw_url: &str,
        expected_fingerprint: Option<&str>,
    ) -> Result<(Self, Option<ObservedCertSlot>), RemoteError> {
        let parsed = parse_endpoint_url(raw_url)?;
        match (parsed.scheme, expected_fingerprint) {
            (ServerScheme::Https, expected_raw) => {
                let expected = expected_raw.map(parse_sha256_fingerprint).transpose()?;
                let observed: ObservedCertSlot = Arc::new(Mutex::new(None));
                let tls_config = build_capturing_tls_config(expected, Arc::clone(&observed))?;
                let endpoint = Self {
                    scheme: ServerScheme::Https,
                    tls: Some((build_server_name(&parsed.host)?, tls_config)),
                    pinned_sha256: expected,
                    host_header: parsed.authority,
                    connect_addr: parsed.connect_addr,
                };
                Ok((endpoint, Some(observed)))
            }
            (ServerScheme::Http, Some(_)) => Err(RemoteError::new(
                "invalid_tls_config",
                "TLS fingerprint cannot be used with plain HTTP",
            )),
            (ServerScheme::Http, None) => Ok((
                Self {
                    scheme: ServerScheme::Http,
                    tls: None,
                    pinned_sha256: None,
                    host_header: parsed.authority,
                    connect_addr: parsed.connect_addr,
                },
                None,
            )),
        }
    }

    #[must_use]
    pub const fn transport_mode(&self) -> TransportSecurityMode {
        match self.scheme {
            ServerScheme::Https => TransportSecurityMode::Tls,
            ServerScheme::Http => TransportSecurityMode::HttpTrustedNetwork,
        }
    }

    #[must_use]
    pub fn url(&self) -> String {
        let scheme = match self.scheme {
            ServerScheme::Https => "https",
            ServerScheme::Http => "http",
        };
        format!("{scheme}://{}", self.host_header)
    }

    #[must_use]
    pub const fn pinned_sha256_bytes(&self) -> Option<[u8; 32]> {
        self.pinned_sha256
    }

    #[must_use]
    pub fn pinned_fingerprint(&self) -> Option<String> {
        self.pinned_sha256.as_ref().map(format_cert_sha256_colon)
    }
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
    parse_cert_sha256(raw)
        .map_err(|error| RemoteError::new("invalid_tls_fingerprint", error.reason))
}

fn build_pinned_tls_config(expected_sha256: [u8; 32]) -> Result<Arc<ClientConfig>, RemoteError> {
    let provider = Arc::new(rustls_rustcrypto::provider());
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

fn build_capturing_tls_config(
    expected_sha256: Option<[u8; 32]>,
    observed: ObservedCertSlot,
) -> Result<Arc<ClientConfig>, RemoteError> {
    let provider = Arc::new(rustls_rustcrypto::provider());
    let verifier = Arc::new(CapturingCertVerifier {
        expected_sha256,
        observed,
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

impl Endpoint {
    pub(crate) async fn open_stream(&self) -> Result<RemoteIo, RemoteError> {
        let tcp = tokio::time::timeout(REMOTE_IO_TIMEOUT, TcpStream::connect(&self.connect_addr))
            .await
            .map_err(|_| {
                RemoteError::new(
                    "connection_timeout",
                    format!("timed out connecting to {}", self.connect_addr),
                )
            })?
            .map_err(|error| {
                RemoteError::new(
                    "connection_failed",
                    format!("failed to connect to {}: {error}", self.connect_addr),
                )
            })?;
        let _ = tcp.set_nodelay(true);

        if let Some((server_name, tls_config)) = &self.tls {
            let connector = TlsConnector::from(tls_config.clone());
            let tls_stream = tokio::time::timeout(
                REMOTE_IO_TIMEOUT,
                connector.connect(server_name.clone(), tcp),
            )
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
        } else {
            Ok(RemoteIo::Plain(tcp))
        }
    }

    pub(crate) async fn request<T, F: Future<Output = Result<T, RemoteFailure>>>(
        &self,
        credentials: Option<&Credentials>,
        path: &str,
        body: Option<Bytes>,
        headers: http::HeaderMap,
        receive: impl FnOnce(http::Response<hyper::body::Incoming>) -> F,
    ) -> Result<T, RemoteFailure> {
        let method = if body.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        let bytes = body.unwrap_or_default();
        let mut builder = self.request_builder(credentials, method, path)?;
        if !bytes.is_empty() {
            builder = builder
                .header(CONTENT_TYPE, "application/json")
                .header(CONTENT_LENGTH, bytes.len());
        }
        let mut request = builder
            .body(Full::new(bytes))
            .map_err(request_build_failed)?;
        request.headers_mut().extend(headers);
        self.send(
            request,
            async { tokio::time::sleep(REMOTE_IO_TIMEOUT).await },
            receive,
        )
        .await
    }

    pub(crate) fn request_builder(
        &self,
        credentials: Option<&Credentials>,
        method: Method,
        path: &str,
    ) -> Result<http::request::Builder, RemoteError> {
        let host_header = &self.host_header;
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(
                HOST,
                HeaderValue::from_str(host_header)
                    .map_err(|error| RemoteError::new("invalid_host_header", error.to_string()))?,
            )
            .header(CONNECTION, HeaderValue::from_static("close"));
        if let Some(Credentials {
            bearer_token,
            ws_binding_token,
        }) = credentials
        {
            let mut binding = HeaderValue::from_str(ws_binding_token).map_err(|_| {
                RemoteError::new("invalid_ws_binding", "invalid session credential")
            })?;
            binding.set_sensitive(true);
            builder = builder
                .header(AUTHORIZATION, authorization(bearer_token)?)
                .header(WS_BINDING_HEADER_NAME, binding);
        }

        Ok(builder)
    }

    pub(crate) async fn send<B, T, F>(
        &self,
        request: Request<B>,
        deadline: impl Future<Output = ()>,
        receive: impl FnOnce(http::Response<hyper::body::Incoming>) -> F,
    ) -> Result<T, RemoteFailure>
    where
        B: hyper::body::Body<Data = Bytes, Error = std::convert::Infallible> + Send + 'static,
        F: Future<Output = Result<T, RemoteFailure>>,
    {
        let stream = self.open_stream().await?;
        let (mut sender, connection) =
            http1::handshake(TokioIo::new(stream))
                .await
                .map_err(|error| {
                    RemoteError::new(
                        "http_handshake_failed",
                        format!("HTTP/1.1 connection handshake failed: {error}"),
                    )
                })?;

        let exchange = async move {
            let response = tokio::select! {
                () = deadline => return Err(RemoteError::new("request_timeout", "timed out waiting for response headers").into()),
                result = sender.send_request(request) => result.map_err(|error| RemoteError::new("request_failed", format!("HTTP request failed: {error}")))?,
            };
            receive(response).await
        };
        tokio::pin!(exchange);
        tokio::select! {
            result = &mut exchange => result,
            _ = connection => exchange.await,
        }
    }
}

pub(crate) fn request_build_failed(_: http::Error) -> RemoteError {
    RemoteError::new("request_build_failed", "cannot build HTTP request")
}

pub(crate) async fn collect_response(
    response: http::Response<hyper::body::Incoming>,
) -> Result<(StatusCode, Bytes), RemoteFailure> {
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

    Ok((status, collected))
}
