use std::error::Error;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::{self, Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use png::{BitDepth, ColorType as PngColorType, Compression, Encoder as PngEncoder};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::timeout;
use zeex_client::{Client, Endpoint};
use zeex_core::{CoreCommand, CoreEvent, SessionId};
use zeex_server::auth::QrPairingPayload;
use zeex_server::server::PcAccessServer;
use zeex_server::transport::NetworkIdentity;

pub(crate) type TestResult<T = ()> = Result<T, Box<dyn Error>>;
static PARITY_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn create(label: &str) -> TestResult<Self> {
        let root = repo_root()?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let seq = PARITY_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = root.join("temp").join(format!(
            "zeex-parity-{label}-{}-{nanos}-{seq}",
            process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn repo_root() -> TestResult<PathBuf> {
    if cfg!(target_os = "android") {
        return Ok(std::env::current_dir()?);
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("failed to resolve workspace root")?;
    Ok(root.to_path_buf())
}

pub(crate) fn cli_binary() -> &'static str {
    if cfg!(target_os = "android") {
        "./zeex-cli"
    } else {
        env!("CARGO_BIN_EXE_zeex-cli")
    }
}

pub(crate) fn network(id: u8) -> TestResult<NetworkIdentity> {
    Ok(NetworkIdentity::new(
        format!("wifi:parity-{id}"),
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 42, id))],
    )?)
}

fn make_test_png(width: u32, height: u32) -> TestResult<Vec<u8>> {
    let mut output = Vec::new();
    let mut encoder = PngEncoder::new(&mut output, width, height);
    encoder.set_color(PngColorType::Rgba);
    encoder.set_depth(BitDepth::Eight);
    encoder.set_compression(Compression::Fast);
    let mut writer = encoder.write_header()?;
    let mut rgba = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for y in 0..height {
        for x in 0..width {
            let r = u8::try_from((x * 50) % 256).unwrap_or(0);
            let g = u8::try_from((y * 70) % 256).unwrap_or(0);
            rgba.extend_from_slice(&[r, g, 180, 255]);
        }
    }
    writer.write_image_data(&rgba)?;
    writer.finish()?;
    Ok(output)
}

pub(crate) fn data_type(payload: &Value) -> Option<&str> {
    payload.pointer("/data/type").and_then(Value::as_str)
}

pub(crate) struct CliSession {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<std::io::Result<String>>,
    stderr_lines: mpsc::Receiver<std::io::Result<String>>,
    reader: Option<std::thread::JoinHandle<()>>,
    err_reader: Option<std::thread::JoinHandle<()>>,
}

impl CliSession {
    pub(crate) async fn spawn_and_approve(
        server: &PcAccessServer,
        phone_id: &SessionId,
        server_url: &str,
        fingerprint: Option<&str>,
        download_root: Option<&Path>,
        upload_root: Option<&Path>,
    ) -> TestResult<Self> {
        let mut command = Command::new(cli_binary());
        command
            .args(["--json", "session", "--events", "--server-url", server_url])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(pin) = fingerprint {
            command.args(["--tls-fingerprint", pin]);
        }
        if let Some(root) = download_root {
            command.arg("--download-root").arg(root);
        }
        if let Some(root) = upload_root {
            command.arg("--upload-root").arg(root);
        }
        let mut child = command.spawn()?;
        let stdin = child.stdin.take().ok_or("missing cli stdin")?;
        let stdout = child.stdout.take().ok_or("missing cli stdout")?;
        let stderr = child.stderr.take().ok_or("missing cli stderr")?;
        let (tx, lines) = mpsc::channel(32);
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if tx.blocking_send(line).is_err() {
                    break;
                }
            }
        });
        let (err_tx, mut stderr_lines) = mpsc::channel(32);
        let err_reader = std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                if err_tx.blocking_send(line).is_err() {
                    break;
                }
            }
        });
        let first_err = timeout(Duration::from_secs(10), stderr_lines.recv())
            .await?
            .ok_or("missing pairing_pending stderr line")??;
        let pending: Value = serde_json::from_str(&first_err)?;
        assert_eq!(data_type(&pending), Some("pairing_pending"));
        let challenge_id = pending
            .pointer("/data/challengeId")
            .and_then(Value::as_str)
            .ok_or("missing challengeId")?
            .to_owned();
        let cli_code = pending
            .pointer("/data/verificationCode")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let CoreEvent::PendingPcPairingsListed { requests, .. } = server
            .execute_phone_command(CoreCommand::ListPendingPcPairings {
                session_id: phone_id.clone(),
            })
            .await?
        else {
            return Err("expected pending pairings list".into());
        };
        let matching = requests
            .iter()
            .find(|item| item.challenge_id == challenge_id)
            .ok_or("pending cli pairing missing on phone")?;
        assert_eq!(matching.verification_code, cli_code);
        server
            .execute_phone_command(CoreCommand::ApprovePcPairing {
                session_id: phone_id.clone(),
                challenge_id,
                verification_nonce: None,
                observed_cert_sha256: None,
                client_label: None,
            })
            .await?;
        Ok(Self {
            child: Some(child),
            stdin: Some(stdin),
            lines,
            stderr_lines,
            reader: Some(reader),
            err_reader: Some(err_reader),
        })
    }

    pub(crate) fn send(&mut self, json_line: &str) -> TestResult {
        let stdin = self.stdin.as_mut().ok_or("cli stdin already closed")?;
        writeln!(stdin, "{json_line}")?;
        stdin.flush()?;
        Ok(())
    }

    async fn next_json(&mut self) -> TestResult<Value> {
        let line = timeout(Duration::from_secs(10), self.lines.recv())
            .await?
            .ok_or("cli stdout closed unexpectedly")??;
        Ok(serde_json::from_str(&line)?)
    }

    pub(crate) async fn next_non_update(&mut self) -> TestResult<Value> {
        loop {
            let payload = self.next_json().await?;
            if data_type(&payload) != Some("session_update") {
                return Ok(payload);
            }
        }
    }

    pub(crate) async fn send_and_recv(&mut self, json_line: &str) -> TestResult<Value> {
        self.send(json_line)?;
        self.next_non_update().await
    }

    pub(crate) async fn wait_for_fs_change(&mut self, expected_path: &str) -> TestResult {
        for _ in 0..16 {
            let payload = self.next_json().await?;
            if data_type(&payload) == Some("session_update")
                && payload.pointer("/data/update/type").and_then(Value::as_str)
                    == Some("fs_changed")
                && payload
                    .pointer("/data/update/affectedPaths")
                    .and_then(Value::as_array)
                    .is_some_and(|paths| {
                        paths
                            .iter()
                            .any(|entry| entry.as_str() == Some(expected_path))
                    })
            {
                return Ok(());
            }
        }
        Err(format!("did not receive CLI fs_changed for {expected_path}").into())
    }

    pub(crate) async fn wait_terminated(mut self) -> TestResult<(process::ExitStatus, String)> {
        timeout(Duration::from_secs(5), async {
            while self.lines.recv().await.is_some() {}
        })
        .await?;
        self.finish_async().await
    }

    pub(crate) async fn finish_async(mut self) -> TestResult<(process::ExitStatus, String)> {
        drop(self.stdin.take());
        let mut stderr = Vec::new();
        while let Some(line) = timeout(Duration::from_secs(5), self.stderr_lines.recv()).await? {
            stderr.push(line?);
        }
        let mut child = self.child.take().ok_or("cli child already finished")?;
        let status = child.wait()?;
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        if let Some(err_reader) = self.err_reader.take() {
            let _ = err_reader.join();
        }
        Ok((status, stderr.join("\n")))
    }
}

