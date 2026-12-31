use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .ok_or("missing workspace root")?
            .to_path_buf();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = root
            .join("temp")
            .join(format!("zeex-cli-transfer-{prefix}-{nanos}-{seq}"));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn send_json_line(
    stdin: &mut impl Write,
    stdout: &mut BufReader<impl std::io::Read>,
    line: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    writeln!(stdin, "{line}")?;
    stdin.flush()?;
    let mut reply = String::new();
    let read = stdout.read_line(&mut reply)?;
    assert!(read > 0, "unexpected EOF from zeex-cli session");
    let parsed: Value = serde_json::from_str(&reply)?;
    Ok(parsed)
}

#[test]
fn cli_local_session_supports_start_transfer_progress_and_cancel()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("session")?;
    fs::create_dir_all(dir.0.join("src"))?;
    fs::create_dir_all(dir.0.join("dst"))?;
    fs::write(dir.0.join("src/small.txt"), b"hello-cli")?;
    fs::write(dir.0.join("src/big.bin"), vec![0x55_u8; 48 * 1024 * 1024])?;

    let mut child = Command::new(env!("CARGO_BIN_EXE_zeex-cli"))
        .args([
            "--json",
            "session",
            "--root",
            &dir.0.to_string_lossy(),
            "--session-id",
            "agent-transfer",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;

    let mut stdin = child.stdin.take().ok_or("missing stdin")?;
    let mut stdout = BufReader::new(child.stdout.take().ok_or("missing stdout")?);

    let clip = send_json_line(
        &mut stdin,
        &mut stdout,
        r#"{"type":"set_clipboard","mode":"copy","paths":["src/small.txt","src/big.bin"]}"#,
    )?;
    assert_eq!(
        clip.pointer("/data/type").and_then(Value::as_str),
        Some("clipboard_updated")
    );

    let started = send_json_line(
        &mut stdin,
        &mut stdout,
        r#"{"type":"start_transfer","source":{"kind":"clipboard"},"destinationDir":"dst"}"#,
    )?;
    assert_eq!(
        started.pointer("/data/type").and_then(Value::as_str),
        Some("transfer_started")
    );
    let transfer_id = started
        .pointer("/data/progress/transferId")
        .and_then(Value::as_str)
        .ok_or("missing transferId")?
        .to_owned();

    let cancel = send_json_line(
        &mut stdin,
        &mut stdout,
        &format!(r#"{{"type":"cancel_transfer","transferId":"{transfer_id}"}}"#),
    )?;
    assert_eq!(
        cancel.pointer("/data/type").and_then(Value::as_str),
        Some("transfer_cancel_requested")
    );
    let did_cancel = cancel
        .pointer("/data/cancelled")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let deadline = Instant::now() + Duration::from_secs(10);
    let final_event = loop {
        let polled = send_json_line(
            &mut stdin,
            &mut stdout,
            &format!(r#"{{"type":"get_transfer_progress","transferId":"{transfer_id}"}}"#),
        )?;
        assert_eq!(
            polled.pointer("/data/type").and_then(Value::as_str),
            Some("transfer_progress_reported")
        );
        let status = polled
            .pointer("/data/progress/status")
            .and_then(Value::as_str)
            .unwrap_or("");
        if matches!(status, "completed" | "cancelled" | "failed")
            && let Some(result_val) = polled.pointer("/data/result")
            && !result_val.is_null()
        {
            break result_val.clone();
        }
        assert!(Instant::now() < deadline, "CLI transfer did not finish");
        std::thread::sleep(Duration::from_millis(20));
    };

    drop(stdin);
    let exit_status = child.wait()?;
    assert!(exit_status.success());

    if did_cancel {
        assert_eq!(
            final_event.get("type").and_then(Value::as_str),
            Some("transfer_cancelled")
        );
        assert!(!dir.0.join("dst/small.txt").exists());
        assert!(!dir.0.join("dst/big.bin").exists());
    } else {
        assert_eq!(
            final_event.get("type").and_then(Value::as_str),
            Some("transfer_completed")
        );
    }
    Ok(())
}

#[test]
fn cli_start_transfer_subcommand_copies_files_and_reports_progress()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("subcmd")?;
    fs::create_dir_all(dir.0.join("src"))?;
    fs::create_dir_all(dir.0.join("dst"))?;
    fs::write(dir.0.join("src/note.txt"), b"cli-subcommand-copy")?;
    let root = dir.0.to_string_lossy().into_owned();

    let output = Command::new(env!("CARGO_BIN_EXE_zeex-cli"))
        .args([
            "--json",
            "start-transfer",
            "--root",
            &root,
            "--session-id",
            "agent-sub",
            "--copy",
            "src/note.txt",
            "--destination-dir",
            "dst",
        ])
        .output()?;
    assert!(output.status.success());
    let parsed: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        parsed.pointer("/data/type").and_then(Value::as_str),
        Some("transfer_started")
    );
    assert_eq!(
        parsed
            .pointer("/data/progress/status")
            .and_then(Value::as_str),
        Some("completed")
    );
    assert_eq!(
        fs::read(dir.0.join("dst/note.txt"))?,
        b"cli-subcommand-copy"
    );
    Ok(())
}
