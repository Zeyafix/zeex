use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TempRoot(std::path::PathBuf);

impl TempRoot {
    fn create(label: &str) -> TestResult<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../temp")
            .join(format!(
                "zeex-cli-thumb-{label}-{}-{stamp}",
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

fn make_png(width: u32, height: u32) -> TestResult<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(Cursor::new(&mut out), width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        let data = vec![120_u8; usize::try_from(width)? * usize::try_from(height)? * 3];
        writer.write_image_data(&data)?;
    }
    Ok(out)
}

#[test]
fn cli_local_thumbnail_cache_status_set_persist_and_clear() -> TestResult {
    let temp = TempRoot::create("local")?;
    let root = root_str(&temp.0)?;
    fs::write(temp.0.join("sample.png"), make_png(128, 128)?)?;

    let (ok, initial) = run_cli_json(&["--json", "thumbnail-cache", "status", "--root", root])?;
    assert!(ok, "status failed: {initial}");
    assert_eq!(
        initial
            .pointer("/data/status/enabled")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        initial
            .pointer("/data/status/maxBytes")
            .and_then(Value::as_u64),
        Some(128 * 1024 * 1024)
    );

    let (ok, updated) = run_cli_json(&[
        "--json",
        "thumbnail-cache",
        "set",
        "--root",
        root,
        "--max-mib",
        "64",
        "--enabled",
        "false",
    ])?;
    assert!(ok, "set failed: {updated}");
    assert_eq!(
        updated
            .pointer("/data/status/enabled")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        updated
            .pointer("/data/status/maxBytes")
            .and_then(Value::as_u64),
        Some(64 * 1024 * 1024)
    );

    let (ok, persisted) = run_cli_json(&["--json", "thumbnail-cache", "status", "--root", root])?;
    assert!(ok, "persisted status failed: {persisted}");
    assert_eq!(
        persisted
            .pointer("/data/status/enabled")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        persisted
            .pointer("/data/status/maxBytes")
            .and_then(Value::as_u64),
        Some(64 * 1024 * 1024)
    );

    let (ok, cleared) = run_cli_json(&["--json", "thumbnail-cache", "clear", "--root", root])?;
    assert!(ok, "clear failed: {cleared}");
    assert_eq!(
        cleared
            .pointer("/data/status/usedBytes")
            .and_then(Value::as_u64),
        Some(0)
    );
    Ok(())
}
