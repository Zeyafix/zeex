use std::fmt::{self, Write as _};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use http::header::{ACCEPT, CONNECTION, CONTENT_LENGTH, HOST, LOCATION, USER_AGENT};
use http::{HeaderValue, Method, Request, StatusCode};
use http_body_util::{BodyExt, Empty};
use hyper::body::Incoming;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use rustls::version::{TLS12, TLS13};
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::ServerName;
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use zeex_core::{
    APP_VERSION, AvailableRelease, DEFAULT_RELEASES_URL, MAX_RELEASE_METADATA_BYTES,
    MAX_SHA256_FILE_BYTES, MAX_UPDATE_ASSET_BYTES, UpdateCheckReport, UpdateError, UpdatePlatform,
    parse_github_release_json, parse_sha256_checksum, validate_update_url, verify_sha256_hex,
};

use crate::transport::RemoteIo;

const UPDATE_IO_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_MAX_REDIRECTS: usize = 5;

#[derive(Debug, Clone)]
pub struct UpdateClientConfig {
    pub releases_url: String,
    pub allow_local_http: bool,
    pub max_redirects: usize,
}

impl Default for UpdateClientConfig {
    fn default() -> Self {
        Self {
            releases_url: DEFAULT_RELEASES_URL.to_owned(),
            allow_local_http: false,
            max_redirects: DEFAULT_MAX_REDIRECTS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateDownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedUpdateDownload {
    pub path: PathBuf,
    pub sha256: String,
    pub bytes_written: u64,
    pub version: String,
}

#[derive(Debug)]
pub enum UpdateClientError {
    Core(UpdateError),
    Network(String),
    HttpStatus { status: u16, url: String },
    TooManyRedirects { max_redirects: usize },
    Cancelled,
    Io(String),
}

impl fmt::Display for UpdateClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core(err) => err.fmt(f),
            Self::Network(detail) => write!(f, "network error: {detail}"),
            Self::HttpStatus { status, url } => write!(f, "HTTP {status} fetching {url}"),
            Self::TooManyRedirects { max_redirects } => {
                write!(f, "exceeded maximum redirect limit ({max_redirects})")
            }
            Self::Cancelled => f.write_str("update download cancelled"),
            Self::Io(detail) => write!(f, "file I/O error: {detail}"),
        }
    }
}

impl std::error::Error for UpdateClientError {}

impl From<UpdateError> for UpdateClientError {
    fn from(value: UpdateError) -> Self {
        Self::Core(value)
    }
}

#[derive(Debug, Clone)]
pub struct UpdateClient {
    config: UpdateClientConfig,
    tls_config: Arc<ClientConfig>,
}

struct ParsedUrl {
    https: bool,
    host: String,
    port: u16,
    host_header: String,
    path_and_query: String,
}

fn parse_url(raw: &str, allow_local_http: bool) -> Result<ParsedUrl, UpdateClientError> {
    validate_update_url(raw, allow_local_http)?;
    let (https, rest) = if let Some(after) = raw.strip_prefix("https://") {
        (true, after)
    } else if let Some(after) = raw.strip_prefix("http://") {
        (false, after)
    } else {
        return Err(UpdateError::InsecureUrl {
            url: raw.to_owned(),
        }
        .into());
    };
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => {
            let auth = rest.get(..idx).unwrap_or("");
            let path = rest.get(idx..).unwrap_or("/");
            (auth, path.to_owned())
        }
        None => (rest, String::from("/")),
    };
    let default_port = if https { 443 } else { 80 };
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((ipv6, suffix)) = bracketed.split_once(']') else {
            return Err(UpdateError::InsecureUrl {
                url: raw.to_owned(),
            }
            .into());
        };
        let port = match suffix.strip_prefix(':') {
            Some(port_str) => port_str
                .parse::<u16>()
                .map_err(|_| UpdateError::InsecureUrl {
                    url: raw.to_owned(),
                })?,
            None if suffix.is_empty() => default_port,
            None => {
                return Err(UpdateError::InsecureUrl {
                    url: raw.to_owned(),
                }
                .into());
            }
        };
        (ipv6.to_owned(), port)
    } else if let Some((h, port_str)) = authority.rsplit_once(':') {
        let port = port_str
            .parse::<u16>()
            .map_err(|_| UpdateError::InsecureUrl {
                url: raw.to_owned(),
            })?;
        (h.to_owned(), port)
    } else {
        (authority.to_owned(), default_port)
    };
    if host.is_empty() {
        return Err(UpdateError::InsecureUrl {
            url: raw.to_owned(),
        }
        .into());
    }
    let host_header = if port == default_port {
        if host.contains(':') {
            format!("[{host}]")
        } else {
            host.clone()
        }
    } else if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    Ok(ParsedUrl {
        https,
        host,
        port,
        host_header,
        path_and_query,
    })
}

