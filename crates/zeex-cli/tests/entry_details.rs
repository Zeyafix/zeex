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
        let dir = std::env::temp_dir().join(format!("zeex-cli-inspect-{prefix}-{nanos}-{seq}"));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn minimal_svg(width: u32, height: u32) -> Vec<u8> {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\"/>"
    )
    .into_bytes()
}

#[test]
fn cli_inspect_entries_reports_image_dimensions_and_folder_counts_and_omits_text_files()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("local")?;
    fs::create_dir_all(dir.0.join("Archive/Sub"))?;
    fs::create_dir_all(dir.0.join("EmptyDir"))?;
    fs::write(dir.0.join("Archive/a.txt"), b"a")?;
    fs::write(dir.0.join("Archive/b.txt"), b"b")?;
    fs::write(dir.0.join("diagram.svg"), minimal_svg(320, 240))?;
    fs::write(dir.0.join("notes.txt"), b"hello world")?;

    let output = Command::new(env!("CARGO_BIN_EXE_zeex-cli"))
        .args([
            "--json",
            "inspect-entries",
            "--root",
            &dir.0.to_string_lossy(),
            "--path",
            "diagram.svg",
            "--path",
            "notes.txt",
            "--path",
            "Archive",
            "--path",
            "EmptyDir",
        ])
        .output()?;
    assert!(
        output.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        parsed.pointer("/data/type"),
        Some(&Value::String("directory_entries_inspected".into()))
    );
    let entries = parsed
        .pointer("/data/entries")
        .and_then(Value::as_array)
        .ok_or("missing entries array")?;
    assert_eq!(entries.len(), 4);
    assert_eq!(
        entries
            .first()
            .and_then(|e| e.pointer("/imageDimensions/width")),
        Some(&Value::from(320))
    );
    assert_eq!(
        entries
            .first()
            .and_then(|e| e.pointer("/imageDimensions/height")),
        Some(&Value::from(240))
    );
    assert_eq!(entries.get(1).and_then(|e| e.get("imageDimensions")), None);
    assert_eq!(
        entries
            .get(2)
            .and_then(|e| e.pointer("/folderCounts/folderCount")),
        Some(&Value::from(1))
    );
    assert_eq!(
        entries
            .get(2)
            .and_then(|e| e.pointer("/folderCounts/fileCount")),
        Some(&Value::from(2))
    );
    assert_eq!(
        entries
            .get(3)
            .and_then(|e| e.pointer("/folderCounts/folderCount")),
        Some(&Value::from(0))
    );
    assert_eq!(
        entries
            .get(3)
            .and_then(|e| e.pointer("/folderCounts/fileCount")),
        Some(&Value::from(0))
    );
    Ok(())
}

#[test]
fn cli_entry_thumbnail_reports_bounded_image_thumbnail() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("thumb")?;
    fs::write(dir.0.join("diagram.svg"), minimal_svg(320, 240))?;

    let thumb_output = Command::new(env!("CARGO_BIN_EXE_zeex-cli"))
        .args([
            "--json",
            "entry-thumbnail",
            "--root",
            &dir.0.to_string_lossy(),
            "--path",
            "diagram.svg",
            "--max-size",
            "64",
        ])
        .output()?;
    assert!(
        thumb_output.status.success(),
        "cli thumbnail failed: {}",
        String::from_utf8_lossy(&thumb_output.stderr)
    );
    let thumb_json: Value = serde_json::from_slice(&thumb_output.stdout)?;
    assert_eq!(
        thumb_json.pointer("/data/type"),
        Some(&Value::String("entry_thumbnail_loaded".into()))
    );
    assert_eq!(
        thumb_json.pointer("/data/thumbnail/width"),
        Some(&Value::from(64))
    );
    assert_eq!(
        thumb_json.pointer("/data/thumbnail/height"),
        Some(&Value::from(48))
    );
    assert_eq!(
        thumb_json.pointer("/data/thumbnail/mediaKind"),
        Some(&Value::String("image".into()))
    );
    Ok(())
}
