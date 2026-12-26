use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zeex-cli-clip-{prefix}-{nanos}-{seq}"));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli_json(args: &[&str]) -> Result<(bool, Value), Box<dyn std::error::Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_zeex-cli"))
        .args(args)
        .output()?;
    let body = if output.stdout.is_empty() {
        &output.stderr
    } else {
        &output.stdout
    };
    let parsed: Value = serde_json::from_slice(body).map_err(|err| {
        format!(
            "json parse error {err}; stdout={:?}; stderr={:?}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    Ok((output.status.success(), parsed))
}

#[test]
fn cli_clipboard_get_and_remove_entry_preserve_session_isolation()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("iso")?;
    fs::create_dir_all(dir.0.join("Docs"))?;
    fs::write(dir.0.join("Docs/one.txt"), b"1")?;
    fs::write(dir.0.join("Docs/two.txt"), b"2")?;
    let root = dir.0.to_string_lossy().into_owned();

    let (ok, set_out) = run_cli_json(&[
        "--json",
        "set-clipboard",
        "--root",
        &root,
        "--session-id",
        "agent-a",
        "--mode",
        "cut",
        "--path",
        "Docs/one.txt",
        "--path",
        "Docs/two.txt",
    ])?;
    assert!(ok, "set-clipboard failed: {set_out}");

    let (ok, get_a) = run_cli_json(&[
        "--json",
        "get-clipboard",
        "--root",
        &root,
        "--session-id",
        "agent-a",
    ])?;
    assert!(ok);
    assert_eq!(
        get_a.pointer("/data/clipboard/mode"),
        Some(&Value::String("cut".into()))
    );
    assert_eq!(
        get_a
            .pointer("/data/clipboard/entries")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(2)
    );

    let (ok, get_b) = run_cli_json(&[
        "--json",
        "get-clipboard",
        "--root",
        &root,
        "--session-id",
        "agent-b",
    ])?;
    assert!(ok);
    assert_eq!(get_b.pointer("/data/clipboard"), Some(&Value::Null));

    let (ok_b_rm, _) = run_cli_json(&[
        "--json",
        "remove-clipboard-entry",
        "--root",
        &root,
        "--session-id",
        "agent-b",
        "--path",
        "Docs/one.txt",
    ])?;
    assert!(!ok_b_rm);

    let (ok, rm_one) = run_cli_json(&[
        "--json",
        "remove-clipboard-entry",
        "--root",
        &root,
        "--session-id",
        "agent-a",
        "--path",
        "Docs/one.txt",
    ])?;
    assert!(ok, "remove first failed: {rm_one}");
    assert_eq!(
        rm_one.pointer("/data/clipboard/entries"),
        Some(&serde_json::json!(["Docs/two.txt"]))
    );

    let (ok, rm_two) = run_cli_json(&[
        "--json",
        "remove-clipboard-entry",
        "--root",
        &root,
        "--session-id",
        "agent-a",
        "--path",
        "Docs/two.txt",
    ])?;
    assert!(ok, "remove second failed: {rm_two}");
    assert_eq!(rm_two.pointer("/data/clipboard"), Some(&Value::Null));
    Ok(())
}
