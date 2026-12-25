use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::process::{self, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use zeex_lint::default_repo_root;

type TestResult = Result<(), Box<dyn Error>>;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct CliTempRepo {
    path: PathBuf,
}

impl CliTempRepo {
    fn create(name: &str) -> Result<Self, Box<dyn Error>> {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = default_repo_root()
            .join("temp")
            .join(format!("{name}-{}-{nanos}-{seq}", process::id()));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn write_file(&self, rel_path: &str, content: &str) -> Result<(), Box<dyn Error>> {
        let full_path = self.path.join(rel_path);
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(full_path, content)?;
        Ok(())
    }

    fn git(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let output = Command::new("git")
            .current_dir(&self.path)
            .args(args)
            .output()?;
        if !output.status.success() {
            return Err(format!(
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }
}

impl Drop for CliTempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn rust_lines(count: usize) -> String {
    let mut out = String::new();
    for idx in 0..count {
        let _ = writeln!(out, "pub const N_{idx}: usize = {idx};");
    }
    out
}

#[test]
fn cli_passes_warning_only_and_fails_on_illegal_increase_or_missing_base() -> TestResult {
    let repo = CliTempRepo::create("zeex-lint-cli")?;
    repo.git(&["init", "-b", "nightly"])?;
    repo.git(&["config", "user.email", "test@zeex.local"])?;
    repo.git(&["config", "user.name", "ZeEx Test"])?;
    repo.write_file("src/warn.rs", &rust_lines(1_200))?;
    repo.write_file("src/legacy.rs", &rust_lines(1_600))?;
    repo.git(&["add", "-A"])?;
    repo.git(&["commit", "-m", "baseline"])?;
    let base_sha = repo.git(&["rev-parse", "HEAD"])?;

    let bin = env!("CARGO_BIN_EXE_zeex-lint");
    let root_str = repo.path.to_string_lossy().into_owned();

    let warning_only = Command::new(bin)
        .args(["check", "--root", &root_str, "--base", &base_sha])
        .output()?;
    assert!(warning_only.status.success());
    let stderr = String::from_utf8_lossy(&warning_only.stderr);
    assert!(stderr.contains("src/warn.rs: 1200 lines exceeds 1000-line review threshold"));
    assert!(stderr.contains("src/legacy.rs: 1600 lines remains above 1500-line limit"));

    repo.write_file("src/legacy.rs", &rust_lines(1_601))?;
    let illegal_growth = Command::new(bin)
        .args(["check", "--root", &root_str, "--base", &base_sha, "--json"])
        .output()?;
    assert!(!illegal_growth.status.success());
    let stdout = String::from_utf8_lossy(&illegal_growth.stdout);
    assert!(stdout.contains("\"path\": \"src/legacy.rs\""));
    assert!(stdout.contains("\"lines\": 1601"));
    assert!(stdout.contains("\"threshold\": 1600"));
    assert!(stdout.contains("\"rule\": \"no_growth_above_limit\""));

    let missing_base = Command::new(bin)
        .args([
            "check",
            "--root",
            &root_str,
            "--base",
            "0000000000000000000000000000000000000000",
        ])
        .output()?;
    assert!(!missing_base.status.success());
    let missing_err = String::from_utf8_lossy(&missing_base.stderr);
    assert!(missing_err.contains("required file-size baseline"));
    Ok(())
}
