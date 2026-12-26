use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TempRoot(std::path::PathBuf);

impl TempRoot {
    fn create(label: &str) -> TestResult<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = std::env::temp_dir().join(format!(
            "zeex-cli-restart-{label}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli_json(args: &[&str]) -> TestResult<(bool, Value)> {
    let output = Command::new(env!("CARGO_BIN_EXE_zeex-cli"))
        .args(args)
        .output()?;
    let raw = if output.stdout.is_empty() {
        &output.stderr
    } else {
        &output.stdout
    };
    let parsed: Value = serde_json::from_slice(raw)?;
    Ok((output.status.success(), parsed))
}

fn root_str(path: &Path) -> TestResult<&str> {
    path.to_str()
        .ok_or_else(|| "temp path is not valid UTF-8".into())
}

fn fetch_tabs(root: &str) -> TestResult<Vec<Value>> {
    let (ok, snap) = run_cli_json(&[
        "--json",
        "dispatch",
        "--root",
        root,
        "--command-json",
        r#"{"type":"session","sessionId":"cli-session","action":{"type":"get_snapshot"}}"#,
    ])?;
    assert!(ok, "get_snapshot failed: {snap}");
    snap.pointer("/data/snapshot/tabs")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| "missing tabs".into())
}

fn tab_view_kind(tabs: &[Value], index: usize) -> Option<&str> {
    tabs.get(index)
        .and_then(|t| t.pointer("/activeView/kind"))
        .and_then(Value::as_str)
}

#[test]
fn cli_persists_tabs_active_views_and_surfaces_external_conflicts_across_processes() -> TestResult {
    let temp = TempRoot::create("multi-tab")?;
    let root = root_str(&temp.0)?;
    fs::write(temp.0.join("notes.txt"), "hello\n")?;
    fs::write(temp.0.join("photo.png"), b"\x89PNG\r\n\x1a\n")?;

    let (ok, opened) =
        run_cli_json(&["--json", "text-open", "--root", root, "--path", "notes.txt"])?;
    assert!(ok, "text-open failed: {opened}");
    let doc_id = opened
        .pointer("/data/outcome/documentId")
        .and_then(Value::as_str)
        .ok_or("missing documentId")?
        .to_owned();

    let (ok, edited) = run_cli_json(&[
        "--json",
        "text-edit",
        "--root",
        root,
        "--document-id",
        &doc_id,
        "--content",
        "persisted cli draft\n",
    ])?;
    assert!(ok, "text-edit failed: {edited}");

    let (ok, tab_res) = run_cli_json(&[
        "--json",
        "dispatch",
        "--root",
        root,
        "--command-json",
        r#"{"type":"open_tab","sessionId":"cli-session","path":""}"#,
    ])?;
    assert!(ok, "open_tab failed: {tab_res}");
    let (ok, img_res) = run_cli_json(&[
        "--json",
        "open-image-view",
        "--root",
        root,
        "--path",
        "photo.png",
    ])?;
    assert!(ok, "open-image-view failed: {img_res}");

    let tabs = fetch_tabs(root)?;
    assert_eq!(tabs.len(), 2);
    assert_eq!(tab_view_kind(&tabs, 0), Some("text_editor"));
    assert_eq!(tab_view_kind(&tabs, 1), Some("image_viewer"));

    fs::write(temp.0.join("notes.txt"), "modified externally\n")?;
    let (ok, fetched) = run_cli_json(&[
        "--json",
        "text-get",
        "--root",
        root,
        "--document-id",
        &doc_id,
    ])?;
    assert!(ok, "text-get failed: {fetched}");
    assert_eq!(
        fetched
            .pointer("/data/snapshot/content")
            .and_then(Value::as_str),
        Some("persisted cli draft\n")
    );
    assert_eq!(
        fetched
            .pointer("/data/externalConflict/kind")
            .and_then(Value::as_str),
        Some("modified")
    );

    let (ok, ret) = run_cli_json(&["--json", "return-to-folder", "--root", root])?;
    assert!(ok, "return-to-folder failed: {ret}");
    let tabs2 = fetch_tabs(root)?;
    assert_eq!(tab_view_kind(&tabs2, 1), Some("folder"));
    Ok(())
}