impl Drop for CliSession {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        if let Some(err_reader) = self.err_reader.take() {
            let _ = err_reader.join();
        }
    }
}

pub(crate) async fn start_tls_server(
    label: &str,
) -> TestResult<(ScratchDir, PcAccessServer, String, String, SessionId)> {
    let dir = ScratchDir::create(label)?;
    let state = dir.path().join("state");
    let storage = dir.path().join("storage");
    fs::create_dir_all(storage.join("docs"))?;
    fs::create_dir_all(storage.join("media"))?;
    fs::create_dir_all(storage.join("shared"))?;
    fs::write(storage.join("docs/seed.txt"), b"seed")?;
    fs::write(storage.join("media/photo.png"), make_test_png(4, 2)?)?;
    fs::write(storage.join("shared/agent.txt"), b"agent")?;
    let server = PcAccessServer::with_state_and_storage_dir(&state, &storage)?;
    server.enable_with_ephemeral_port(network(1)?).await?;
    let port = server.local_addr().await.ok_or("missing listener")?.port();
    let pin = server
        .leaf_sha256_fingerprint()
        .await
        .ok_or("missing tls fingerprint")?;
    let url = format!("https://127.0.0.1:{port}");
    let phone_id = SessionId::new("android-phone")?;
    Ok((dir, server, url, pin, phone_id))
}

pub(crate) async fn pair_windows_client_via_qr(
    server: &PcAccessServer,
    url: &str,
    phone_id: &SessionId,
) -> TestResult<Client> {
    let pending = Endpoint::start_qr_pairing(url, None, Some("Windows ZeEx".into())).await?;
    let parsed = QrPairingPayload::parse(pending.qr_payload())?;
    assert_eq!(parsed.challenge_id, pending.challenge_id());
    assert!(pending.claim().await?.is_none());
    let approved = server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: phone_id.clone(),
            challenge_id: parsed.challenge_id,
            verification_nonce: Some(parsed.verification_nonce),
            observed_cert_sha256: parsed.cert_sha256,
            client_label: Some("Windows ZeEx".into()),
        })
        .await?;
    assert!(matches!(approved, CoreEvent::PcPairingApproved { .. }));
    let client = pending
        .claim()
        .await?
        .ok_or("expected approved QR client")?;
    Ok(client)
}

pub(crate) async fn assert_cli_command_rejected(
    server: &PcAccessServer,
    phone_id: &SessionId,
    url: &str,
    pin: &str,
    command_json: &str,
    download_root: Option<&Path>,
    expected_code: &str,
) -> TestResult {
    let mut cli = CliSession::spawn_and_approve(
        server,
        phone_id,
        url,
        Some(pin),
        download_root,
        download_root,
    )
    .await?;
    cli.send(command_json)?;
    let (status, stderr) = cli.finish_async().await?;
    assert!(!status.success());
    let parsed: Value = serde_json::from_str(stderr.trim())?;
    assert_eq!(
        parsed.pointer("/data/code").and_then(Value::as_str),
        Some(expected_code)
    );
    Ok(())
}
