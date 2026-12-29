use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!(
            "zeex-cli-imgnav-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli(args: &[&str]) -> Result<Value, Box<dyn std::error::Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_zeex-cli"))
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "cli failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let parsed: Value = serde_json::from_slice(&output.stdout)?;
    Ok(parsed)
}

#[test]
fn cli_image_siblings_and_step_traverse_and_clamp_at_boundaries()
-> Result<(), Box<dyn std::error::Error>> {
    let root = TempDir::new("step")?;
    let root_arg = root.0.to_string_lossy().to_string();
    fs::write(root.0.join("01.png"), b"one")?;
    fs::write(root.0.join("02.jpg"), b"two")?;
    fs::write(root.0.join("notes.txt"), b"text")?;

    let sib = run_cli(&[
        "--json",
        "image-siblings",
        "--root",
        &root_arg,
        "--path",
        "01.png",
    ])?;
    assert_eq!(
        sib.pointer("/data/type"),
        Some(&json!("image_siblings_resolved"))
    );
    assert_eq!(sib.pointer("/data/siblings/position"), Some(&json!(1)));
    assert_eq!(sib.pointer("/data/siblings/total"), Some(&json!(2)));
    assert_eq!(
        sib.pointer("/data/siblings/nextPath"),
        Some(&json!("02.jpg"))
    );

    let next = run_cli(&[
        "--json",
        "image-step",
        "--root",
        &root_arg,
        "--path",
        "01.png",
        "--direction",
        "next",
    ])?;
    assert_eq!(
        next.pointer("/data/type"),
        Some(&json!("image_sibling_stepped"))
    );
    assert_eq!(next.pointer("/data/targetPath"), Some(&json!("02.jpg")));
    assert_eq!(next.pointer("/data/siblings/position"), Some(&json!(2)));

    let at_end = run_cli(&[
        "--json",
        "image-step",
        "--root",
        &root_arg,
        "--path",
        "02.jpg",
        "--direction",
        "next",
    ])?;
    assert!(at_end.pointer("/data/targetPath").is_none());

    let back = run_cli(&[
        "--json",
        "image-step",
        "--root",
        &root_arg,
        "--path",
        "02.jpg",
        "--direction",
        "previous",
    ])?;
    assert_eq!(back.pointer("/data/targetPath"), Some(&json!("01.png")));
    Ok(())
}
