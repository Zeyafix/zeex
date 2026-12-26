use std::fmt::Write as _;
use std::fs;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http::{Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use zeex_client::update::{
    UpdateClient, UpdateClientConfig, UpdateClientError, UpdateDownloadProgress,
};
use zeex_core::{UpdateError, UpdatePlatform, UpdateStatus};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn create(label: &str) -> TestResult<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = std::env::temp_dir().join(format!(
            "zeex-client-update-{label}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let mut out = String::with_capacity(64);
    for b in hasher.finalize() {
        let _ = write!(out, "{b:02x}");
    }
    out
}

async fn spawn_mock_release_server(
    asset_bytes: Vec<u8>,
    sha_override: Option<String>,
) -> TestResult<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let asset = Arc::new(asset_bytes);
    let sha_line = Arc::new(format!(
        "{}  ZeEx-0.2.0-windows-x64.exe\n",
        sha_override.unwrap_or_else(|| sha256_hex(&asset))
    ));
    let handle = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let asset = Arc::clone(&asset);
            let sha_line = Arc::clone(&sha_line);
            tokio::spawn(async move {
                let svc = service_fn(move |req: http::Request<Incoming>| {
                    let asset = Arc::clone(&asset);
                    let sha_line = Arc::clone(&sha_line);
                    async move {
                        let path = req.uri().path();
                        let resp = match path {
                            "/releases/latest" => {
                                let body = json!({
                                    "tag_name": "v0.2.0",
                                    "draft": false,
                                    "prerelease": false,
                                    "published_at": "2026-12-26T16:00:00Z",
                                    "body": "## Fixed\n- Keep open tabs after restart\n\n## Added\n- Verified in-app updates\n",
                                    "assets": [
                                        {
                                            "name": "ZeEx-0.2.0-windows-x64.exe",
                                            "browser_download_url": format!("http://{addr}/redirect/ZeEx-0.2.0-windows-x64.exe"),
                                            "size": asset.len()
                                        },
                                        {
                                            "name": "ZeEx-0.2.0-windows-x64.exe.sha256",
                                            "browser_download_url": format!("http://{addr}/assets/ZeEx-0.2.0-windows-x64.exe.sha256"),
                                            "size": sha_line.len()
                                        }
                                    ]
                                })
                                .to_string();
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("Content-Type", "application/json")
                                    .body(Full::new(Bytes::from(body)))
                            }
                            "/redirect/ZeEx-0.2.0-windows-x64.exe" => Response::builder()
                                .status(StatusCode::FOUND)
                                .header(
                                    "Location",
                                    format!("http://{addr}/assets/ZeEx-0.2.0-windows-x64.exe"),
                                )
                                .body(Full::new(Bytes::new())),
                            "/assets/ZeEx-0.2.0-windows-x64.exe" => Response::builder()
                                .status(StatusCode::OK)
                                .header("Content-Length", asset.len().to_string())
                                .body(Full::new(Bytes::copy_from_slice(&asset))),
                            "/assets/ZeEx-0.2.0-windows-x64.exe.sha256" => Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::from(sha_line.as_bytes().to_vec()))),
                            _ => Response::builder()
                                .status(StatusCode::NOT_FOUND)
                                .body(Full::new(Bytes::new())),
                        };
                        Ok::<_, http::Error>(
                            resp.unwrap_or_else(|_| Response::new(Full::new(Bytes::new()))),
                        )
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    Ok((addr, handle))
}

#[tokio::test]
async fn update_client_downloads_through_redirect_verifies_sha256_and_supports_cancel() -> TestResult
{
    let payload = vec![b'Z'; 64 * 1024];
    let expected_sha = sha256_hex(&payload);
    let (addr, server) = spawn_mock_release_server(payload.clone(), None).await?;
    let client = UpdateClient::new(UpdateClientConfig {
        releases_url: format!("http://{addr}/releases/latest"),
        allow_local_http: true,
        max_redirects: 3,
    })?;

    let report = client
        .check_for_update("0.1.0", UpdatePlatform::WindowsX64)
        .await?;
    assert_eq!(report.status, UpdateStatus::UpdateAvailable);
    let release = report.release.ok_or("missing available release")?;

    let temp = TempDir::create("valid")?;
    let cancel = AtomicBool::new(false);
    let saw_progress = AtomicBool::new(false);
    let downloaded = client
        .download_and_verify(&release, &temp.0, &cancel, |p: UpdateDownloadProgress| {
            if p.downloaded_bytes > 0 {
                saw_progress.store(true, Ordering::Relaxed);
            }
        })
        .await?;
    assert!(saw_progress.load(Ordering::Relaxed));
    assert_eq!(downloaded.sha256, expected_sha);
    assert_eq!(fs::read(&downloaded.path)?, payload);

    let cancel_now = AtomicBool::new(true);
    let cancelled = client
        .download_and_verify(&release, &temp.0, &cancel_now, |_| {})
        .await;
    assert!(matches!(cancelled, Err(UpdateClientError::Cancelled)));
    assert!(!temp.0.join("ZeEx-0.2.0-windows-x64.exe.part").exists());

    server.abort();
    Ok(())
}

#[tokio::test]
async fn update_client_refuses_corrupted_sha256_and_cleans_up_part_file() -> TestResult {
    let payload = b"corrupted payload".to_vec();
    let (addr, server) = spawn_mock_release_server(payload, Some("0".repeat(64))).await?;
    let client = UpdateClient::new(UpdateClientConfig {
        releases_url: format!("http://{addr}/releases/latest"),
        allow_local_http: true,
        max_redirects: 3,
    })?;

    let report = client
        .check_for_update("0.1.0", UpdatePlatform::WindowsX64)
        .await?;
    let release = report.release.ok_or("missing release")?;
    let temp = TempDir::create("bad-sha")?;
    let cancel = AtomicBool::new(false);
    let result = client
        .download_and_verify(&release, &temp.0, &cancel, |_| {})
        .await;
    assert!(matches!(
        result,
        Err(UpdateClientError::Core(
            UpdateError::ChecksumMismatch { .. }
        ))
    ));
    assert!(!temp.0.join("ZeEx-0.2.0-windows-x64.exe").exists());
    assert!(!temp.0.join("ZeEx-0.2.0-windows-x64.exe.part").exists());

    server.abort();
    Ok(())
}
