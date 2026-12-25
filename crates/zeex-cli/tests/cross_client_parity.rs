#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::{self, Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder, SamplingFactor};
use png::{BitDepth, ColorType as PngColorType, Compression, Encoder as PngEncoder};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::timeout;
use zeex_client::{Client, Endpoint, RemoteFailure, SessionUpdate, SessionUpdates};
use zeex_core::{
    ClientKind, ClipboardMode, CoreCommand, CoreEvent, OpenedTextDocument, RotationDirection,
    SessionAction, SessionId, StorageRoot, TextDocumentSaveMode, TransportSecurityMode,
    TrashItemId, ZeexError,
};
use zeex_protocol::PairingChallengeKind;
use zeex_server::auth::QrPairingPayload;
use zeex_server::server::PcAccessServer;
use zeex_server::transport::NetworkIdentity;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;
static PARITY_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct ScratchDir {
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

    fn path(&self) -> &Path {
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

fn cli_binary() -> &'static str {
    if cfg!(target_os = "android") {
        "./zeex-cli"
    } else {
        env!("CARGO_BIN_EXE_zeex-cli")
    }
}

fn network(id: u8) -> TestResult<NetworkIdentity> {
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

fn make_test_jpeg(width: u16, height: u16) -> TestResult<Vec<u8>> {
    let mut output = Vec::new();
    let mut encoder = JpegEncoder::new(&mut output, 90);
    encoder.set_sampling_factor(SamplingFactor::F_1_1);
    let mut rgb = Vec::with_capacity(usize::from(width) * usize::from(height) * 3);
    for y in 0..height {
        for x in 0..width {
            let r = u8::try_from((u32::from(x) * 16) % 256).unwrap_or(0);
            let g = u8::try_from((u32::from(y) * 24) % 256).unwrap_or(0);
            rgb.extend_from_slice(&[r, g, 200]);
        }
    }
    encoder.encode(&rgb, width, height, JpegColorType::Rgb)?;
    Ok(output)
}

fn data_type(payload: &Value) -> Option<&str> {
    payload.pointer("/data/type").and_then(Value::as_str)
}

struct CliSession {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<std::io::Result<String>>,
    stderr_lines: mpsc::Receiver<std::io::Result<String>>,
    reader: Option<std::thread::JoinHandle<()>>,
    err_reader: Option<std::thread::JoinHandle<()>>,
}

impl CliSession {
    async fn spawn_and_approve(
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

    fn send(&mut self, json_line: &str) -> TestResult {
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

    async fn next_non_update(&mut self) -> TestResult<Value> {
        loop {
            let payload = self.next_json().await?;
            if data_type(&payload) != Some("session_update") {
                return Ok(payload);
            }
        }
    }

    async fn send_and_recv(&mut self, json_line: &str) -> TestResult<Value> {
        self.send(json_line)?;
        self.next_non_update().await
    }

    async fn wait_for_fs_change(&mut self, expected_path: &str) -> TestResult {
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

    async fn wait_terminated(mut self) -> TestResult<(process::ExitStatus, String)> {
        timeout(Duration::from_secs(5), async {
            while self.lines.recv().await.is_some() {}
        })
        .await?;
        self.finish_async().await
    }

    async fn finish_async(mut self) -> TestResult<(process::ExitStatus, String)> {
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

async fn wait_for_client_fs_change(
    updates: &mut SessionUpdates<'_>,
    expected_path: &str,
) -> TestResult {
    for _ in 0..16 {
        let update = timeout(Duration::from_secs(5), updates.recv()).await??;
        if let SessionUpdate::FsChanged {
            own_change: false,
            affected_paths,
            ..
        } = update
            && affected_paths.iter().any(|path| path == expected_path)
        {
            return Ok(());
        }
    }
    Err(format!("did not receive client fs_changed for {expected_path}").into())
}

async fn start_tls_server(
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

async fn pair_windows_client_via_qr(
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

async fn assert_wrong_fingerprint_rejected(url: &str) -> TestResult {
    let bad_pin = "00".repeat(32);
    assert!(
        Endpoint::start_manual_pairing(url, Some(&bad_pin), None)
            .await
            .is_err()
    );

    let bad_cli = Command::new(cli_binary())
        .args([
            "--json",
            "session",
            "--server-url",
            url,
            "--tls-fingerprint",
            &bad_pin,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;
    assert!(!bad_cli.status.success());
    let stderr = String::from_utf8_lossy(&bad_cli.stderr).to_lowercase();
    assert!(stderr.contains("fingerprint") || stderr.contains("tls"));
    Ok(())
}

async fn assert_cli_command_rejected(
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

async fn assert_remote_policy_mutations_denied(
    server: &PcAccessServer,
    url: &str,
    pin: &str,
    windows: &Client,
    phone_id: &SessionId,
) -> TestResult {
    let mut http_settings = server.settings().await;
    http_settings.security_mode = TransportSecurityMode::HttpTrustedNetwork;
    http_settings.allow_http_override_acknowledged = true;

    let windows_policy = windows
        .execute(&CoreCommand::UpdatePcAccessTransport {
            session_id: windows.session_id().clone(),
            settings: http_settings.clone(),
        })
        .await;
    assert!(matches!(
        windows_policy,
        Err(RemoteFailure::Core(ZeexError::PermissionDenied { .. }))
    ));

    let windows_pending = windows
        .execute(&CoreCommand::ListPendingPcPairings {
            session_id: windows.session_id().clone(),
        })
        .await;
    assert!(matches!(
        windows_pending,
        Err(RemoteFailure::Core(ZeexError::PermissionDenied { .. }))
    ));

    let windows_revoke = windows
        .execute(&CoreCommand::RevokePcSession {
            session_id: windows.session_id().clone(),
            target_session_id: phone_id.clone(),
        })
        .await;
    assert!(matches!(
        windows_revoke,
        Err(RemoteFailure::Core(ZeexError::PermissionDenied { .. }))
    ));

    let cli_policy_cmd = serde_json::json!({
        "type": "update_pc_access_transport",
        "settings": http_settings,
    });
    assert_cli_command_rejected(
        server,
        phone_id,
        url,
        pin,
        &cli_policy_cmd.to_string(),
        None,
        "permission_denied",
    )
    .await?;

    assert_cli_command_rejected(
        server,
        phone_id,
        url,
        pin,
        r#"{"type":"list_pending_pc_pairings"}"#,
        None,
        "permission_denied",
    )
    .await?;
    Ok(())
}

async fn verify_session_isolation_snapshots(
    server: &PcAccessServer,
    phone_id: &SessionId,
    windows: &Client,
    cli_session_id: &SessionId,
) -> TestResult {
    let (phone_snap, win_snap, cli_snap) = server
        .with_runtime(|runtime| {
            Ok::<_, ZeexError>((
                runtime.sessions().session_snapshot(phone_id)?,
                runtime.sessions().session_snapshot(windows.session_id())?,
                runtime.sessions().session_snapshot(cli_session_id)?,
            ))
        })
        .await?;

    assert_eq!(phone_snap.client_kind, ClientKind::Android);
    assert_eq!(
        phone_snap.active_tab().map(|tab| tab.current_path.as_str()),
        Some("docs")
    );
    assert!(
        phone_snap.clipboard.as_ref().is_some_and(
            |clip| clip.mode == ClipboardMode::Copy && clip.entries == ["docs/seed.txt"]
        )
    );

    assert_eq!(
        win_snap.active_tab().map(|tab| tab.current_path.as_str()),
        Some("media")
    );
    assert!(win_snap.clipboard.is_none());
    assert!(
        win_snap
            .active_tab()
            .is_some_and(|tab| tab.selection.contains("media/photo.png"))
    );

    assert_eq!(
        cli_snap.active_tab().map(|tab| tab.current_path.as_str()),
        Some("shared")
    );
    assert!(cli_snap.clipboard.is_none());
    assert!(
        cli_snap
            .active_tab()
            .is_some_and(|tab| tab.selection.contains("shared/agent.txt"))
    );
    Ok(())
}

async fn verify_isolated_sessions_and_live_updates(
    server: &PcAccessServer,
    phone_id: &SessionId,
    windows: &Client,
    cli: &mut CliSession,
    cli_session_id: &SessionId,
) -> TestResult {
    let mut win_updates = windows.subscribe()?;

    server
        .execute_phone_command(CoreCommand::OpenTab {
            session_id: phone_id.clone(),
            path: "docs".into(),
        })
        .await?;
    server
        .execute_phone_command(CoreCommand::Session {
            session_id: phone_id.clone(),
            action: SessionAction::SelectOnly {
                path: "docs/seed.txt".into(),
            },
        })
        .await?;
    server
        .execute_phone_command(CoreCommand::Session {
            session_id: phone_id.clone(),
            action: SessionAction::CopySelected,
        })
        .await?;

    let CoreEvent::TabOpened {
        tab_id: win_extra_tab,
        ..
    } = windows
        .execute(&CoreCommand::OpenTab {
            session_id: windows.session_id().clone(),
            path: "media".into(),
        })
        .await?
    else {
        return Err("expected windows tab opened".into());
    };
    windows
        .execute(&CoreCommand::Session {
            session_id: windows.session_id().clone(),
            action: SessionAction::SelectOnly {
                path: "media/photo.png".into(),
            },
        })
        .await?;

    let cli_tab = cli
        .send_and_recv(r#"{"type":"open_tab","path":"shared"}"#)
        .await?;
    assert_eq!(data_type(&cli_tab), Some("tab_opened"));
    let cli_sel = cli
        .send_and_recv(
            r#"{"type":"session","action":{"type":"select_only","path":"shared/agent.txt"}}"#,
        )
        .await?;
    assert_eq!(data_type(&cli_sel), Some("session_state"));

    server
        .execute_phone_command(CoreCommand::CreateFile {
            session_id: phone_id.clone(),
            path: "docs/from-phone.txt".into(),
        })
        .await?;
    wait_for_client_fs_change(&mut win_updates, "docs/from-phone.txt").await?;
    cli.wait_for_fs_change("docs/from-phone.txt").await?;

    let cli_create = cli
        .send_and_recv(r#"{"type":"create_file","path":"shared/from-cli.txt"}"#)
        .await?;
    assert_eq!(data_type(&cli_create), Some("entry_created"));
    wait_for_client_fs_change(&mut win_updates, "shared/from-cli.txt").await?;

    verify_session_isolation_snapshots(server, phone_id, windows, cli_session_id).await?;

    windows
        .execute(&CoreCommand::CloseTab {
            session_id: windows.session_id().clone(),
            tab_id: win_extra_tab,
        })
        .await?;
    let still_alive = windows
        .execute(&CoreCommand::Session {
            session_id: windows.session_id().clone(),
            action: SessionAction::GetSnapshot,
        })
        .await?;
    assert!(matches!(still_alive, CoreEvent::SessionState { .. }));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phone_windows_and_cli_share_server_with_isolated_sessions_live_updates_and_policy_guards()
-> TestResult {
    let (_dir, server, url, pin, phone_id) = start_tls_server("sessions").await?;
    assert_wrong_fingerprint_rejected(&url).await?;

    let windows = pair_windows_client_via_qr(&server, &url, &phone_id).await?;
    let mut cli =
        CliSession::spawn_and_approve(&server, &phone_id, &url, Some(&pin), None, None).await?;

    let cli_snap_reply = cli
        .send_and_recv(r#"{"type":"session","action":{"type":"get_snapshot"}}"#)
        .await?;
    let cli_session_id = SessionId::new(
        cli_snap_reply
            .pointer("/data/snapshot/sessionId")
            .and_then(Value::as_str)
            .ok_or("missing cli session id")?,
    )?;
    assert_ne!(&cli_session_id, windows.session_id());

    assert_remote_policy_mutations_denied(&server, &url, &pin, &windows, &phone_id).await?;
    verify_isolated_sessions_and_live_updates(
        &server,
        &phone_id,
        &windows,
        &mut cli,
        &cli_session_id,
    )
    .await?;

    server
        .execute_phone_command(CoreCommand::RevokePcSession {
            session_id: phone_id.clone(),
            target_session_id: cli_session_id,
        })
        .await?;
    let (revoked_status, _) = cli.wait_terminated().await?;
    assert!(!revoked_status.success());

    let win_still_ok = windows
        .execute(&CoreCommand::ListDirectory {
            session_id: windows.session_id().clone(),
            tab_id: server
                .with_runtime(|runtime| {
                    Ok::<_, ZeexError>(
                        runtime
                            .sessions()
                            .session_snapshot(windows.session_id())?
                            .active_tab_id,
                    )
                })
                .await?,
            path: "shared".into(),
        })
        .await?;
    assert!(matches!(win_still_ok, CoreEvent::DirectoryListed { .. }));

    windows.disconnect().await;
    server.disable().await;
    Ok(())
}

async fn verify_conflict_cancel_and_trash_restore(
    server: &PcAccessServer,
    phone_id: &SessionId,
    windows: &Client,
    cli: &mut CliSession,
    storage: &Path,
) -> TestResult {
    let created = cli
        .send_and_recv(r#"{"type":"create_directory","path":"work"}"#)
        .await?;
    assert_eq!(data_type(&created), Some("entry_created"));

    fs::write(storage.join("work/source.txt"), b"source-body")?;
    fs::write(storage.join("work/target.txt"), b"keep-original")?;

    windows
        .execute(&CoreCommand::RenameEntry {
            session_id: windows.session_id().clone(),
            from_path: "work/source.txt".into(),
            to_path: "work/renamed.txt".into(),
        })
        .await?;
    fs::write(storage.join("docs/target.txt"), b"incoming-copy")?;

    let CoreEvent::ConflictRequired { conflict_id, .. } = server
        .execute_phone_command(CoreCommand::CopyEntries {
            session_id: phone_id.clone(),
            sources: vec!["docs/target.txt".into()],
            destination_dir: "work".into(),
            conflict_resolution: None,
        })
        .await?
    else {
        return Err("expected conflict on copy".into());
    };
    let cancelled = server
        .execute_phone_command(CoreCommand::CancelConflict {
            session_id: phone_id.clone(),
            conflict_id,
        })
        .await?;
    assert!(matches!(cancelled, CoreEvent::ConflictCancelled { .. }));
    assert_eq!(fs::read(storage.join("work/target.txt"))?, b"keep-original");

    let CoreEvent::TrashItemsMoved { items, .. } = windows
        .execute(&CoreCommand::MoveToTrash {
            session_id: windows.session_id().clone(),
            paths: vec!["work/renamed.txt".into()],
        })
        .await?
    else {
        return Err("expected move to trash".into());
    };
    let trash_id = items.first().ok_or("missing trashed item")?.id.clone();
    assert!(!storage.join("work/renamed.txt").exists());

    let cli_trash = cli.send_and_recv(r#"{"type":"list_trash"}"#).await?;
    let found_in_cli = cli_trash
        .pointer("/data/items")
        .and_then(Value::as_array)
        .is_some_and(|entries| {
            entries
                .iter()
                .any(|item| item.get("id").and_then(Value::as_str) == Some(trash_id.as_str()))
        });
    assert!(found_in_cli);

    server
        .execute_phone_command(CoreCommand::RestoreFromTrash {
            session_id: phone_id.clone(),
            item_ids: vec![TrashItemId::new(trash_id.as_str())?],
            conflict_resolution: None,
        })
        .await?;
    assert_eq!(fs::read(storage.join("work/renamed.txt"))?, b"source-body");
    Ok(())
}

async fn verify_text_crlf_and_image_rotation_parity(
    server: &PcAccessServer,
    phone_id: &SessionId,
    windows: &Client,
    cli: &mut CliSession,
    storage: &Path,
) -> TestResult {
    fs::write(storage.join("work/crlf.txt"), b"alpha\r\nbeta\r\n")?;
    let CoreEvent::TextDocumentOpened {
        outcome:
            OpenedTextDocument::Editable {
                document_id: win_doc,
                ..
            },
        ..
    } = windows
        .execute(&CoreCommand::OpenTextDocument {
            session_id: windows.session_id().clone(),
            path: "work/crlf.txt".into(),
            max_editable_bytes: None,
            window_bytes: None,
        })
        .await?
    else {
        return Err("expected editable text document".into());
    };

    let cli_open = cli
        .send_and_recv(r#"{"type":"open_text_document","path":"work/crlf.txt"}"#)
        .await?;
    let cli_stale_doc = cli_open
        .pointer("/data/outcome/documentId")
        .and_then(Value::as_str)
        .ok_or("missing cli document id")?
        .to_owned();

    windows
        .execute(&CoreCommand::UpdateTextDocument {
            session_id: windows.session_id().clone(),
            document_id: win_doc.clone(),
            content: "alpha\nbeta\nwindows".into(),
        })
        .await?;
    windows
        .execute(&CoreCommand::SaveTextDocument {
            session_id: windows.session_id().clone(),
            document_id: win_doc.clone(),
            mode: TextDocumentSaveMode::StrictRevision,
        })
        .await?;
    windows
        .execute(&CoreCommand::CloseTextDocument {
            session_id: windows.session_id().clone(),
            document_id: win_doc,
        })
        .await?;

    let cli_update = serde_json::json!({
        "type": "update_text_document",
        "documentId": cli_stale_doc,
        "content": "stale-edit",
    });
    assert_eq!(
        data_type(&cli.send_and_recv(&cli_update.to_string()).await?),
        Some("text_document_updated")
    );
    let cli_stale_save = serde_json::json!({
        "type": "save_text_document",
        "documentId": cli_stale_doc,
        "mode": "strict_revision",
    });
    let conflict_reply = cli.send_and_recv(&cli_stale_save.to_string()).await?;
    assert_eq!(
        data_type(&conflict_reply),
        Some("text_document_external_conflict")
    );
    let cli_close = serde_json::json!({
        "type": "close_text_document",
        "documentId": cli_stale_doc,
    });
    let _ = cli.send_and_recv(&cli_close.to_string()).await?;
    assert_eq!(
        fs::read(storage.join("work/crlf.txt"))?,
        b"alpha\r\nbeta\r\nwindows"
    );
    verify_image_rotation_parity(server, phone_id, windows, cli, storage).await
}

async fn verify_image_rotation_parity(
    server: &PcAccessServer,
    phone_id: &SessionId,
    windows: &Client,
    cli: &mut CliSession,
    storage: &Path,
) -> TestResult {
    fs::write(storage.join("media/rect.jpg"), make_test_jpeg(16, 8)?)?;
    windows
        .execute(&CoreCommand::RotateImage {
            session_id: windows.session_id().clone(),
            path: "media/photo.png".into(),
            direction: RotationDirection::Right90,
        })
        .await?;
    let cli_png_back = cli
        .send_and_recv(r#"{"type":"rotate_image","path":"media/photo.png","direction":"left90"}"#)
        .await?;
    assert_eq!(data_type(&cli_png_back), Some("image_rotated"));
    let CoreEvent::ImageInspected {
        metadata: png_meta, ..
    } = server
        .execute_phone_command(CoreCommand::InspectImage {
            session_id: phone_id.clone(),
            path: "media/photo.png".into(),
        })
        .await?
    else {
        return Err("expected png metadata".into());
    };
    assert_eq!((png_meta.display_width, png_meta.display_height), (4, 2));

    let cli_jpg_rot = cli
        .send_and_recv(r#"{"type":"rotate_image","path":"media/rect.jpg","direction":"right90"}"#)
        .await?;
    assert_eq!(data_type(&cli_jpg_rot), Some("image_rotated"));
    server
        .execute_phone_command(CoreCommand::RotateImage {
            session_id: phone_id.clone(),
            path: "media/rect.jpg".into(),
            direction: RotationDirection::Left90,
        })
        .await?;
    let CoreEvent::ImageInspected {
        metadata: jpg_meta, ..
    } = windows
        .execute(&CoreCommand::InspectImage {
            session_id: windows.session_id().clone(),
            path: "media/rect.jpg".into(),
        })
        .await?
    else {
        return Err("expected jpeg metadata".into());
    };
    assert_eq!((jpg_meta.display_width, jpg_meta.display_height), (16, 8));
    Ok(())
}

async fn verify_single_use_and_expiring_download_tokens(server: &PcAccessServer) -> TestResult {
    let now = PcAccessServer::now_unix_secs();
    let leaf = server.leaf_sha256_bytes().await;
    let leaf_hex = leaf.map(|bytes| {
        bytes.iter().fold(String::with_capacity(64), |mut acc, b| {
            use std::fmt::Write as _;
            let _ = write!(acc, "{b:02x}");
            acc
        })
    });
    let (token_session_id, issued, expiring) = server
        .with_auth_mut(|auth| {
            let challenge = auth.create_pairing_challenge(
                "127.0.0.1",
                PairingChallengeKind::Qr,
                "DownloadTokenCheck",
                TransportSecurityMode::Tls,
                None,
                leaf,
                now,
            )?;
            let nonce = challenge
                .verification_nonce
                .as_deref()
                .ok_or("missing qr nonce")?;
            auth.approve_pairing_challenge(
                &challenge.challenge_id,
                Some(nonce),
                leaf_hex.as_deref(),
                None,
                leaf,
                now,
            )?;
            let zeex_server::auth::PairingClaimOutcome::Approved(session) = auth
                .claim_pairing_challenge(
                    "127.0.0.1",
                    &challenge.challenge_id,
                    &challenge.claim_secret,
                    now,
                )?
            else {
                return Err("expected approved claim".into());
            };
            let bound = auth.bind_ws_connection(&session.bearer_token, now)?;
            let first = auth.issue_download_token(
                &session.bearer_token,
                &bound.ws_binding_token,
                "work/uploaded.bin",
                false,
                now,
            )?;
            let second = auth.issue_download_token(
                &session.bearer_token,
                &bound.ws_binding_token,
                "work/uploaded.bin",
                false,
                now,
            )?;
            Ok::<_, Box<dyn Error>>((session.summary.session_id, first, second))
        })
        .await?;
    server
        .with_auth_mut(|auth| {
            auth.consume_download_token(&issued.token, "work/uploaded.bin", false, now)
        })
        .await?;
    let second_use = server
        .with_auth_mut(|auth| {
            auth.consume_download_token(&issued.token, "work/uploaded.bin", false, now)
        })
        .await;
    assert!(second_use.is_err());

    let expired = server
        .with_auth_mut(|auth| {
            auth.consume_download_token(
                &expiring.token,
                "work/uploaded.bin",
                false,
                expiring.expires_at_unix_secs.saturating_add(1),
            )
        })
        .await;
    assert!(expired.is_err());
    let _ = server.revoke_session(&token_session_id).await;
    Ok(())
}

async fn verify_transfers_path_confinement_and_single_use_downloads(
    server: &PcAccessServer,
    phone_id: &SessionId,
    url: &str,
    pin: &str,
    windows: &Client,
    cli: &mut CliSession,
    pc_local: &Path,
) -> TestResult {
    let payload: Vec<u8> = (0..=255).cycle().take(131_077).collect();
    fs::write(pc_local.join("upload.bin"), &payload)?;

    cli.send(r#"{"type":"upload_file","path":"upload.bin","destination":"work/uploaded.bin"}"#)?;
    loop {
        let reply = cli.next_non_update().await?;
        if data_type(&reply) == Some("upload_finished") {
            break;
        }
    }

    let win_local = StorageRoot::new(pc_local)?;
    windows
        .download_file(
            "work/uploaded.bin",
            &win_local,
            "win-downloaded.bin",
            None,
            |_| Ok(()),
        )
        .await?;
    assert_eq!(fs::read(pc_local.join("win-downloaded.bin"))?, payload);

    assert!(
        windows
            .download_file("../escape.bin", &win_local, "escape.bin", None, |_| Ok(()))
            .await
            .is_err()
    );
    assert_cli_command_rejected(
        server,
        phone_id,
        url,
        pin,
        r#"{"type":"download_file","path":"../escape.bin","destination":"escape.bin"}"#,
        Some(pc_local),
        "invalid_path",
    )
    .await?;

    verify_single_use_and_expiring_download_tokens(server).await?;

    windows
        .download_folder("work", &win_local, "win-work.zip", |_| Ok(()))
        .await?;
    cli.send(r#"{"type":"download_folder","path":"work","destination":"cli-work.zip"}"#)?;
    loop {
        let reply = cli.next_non_update().await?;
        if data_type(&reply) == Some("folder_downloaded") {
            break;
        }
    }
    let win_zip = fs::read(pc_local.join("win-work.zip"))?;
    let cli_zip = fs::read(pc_local.join("cli-work.zip"))?;
    assert!(win_zip.starts_with(b"PK\x03\x04"));
    assert!(cli_zip.starts_with(b"PK\x03\x04"));
    assert!(
        win_zip
            .windows(b"uploaded.bin".len())
            .any(|chunk| chunk == b"uploaded.bin")
    );
    assert!(
        cli_zip
            .windows(b"uploaded.bin".len())
            .any(|chunk| chunk == b"uploaded.bin")
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn equivalent_file_text_image_and_transfer_operations_are_reversible_across_clients()
-> TestResult {
    let (dir, server, url, pin, phone_id) = start_tls_server("operations").await?;
    let storage = dir.path().join("storage");
    let pc_local = dir.path().join("pc-local");
    fs::create_dir(&pc_local)?;

    let windows = pair_windows_client_via_qr(&server, &url, &phone_id).await?;
    let mut cli = CliSession::spawn_and_approve(
        &server,
        &phone_id,
        &url,
        Some(&pin),
        Some(&pc_local),
        Some(&pc_local),
    )
    .await?;

    verify_conflict_cancel_and_trash_restore(&server, &phone_id, &windows, &mut cli, &storage)
        .await?;
    verify_text_crlf_and_image_rotation_parity(&server, &phone_id, &windows, &mut cli, &storage)
        .await?;
    verify_transfers_path_confinement_and_single_use_downloads(
        &server, &phone_id, &url, &pin, &windows, &mut cli, &pc_local,
    )
    .await?;

    let _ = cli.send(r#"{"type":"disconnect"}"#);
    let _ = cli.finish_async().await?;
    windows.disconnect().await;
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trusted_http_network_changes_follow_auto_reset_policy_for_windows_and_cli() -> TestResult {
    let (_dir, server, _url, _pin, phone_id) = start_tls_server("http-reset").await?;

    let mut keep_http = server.settings().await;
    keep_http.security_mode = TransportSecurityMode::HttpTrustedNetwork;
    keep_http.allow_http_override_acknowledged = true;
    keep_http.auto_reset_http_to_tls_on_network_change = false;
    keep_http.auto_reset_http_to_tls_on_disable = true;
    server
        .execute_phone_command(CoreCommand::UpdatePcAccessTransport {
            session_id: phone_id.clone(),
            settings: keep_http,
        })
        .await?;
    assert_eq!(
        server.effective_mode().await,
        TransportSecurityMode::HttpTrustedNetwork
    );

    let _ = server.on_network_changed(network(2)?).await?;
    assert_eq!(
        server.effective_mode().await,
        TransportSecurityMode::HttpTrustedNetwork
    );

    let http_port = server
        .local_addr()
        .await
        .ok_or("missing http listener")?
        .port();
    let http_url = format!("http://127.0.0.1:{http_port}");
    let win_http = pair_windows_client_via_qr(&server, &http_url, &phone_id).await?;
    let mut cli_http =
        CliSession::spawn_and_approve(&server, &phone_id, &http_url, None, None, None).await?;
    let http_snap = cli_http
        .send_and_recv(r#"{"type":"session","action":{"type":"get_snapshot"}}"#)
        .await?;
    assert_eq!(data_type(&http_snap), Some("session_state"));

    let mut reset_http = server.settings().await;
    reset_http.auto_reset_http_to_tls_on_network_change = true;
    server
        .execute_phone_command(CoreCommand::UpdatePcAccessTransport {
            session_id: phone_id.clone(),
            settings: reset_http,
        })
        .await?;

    let _ = server.on_network_changed(network(3)?).await?;
    assert_eq!(server.effective_mode().await, TransportSecurityMode::Tls);
    timeout(Duration::from_secs(5), win_http.closed()).await?;
    let (ended_status, _) = cli_http.wait_terminated().await?;
    assert!(!ended_status.success());

    let tls_port = server
        .local_addr()
        .await
        .ok_or("missing tls listener")?
        .port();
    let tls_url = format!("https://127.0.0.1:{tls_port}");
    let pending =
        Endpoint::start_manual_pairing(&tls_url, None, Some("Windows ZeEx".into())).await?;
    assert!(pending.verification_code().is_some());
    server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: phone_id.clone(),
            challenge_id: pending.challenge_id().to_owned(),
            verification_nonce: None,
            observed_cert_sha256: None,
            client_label: None,
        })
        .await?;
    let reconnected = pending
        .claim()
        .await?
        .ok_or("expected approved reconnect client")?;
    reconnected
        .execute(&CoreCommand::GetContractVersion)
        .await?;
    reconnected.disconnect().await;
    server.disable().await;
    Ok(())
}

async fn verify_cross_client_hidden_listing(
    server: &PcAccessServer,
    phone_id: &SessionId,
    windows: &Client,
    cli: &mut CliSession,
) -> TestResult {
    let phone_tab = server
        .with_runtime(|runtime| {
            Ok::<_, ZeexError>(runtime.sessions().session_snapshot(phone_id)?.active_tab_id)
        })
        .await?;
    let CoreEvent::DirectoryListed {
        entries: phone_entries,
        ..
    } = server
        .execute_phone_command(CoreCommand::ListDirectory {
            session_id: phone_id.clone(),
            tab_id: phone_tab,
            path: String::new(),
        })
        .await?
    else {
        return Err("expected phone root listing".into());
    };
    let win_tab = server
        .with_runtime(|runtime| {
            Ok::<_, ZeexError>(
                runtime
                    .sessions()
                    .session_snapshot(windows.session_id())?
                    .active_tab_id,
            )
        })
        .await?;
    let CoreEvent::DirectoryListed {
        entries: win_entries,
        ..
    } = windows
        .execute(&CoreCommand::ListDirectory {
            session_id: windows.session_id().clone(),
            tab_id: win_tab,
            path: String::new(),
        })
        .await?
    else {
        return Err("expected windows root listing".into());
    };
    let cli_snap = cli
        .send_and_recv(r#"{"type":"session","action":{"type":"get_snapshot"}}"#)
        .await?;
    let cli_tab = cli_snap
        .pointer("/data/snapshot/activeTabId")
        .and_then(Value::as_str)
        .ok_or("missing cli active tab")?;
    let cli_list = cli
        .send_and_recv(&format!(
            r#"{{"type":"list_directory","tabId":"{cli_tab}","path":""}}"#
        ))
        .await?;
    let cli_names: Vec<&str> = cli_list
        .pointer("/data/entries")
        .and_then(Value::as_array)
        .ok_or("missing cli entries")?
        .iter()
        .filter_map(|item| item.get("name").and_then(Value::as_str))
        .collect();
    let phone_names: Vec<&str> = phone_entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    let win_names: Vec<&str> = win_entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(phone_names, win_names);
    assert_eq!(phone_names, cli_names);
    for required in [".nomedia", ".zeex-temp", ".zeex-trash"] {
        assert!(phone_names.contains(&required), "missing {required}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hidden_and_read_only_critical_paths_match_across_phone_windows_and_cli() -> TestResult {
    let (dir, server, url, pin, phone_id) = start_tls_server("hidden-readonly").await?;
    let storage = dir.path().join("storage");
    let pc_local = dir.path().join("pc-local");
    fs::create_dir(&pc_local)?;
    fs::write(storage.join(".nomedia"), b"")?;
    fs::create_dir_all(storage.join(".zeex-temp"))?;
    fs::write(storage.join(".zeex-temp/note.txt"), b"internal-note")?;
    fs::write(storage.join("temp-trash.txt"), b"bye")?;
    server
        .execute_phone_command(CoreCommand::MoveToTrash {
            session_id: phone_id.clone(),
            paths: vec!["temp-trash.txt".into()],
        })
        .await?;

    let windows = pair_windows_client_via_qr(&server, &url, &phone_id).await?;
    let mut cli = CliSession::spawn_and_approve(
        &server,
        &phone_id,
        &url,
        Some(&pin),
        Some(&pc_local),
        Some(&pc_local),
    )
    .await?;

    verify_cross_client_hidden_listing(&server, &phone_id, &windows, &mut cli).await?;

    assert!(matches!(
        server
            .execute_phone_command(CoreCommand::CreateFile {
                session_id: phone_id.clone(),
                path: ".zeex-temp/blocked.txt".into(),
            })
            .await,
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    assert!(matches!(
        windows
            .execute(&CoreCommand::MoveToTrash {
                session_id: windows.session_id().clone(),
                paths: vec![".zeex-trash".into()],
            })
            .await,
        Err(RemoteFailure::Core(ZeexError::ReadOnlyPath { .. }))
    ));
    assert_cli_command_rejected(
        &server,
        &phone_id,
        &url,
        &pin,
        r#"{"type":"create_file","path":".zeex-temp/cli-blocked.txt"}"#,
        Some(&pc_local),
        "read_only_path",
    )
    .await?;

    let CoreEvent::TextDocumentOpened {
        outcome: OpenedTextDocument::ReadOnlyProtected { document, .. },
        ..
    } = windows
        .execute(&CoreCommand::OpenTextDocument {
            session_id: windows.session_id().clone(),
            path: ".zeex-temp/note.txt".into(),
            max_editable_bytes: None,
            window_bytes: None,
        })
        .await?
    else {
        return Err("expected ReadOnlyProtected text outcome".into());
    };
    assert!(document.readonly);

    let win_local = StorageRoot::new(&pc_local)?;
    windows
        .download_file(
            ".zeex-temp/note.txt",
            &win_local,
            "copied-note.txt",
            None,
            |_| Ok(()),
        )
        .await?;
    assert_eq!(
        fs::read(pc_local.join("copied-note.txt"))?,
        b"internal-note"
    );

    windows
        .execute(&CoreCommand::RenameEntry {
            session_id: windows.session_id().clone(),
            from_path: ".nomedia".into(),
            to_path: ".nomedia-renamed".into(),
        })
        .await?;
    assert!(storage.join(".nomedia-renamed").is_file());

    let _ = cli.send(r#"{"type":"disconnect"}"#);
    let _ = cli.finish_async().await?;
    windows.disconnect().await;
    server.disable().await;
    Ok(())
}

fn parity_volume_spec(
    id: &str,
    label: &str,
    root_path: PathBuf,
    is_primary: bool,
    removable: bool,
    cap: (u64, u64),
) -> TestResult<zeex_core::MountedVolumeSpec> {
    Ok(zeex_core::MountedVolumeSpec {
        volume_id: zeex_core::VolumeId::new(id)?,
        label: label.into(),
        root_path,
        is_primary,
        removable,
        capacity: Some(zeex_core::VolumeCapacity::new(cap.0, cap.1)),
    })
}

async fn verify_unmount_heals_clients(
    server: &PcAccessServer,
    p_spec: zeex_core::MountedVolumeSpec,
    windows: &Client,
    win_updates: &mut SessionUpdates<'_>,
) -> TestResult {
    let _ = server.sync_volumes(vec![p_spec]).await?;
    let mut saw_win_volumes_changed = false;
    for _ in 0..8 {
        if let Ok(Ok(SessionUpdate::VolumesChanged { volumes })) =
            timeout(Duration::from_secs(5), win_updates.recv()).await
        {
            assert_eq!(volumes.len(), 1);
            saw_win_volumes_changed = true;
            break;
        }
    }
    assert!(saw_win_volumes_changed);

    let CoreEvent::VolumesListed {
        volumes: remaining,
        active_volume_id,
        ..
    } = windows
        .execute(&CoreCommand::ListVolumes {
            session_id: windows.session_id().clone(),
        })
        .await?
    else {
        return Err("expected healed VolumesListed".into());
    };
    assert_eq!(remaining.len(), 1);
    assert_eq!(active_volume_id, zeex_core::VolumeId::primary());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_volume_switching_transfers_and_unmount_match_across_clients() -> TestResult {
    let (dir, server, url, pin, phone_id) = start_tls_server("volumes-parity").await?;
    let primary = dir.path().join("storage");
    let sd = dir.path().join("sd-card");
    let pc_local = dir.path().join("pc-local");
    fs::create_dir(&sd)?;
    fs::create_dir(&pc_local)?;
    fs::write(primary.join("phone-only.txt"), b"on-primary")?;
    fs::write(sd.join("card-note.txt"), b"from-sd-card")?;
    fs::write(pc_local.join("upload.txt"), b"pc-to-sd")?;

    let p_spec = parity_volume_spec(
        "primary",
        "Internal storage",
        primary,
        true,
        false,
        (100_000_000, 40_000_000),
    )?;
    let sd_spec = parity_volume_spec(
        "sd-card",
        "SD Card",
        sd.clone(),
        false,
        true,
        (64_000_000, 8_000_000),
    )?;
    let _ = server.sync_volumes(vec![p_spec.clone(), sd_spec]).await?;

    let windows = pair_windows_client_via_qr(&server, &url, &phone_id).await?;
    let mut win_updates = windows.subscribe()?;
    let mut cli = CliSession::spawn_and_approve(
        &server,
        &phone_id,
        &url,
        Some(&pin),
        Some(&pc_local),
        Some(&pc_local),
    )
    .await?;

    let CoreEvent::VolumesListed { volumes, .. } = server
        .execute_phone_command(CoreCommand::ListVolumes {
            session_id: phone_id.clone(),
        })
        .await?
    else {
        return Err("expected phone VolumesListed".into());
    };
    assert_eq!(volumes.len(), 2);

    let cli_vols = cli.send_and_recv(r#"{"type":"list_volumes"}"#).await?;
    assert_eq!(data_type(&cli_vols), Some("volumes_listed"));
    assert_eq!(
        cli_vols
            .pointer("/data/volumes")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(2)
    );

    let _ = windows
        .execute(&CoreCommand::Session {
            session_id: windows.session_id().clone(),
            action: SessionAction::SwitchVolume {
                volume_id: zeex_core::VolumeId::new("sd-card")?,
            },
        })
        .await?;
    let win_local = StorageRoot::new(&pc_local)?;
    windows
        .download_file(
            "card-note.txt",
            &win_local,
            "downloaded-sd.txt",
            None,
            |_| Ok(()),
        )
        .await?;
    assert_eq!(
        fs::read(pc_local.join("downloaded-sd.txt"))?,
        b"from-sd-card"
    );
    let _ = windows
        .upload_file(&win_local, "upload.txt", "upload.txt", None, |_| Ok(()))
        .await?;
    assert_eq!(fs::read(sd.join("upload.txt"))?, b"pc-to-sd");

    let cli_switched = cli
        .send_and_recv(
            r#"{"type":"session","action":{"type":"switch_volume","volumeId":"sd-card"}}"#,
        )
        .await?;
    assert_eq!(
        cli_switched
            .pointer("/data/snapshot/tabs/0/volumeId")
            .and_then(Value::as_str),
        Some("sd-card")
    );

    verify_unmount_heals_clients(&server, p_spec, &windows, &mut win_updates).await?;

    let _ = cli.send(r#"{"type":"disconnect"}"#);
    let _ = cli.finish_async().await?;
    windows.disconnect().await;
    server.disable().await;
    Ok(())
}
