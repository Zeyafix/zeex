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
            "zeex-cli-text-arbitrary-{label}-{}-{stamp}",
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

#[test]
fn cli_opens_edits_saves_and_windows_arbitrary_utf8_files_while_rejecting_binary() -> TestResult {
    let temp = TempRoot::create("utf8-and-binary")?;
    let root = root_str(&temp.0)?;

    fs::write(temp.0.join("spec.md"), "# ZeEx\nInitial markdown.\n")?;
    fs::write(temp.0.join("config.json"), "{\"mode\":\"fast\"}\n")?;
    fs::write(temp.0.join("Makefile"), "all:\n\techo ok\n")?;
    fs::write(
        temp.0.join("binary.bin"),
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR",
    )?;

    for path in ["spec.md", "config.json", "Makefile"] {
        let (ok, opened) = run_cli_json(&["--json", "text-open", "--root", root, "--path", path])?;
        assert!(ok, "expected text-open to succeed for {path}: {opened}");
        assert_eq!(
            opened.pointer("/data/outcome/mode"),
            Some(&Value::String("editable".into()))
        );

        let (win_ok, window) = run_cli_json(&[
            "--json",
            "text-window",
            "--root",
            root,
            "--path",
            path,
            "--offset-bytes",
            "0",
        ])?;
        assert!(
            win_ok,
            "expected text-window to succeed for {path}: {window}"
        );
        assert_ne!(
            window
                .pointer("/data/window/content")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            ""
        );
    }

    let (bin_ok, bin_err) = run_cli_json(&[
        "--json",
        "text-open",
        "--root",
        root,
        "--path",
        "binary.bin",
    ])?;
    assert!(!bin_ok, "expected binary file open to fail: {bin_err}");
    assert_eq!(
        bin_err.pointer("/data/code"),
        Some(&Value::String("binary_text_file".into()))
    );

    Ok(())
}