fn build_tls_config() -> Result<Arc<ClientConfig>, UpdateClientError> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls_rustcrypto::provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13, &TLS12])
        .map_err(|err| UpdateClientError::Network(err.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

fn resolve_redirect(base: &ParsedUrl, location: &str) -> String {
    let trimmed = location.trim();
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        return trimmed.to_owned();
    }
    let scheme = if base.https { "https" } else { "http" };
    if trimmed.starts_with('/') {
        format!("{scheme}://{}{trimmed}", base.host_header)
    } else {
        format!("{scheme}://{}/{trimmed}", base.host_header)
    }
}

fn encode_sha256_hex(digest: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    encode_sha256_hex(&hasher.finalize())
}

impl UpdateClient {
    pub fn new(config: UpdateClientConfig) -> Result<Self, UpdateClientError> {
        Ok(Self {
            config,
            tls_config: build_tls_config()?,
        })
    }

    pub async fn check_for_update(
        &self,
        current_version: &str,
        platform: UpdatePlatform,
    ) -> Result<UpdateCheckReport, UpdateClientError> {
        let body = self
            .fetch_bounded_bytes(
                &self.config.releases_url,
                "application/vnd.github+json",
                MAX_RELEASE_METADATA_BYTES,
            )
            .await?;
        parse_github_release_json(
            &body,
            current_version,
            platform,
            self.config.allow_local_http,
        )
        .map_err(UpdateClientError::from)
    }

    pub async fn download_and_verify<F>(
        &self,
        release: &AvailableRelease,
        dest_dir: &Path,
        cancel: &AtomicBool,
        on_progress: F,
    ) -> Result<VerifiedUpdateDownload, UpdateClientError>
    where
        F: Fn(UpdateDownloadProgress),
    {
        if cancel.load(Ordering::Relaxed) {
            return Err(UpdateClientError::Cancelled);
        }
        let sha_bytes = self
            .fetch_bounded_bytes(
                &release.asset.sha256_url,
                "text/plain",
                MAX_SHA256_FILE_BYTES,
            )
            .await?;
        let sha_text =
            std::str::from_utf8(&sha_bytes).map_err(|_| UpdateError::InvalidChecksumFile {
                detail: String::from("checksum file is not valid UTF-8"),
            })?;
        let expected_sha256 = parse_sha256_checksum(sha_text, &release.asset.name)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(UpdateClientError::Cancelled);
        }

        fs::create_dir_all(dest_dir).map_err(|err| UpdateClientError::Io(err.to_string()))?;
        let final_path = dest_dir.join(&release.asset.name);
        let part_path = dest_dir.join(format!("{}.part", release.asset.name));
        let _ = fs::remove_file(&part_path);

        let stream_result = self
            .stream_to_part_file(
                &release.asset.download_url,
                &part_path,
                Some(release.asset.size_bytes),
                cancel,
                on_progress,
            )
            .await;

        let (bytes_written, actual_sha256) = match stream_result {
            Ok(outcome) => outcome,
            Err(err) => {
                let _ = fs::remove_file(&part_path);
                return Err(err);
            }
        };

        if let Err(err) = verify_sha256_hex(&actual_sha256, &expected_sha256) {
            let _ = fs::remove_file(&part_path);
            return Err(err.into());
        }

        if final_path.exists() {
            let _ = fs::remove_file(&final_path);
        }
        fs::rename(&part_path, &final_path).map_err(|err| {
            let _ = fs::remove_file(&part_path);
            UpdateClientError::Io(err.to_string())
        })?;

        Ok(VerifiedUpdateDownload {
            path: final_path,
            sha256: expected_sha256,
            bytes_written,
            version: release.version.clone(),
        })
    }

    async fn open_response(
        &self,
        initial_url: &str,
        accept: &str,
    ) -> Result<(http::Response<Incoming>, tokio::task::JoinHandle<()>), UpdateClientError> {
        let mut current_url = initial_url.to_owned();
        for _ in 0..=self.config.max_redirects {
            let parsed = parse_url(&current_url, self.config.allow_local_http)?;
            let io = self.connect(&parsed).await?;
            let (mut sender, conn) = timeout(UPDATE_IO_TIMEOUT, http1::handshake(TokioIo::new(io)))
                .await
                .map_err(|_| UpdateClientError::Network(String::from("HTTP handshake timed out")))?
                .map_err(|err| UpdateClientError::Network(err.to_string()))?;
            let conn_task = tokio::spawn(async move {
                let _ = conn.await;
            });

            let ua = format!("ZeEx/{APP_VERSION}");
            let mut req = Request::builder()
                .method(Method::GET)
                .uri(&parsed.path_and_query)
                .header(HOST, &parsed.host_header)
                .header(USER_AGENT, ua)
                .header(ACCEPT, accept)
                .header(CONNECTION, HeaderValue::from_static("close"))
                .body(Empty::<Bytes>::new())
                .map_err(|err| UpdateClientError::Network(err.to_string()))?;
            req.headers_mut().insert(
                "X-GitHub-Api-Version",
                HeaderValue::from_static("2022-11-28"),
            );

            let response = timeout(UPDATE_IO_TIMEOUT, sender.send_request(req))
                .await
                .map_err(|_| UpdateClientError::Network(String::from("HTTP request timed out")))?
                .map_err(|err| UpdateClientError::Network(err.to_string()))?;

            let status = response.status();
            if matches!(
                status,
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            ) {
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| UpdateClientError::HttpStatus {
                        status: status.as_u16(),
                        url: current_url.clone(),
                    })?;
                current_url = resolve_redirect(&parsed, location);
                conn_task.abort();
                continue;
            }
            if !status.is_success() {
                conn_task.abort();
                return Err(UpdateClientError::HttpStatus {
                    status: status.as_u16(),
                    url: current_url,
                });
            }
            return Ok((response, conn_task));
        }
        Err(UpdateClientError::TooManyRedirects {
            max_redirects: self.config.max_redirects,
        })
    }

    async fn connect(&self, parsed: &ParsedUrl) -> Result<RemoteIo, UpdateClientError> {
        let tcp = timeout(
            UPDATE_IO_TIMEOUT,
            TcpStream::connect((parsed.host.as_str(), parsed.port)),
        )
        .await
        .map_err(|_| UpdateClientError::Network(String::from("TCP connect timed out")))?
        .map_err(|err| UpdateClientError::Network(err.to_string()))?;
        if !parsed.https {
            return Ok(RemoteIo::Plain(tcp));
        }
        let server_name = ServerName::try_from(parsed.host.clone())
            .map_err(|err| UpdateClientError::Network(err.to_string()))?;
        let connector = TlsConnector::from(Arc::clone(&self.tls_config));
        let tls = timeout(UPDATE_IO_TIMEOUT, connector.connect(server_name, tcp))
            .await
            .map_err(|_| UpdateClientError::Network(String::from("TLS handshake timed out")))?
            .map_err(|err| UpdateClientError::Network(err.to_string()))?;
        Ok(RemoteIo::Tls(Box::new(tls)))
    }

    async fn fetch_bounded_bytes(
        &self,
        url: &str,
        accept: &str,
        limit: usize,
    ) -> Result<Vec<u8>, UpdateClientError> {
        let (response, conn_task) = self.open_response(url, accept).await?;
        let mut body = response.into_body();
        let mut out = Vec::new();
        while let Some(frame_res) = timeout(UPDATE_IO_TIMEOUT, body.frame())
            .await
            .map_err(|_| UpdateClientError::Network(String::from("response read timed out")))?
        {
            let frame = frame_res.map_err(|err| UpdateClientError::Network(err.to_string()))?;
            if let Some(chunk) = frame.data_ref() {
                if out.len().saturating_add(chunk.len()) > limit {
                    conn_task.abort();
                    return Err(UpdateError::MetadataTooLarge {
                        bytes: out.len().saturating_add(chunk.len()),
                        limit,
                    }
                    .into());
                }
                out.extend_from_slice(chunk);
            }
        }
        conn_task.abort();
        Ok(out)
    }

    async fn stream_to_part_file<F>(
        &self,
        url: &str,
        part_path: &Path,
        fallback_total: Option<u64>,
        cancel: &AtomicBool,
        on_progress: F,
    ) -> Result<(u64, String), UpdateClientError>
    where
        F: Fn(UpdateDownloadProgress),
    {
        let (response, conn_task) = self.open_response(url, "application/octet-stream").await?;
        let total_bytes = response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .or(fallback_total);
        if let Some(total) = total_bytes
            && total > MAX_UPDATE_ASSET_BYTES
        {
            conn_task.abort();
            return Err(UpdateError::AssetTooLarge {
                bytes: total,
                limit: MAX_UPDATE_ASSET_BYTES,
            }
            .into());
        }

        let mut file =
            File::create(part_path).map_err(|err| UpdateClientError::Io(err.to_string()))?;
        let mut hasher = Sha256::new();
        let mut downloaded = 0_u64;
        let mut body = response.into_body();
        while let Some(frame_res) = timeout(UPDATE_IO_TIMEOUT, body.frame())
            .await
            .map_err(|_| UpdateClientError::Network(String::from("download timed out")))?
        {
            if cancel.load(Ordering::Relaxed) {
                conn_task.abort();
                return Err(UpdateClientError::Cancelled);
            }
            let frame = frame_res.map_err(|err| UpdateClientError::Network(err.to_string()))?;
            if let Some(chunk) = frame.data_ref() {
                downloaded = downloaded.saturating_add(chunk.len() as u64);
                if downloaded > MAX_UPDATE_ASSET_BYTES {
                    conn_task.abort();
                    return Err(UpdateError::AssetTooLarge {
                        bytes: downloaded,
                        limit: MAX_UPDATE_ASSET_BYTES,
                    }
                    .into());
                }
                file.write_all(chunk)
                    .map_err(|err| UpdateClientError::Io(err.to_string()))?;
                hasher.update(chunk);
                on_progress(UpdateDownloadProgress {
                    downloaded_bytes: downloaded,
                    total_bytes,
                });
            }
        }
        file.flush()
            .map_err(|err| UpdateClientError::Io(err.to_string()))?;
        conn_task.abort();
        let digest = hasher.finalize();
        Ok((downloaded, encode_sha256_hex(&digest)))
    }
}
