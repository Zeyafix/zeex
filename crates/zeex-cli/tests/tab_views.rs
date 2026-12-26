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
        let dir = std::env::temp_dir().join(format!("zeex-cli-tabviews-{prefix}-{nanos}-{seq}"));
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
    let parsed: Value = serde_json::from_slice(body)?;
    Ok((output.status.success(), parsed))
}

#[test]
fn cli_text_get_open_image_view_and_return_to_folder_preserve_per_tab_state()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("cli")?;
    fs::create_dir_all(dir.0.join("Docs"))?;
    fs::write(dir.0.join("Docs/a.txt"), b"hello")?;
    fs::write(dir.0.join("Docs/pic.png"), b"png")?;
    let root = dir.0.to_string_lossy().into_owned();

    let (ok, opened) = run_cli_json(&[
        "--json",
        "text-open",
        "--root",
        &root,
        "--session-id",
        "agent-tabs",
        "--path",
        "Docs/a.txt",
    ])?;
    assert!(ok, "text-open failed: {opened}");
    let doc_id = opened
        .pointer("/data/outcome/documentId")
        .and_then(Value::as_str)
        .ok_or("missing documentId")?
        .to_owned();

    let (ok, _) = run_cli_json(&[
        "--json",
        "text-edit",
        "--root",
        &root,
        "--session-id",
        "agent-tabs",
        "--document-id",
        &doc_id,
        "--content",
        "hello-draft",
    ])?;
    assert!(ok);

    let (ok, fetched) = run_cli_json(&[
        "--json",
        "text-get",
        "--root",
        &root,
        "--session-id",
        "agent-tabs",
        "--document-id",
        &doc_id,
    ])?;
    assert!(ok, "text-get failed: {fetched}");
    assert_eq!(
        fetched.pointer("/data/snapshot/content"),
        Some(&Value::String("hello-draft".into()))
    );
    assert_eq!(
        fetched.pointer("/data/snapshot/isDirty"),
        Some(&Value::Bool(true))
    );

    let (ok_foreign, _) = run_cli_json(&[
        "--json",
        "text-get",
        "--root",
        &root,
        "--session-id",
        "agent-other",
        "--document-id",
        &doc_id,
    ])?;
    assert!(!ok_foreign);

    let (ok, img_state) = run_cli_json(&[
        "--json",
        "open-image-view",
        "--root",
        &root,
        "--session-id",
        "agent-tabs",
        "--path",
        "Docs/pic.png",
    ])?;
    assert!(ok, "open-image-view failed: {img_state}");
    assert_eq!(
        img_state.pointer("/data/snapshot/tabs/0/activeView/kind"),
        Some(&Value::String("image_viewer".into()))
    );

    let (ok, back_state) = run_cli_json(&[
        "--json",
        "return-to-folder",
        "--root",
        &root,
        "--session-id",
        "agent-tabs",
    ])?;
    assert!(ok, "return-to-folder failed: {back_state}");
    assert_eq!(
        back_state.pointer("/data/snapshot/tabs/0/activeView/kind"),
        Some(&Value::String("folder".into()))
    );
    Ok(())
}
