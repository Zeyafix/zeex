use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder, SamplingFactor};
use png::{BitDepth, ColorType as PngColorType, Compression, Encoder as PngEncoder};
use serde_json::Value;
use zeex_core::{CoreCommand, CoreEvent, SessionId};
use zeex_server::server::PcAccessServer;

pub(crate) type TestResult = Result<(), Box<dyn Error>>;
static CLI_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    pub(crate) fn create(label: &str) -> Result<Self, Box<dyn Error>> {
        let root = repo_root()?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let seq = CLI_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = root
            .join("temp")
            .join(format!("zeex-cli-{label}-{}-{nanos}-{seq}", process::id()));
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

pub(crate) fn run_cli_json_ok(args: &[&str]) -> Result<Value, Box<dyn Error>> {
    let output = Command::new(cli_binary()).args(args).output()?;
    assert!(
        output.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

pub(crate) fn run_cli_json_err(args: &[&str]) -> Result<Value, Box<dyn Error>> {
    let output = Command::new(cli_binary()).args(args).output()?;
    assert!(
        !output.status.success(),
        "expected cli failure, got stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(serde_json::from_slice(&output.stderr)?)
}

pub(crate) fn data_str<'a>(payload: &'a Value, field: &str) -> Option<&'a str> {
    payload
        .get("data")
        .and_then(|value| value.get(field))
        .and_then(Value::as_str)
}

pub(crate) fn data_u64(payload: &Value, field: &str) -> Option<u64> {
    payload
        .get("data")
        .and_then(|value| value.get(field))
        .and_then(Value::as_u64)
}

pub(crate) fn encode_cli_test_jpeg(width: u16, height: u16) -> Result<Vec<u8>, Box<dyn Error>> {
    let w = usize::from(width);
    let h = usize::from(height);
    let mut pixels = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        for col in 0..w {
            let color = match (row < h / 2, col < w / 2) {
                (true, true) => [215_u8, 35, 35],
                (true, false) => [35_u8, 215, 35],
                (false, true) => [35_u8, 35, 215],
                (false, false) => [225_u8, 215, 40],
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

pub(crate) fn encode_cli_test_png(width: u32, height: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let pixel_width = usize::try_from(width)?;
    let pixel_height = usize::try_from(height)?;
    let mut pixels = Vec::with_capacity(pixel_width * pixel_height * 4);
    for row in 0..pixel_height {
        for col in 0..pixel_width {
            let red = u8::try_from((col * 13 + row * 5) % 256)?;
            let green = u8::try_from((row * 7 + col * 11 + 19) % 256)?;
            let blue = u8::try_from((col * 5 + row * 9 + 53) % 256)?;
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

pub(crate) struct ScriptSessionOutput {
    pub(crate) status: process::ExitStatus,
    pub(crate) stdout: String,
    pub(crate) pairing_line: Value,
    pub(crate) trailing_stderr: String,
}

pub(crate) async fn approve_cli_pending_line(
    server: &PcAccessServer,
    line: &str,
) -> Result<Value, Box<dyn Error>> {
    let parsed: Value = serde_json::from_str(line)?;
    assert_eq!(data_str(&parsed, "type"), Some("pairing_pending"));
    let challenge_id = data_str(&parsed, "challengeId")
        .ok_or("missing challengeId in pairing_pending")?
        .to_owned();
    let cli_code = data_str(&parsed, "verificationCode").map(str::to_owned);
    let phone_id = SessionId::new("android-phone")?;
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
        .ok_or("pending pairing not listed on phone")?;
    assert_eq!(matching.verification_code, cli_code);
    server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: phone_id,
            challenge_id,
            verification_nonce: None,
            observed_cert_sha256: None,
            client_label: None,
        })
        .await?;
    Ok(parsed)
}

pub(crate) async fn run_session_script(
    server: &PcAccessServer,
    port: u16,
    pin: Option<&str>,
    commands: &[&str],
    download_root: Option<&Path>,
    upload_root: Option<&Path>,
) -> Result<ScriptSessionOutput, Box<dyn Error>> {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::Stdio;
    let mut command = Command::new(cli_binary());
    command
        .args([
            "--json",
            "session",
            "--server-url",
            &format!("https://127.0.0.1:{port}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(expected_pin) = pin {
        command.args(["--tls-fingerprint", expected_pin]);
    }
    if let Some(root) = download_root {
        command.arg("--events").arg("--download-root").arg(root);
    }
    if let Some(root) = upload_root {
        command.arg("--upload-root").arg(root);
    }
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().ok_or("stdin missing")?;
    let mut stdout_pipe = child.stdout.take().ok_or("stdout missing")?;
    let stderr_pipe = child.stderr.take().ok_or("stderr missing")?;
    let stdout_handle = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = stdout_pipe.read_to_string(&mut buf);
        buf
    });
    let (err_tx, mut err_rx) = tokio::sync::mpsc::channel(4);
    let stderr_handle = std::thread::spawn(move || {
        for line in BufReader::new(stderr_pipe).lines() {
            if err_tx.blocking_send(line).is_err() {
                break;
            }
        }
    });
    let first_err = tokio::time::timeout(Duration::from_secs(10), err_rx.recv())
        .await?
        .ok_or("missing pairing_pending line on stderr")??;
    let pairing_line = approve_cli_pending_line(server, &first_err).await?;
    writeln!(stdin, "{}", commands.join("\n"))?;
    drop(stdin);
    let mut trailing_lines = Vec::new();
    while let Some(line) = tokio::time::timeout(Duration::from_secs(10), err_rx.recv()).await? {
        trailing_lines.push(line?);
    }
    let status = child.wait()?;
    let stdout = stdout_handle
        .join()
        .map_err(|_| "stdout reader thread panicked")?;
    let _ = stderr_handle.join();
    Ok(ScriptSessionOutput {
        status,
        stdout,
        pairing_line,
        trailing_stderr: trailing_lines.join("\n"),
    })
}
