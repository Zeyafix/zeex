#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use zeex_core::{ConflictPolicy, ConflictResolution, ContractVersion, CoreCommand, SessionId};

type TestResult = Result<(), Box<dyn Error>>;
static CLI_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn create(label: &str) -> Result<Self, Box<dyn Error>> {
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

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn repo_root() -> Result<PathBuf, Box<dyn Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("failed to resolve workspace root")?;
    Ok(root.to_path_buf())
}

fn cli_binary() -> &'static str {
    env!("CARGO_BIN_EXE_zeex-cli")
}

#[test]
fn contract_version_json_matches_core_contract_version() -> TestResult {
    let output = Command::new(cli_binary())
        .args(["--json", "contract-version"])
        .output()?;
    assert!(output.status.success());

    let payload: Value = serde_json::from_slice(&output.stdout)?;
    let expected = serde_json::to_value(ContractVersion::current())?;
    assert_eq!(payload.get("contractVersion"), Some(&expected));
    assert_eq!(payload.get("data"), Some(&expected));
    Ok(())
}

#[test]
fn schema_json_returns_manifest_and_named_schema() -> TestResult {
    let all_output = Command::new(cli_binary())
        .args(["--json", "schema"])
        .output()?;
    assert!(all_output.status.success());
    let all_payload: Value = serde_json::from_slice(&all_output.stdout)?;
    let schemas = all_payload
        .get("data")
        .and_then(Value::as_object)
        .ok_or("expected schemas object in CLI output")?;
    assert!(schemas.contains_key("core-command.schema.json"));
    assert!(schemas.contains_key("manifest.json"));

    let single_output = Command::new(cli_binary())
        .args(["--json", "schema", "--name", "contract-version.schema.json"])
        .output()?;
    assert!(single_output.status.success());
    let single_payload: Value = serde_json::from_slice(&single_output.stdout)?;
    assert_eq!(
        single_payload
            .get("data")
            .and_then(|value| value.get("title"))
            .and_then(Value::as_str),
        Some("ContractVersion")
    );
    Ok(())
}

#[test]
fn dispatch_json_handles_valid_and_invalid_commands() -> TestResult {
    let command = CoreCommand::OpenTab {
        session_id: SessionId::new("cli-agent")?,
        path: String::from("/storage/emulated/0/Download"),
    };
    let command_json = serde_json::to_string(&command)?;

    let ok_output = Command::new(cli_binary())
        .args(["--json", "dispatch", "--command-json", &command_json])
        .output()?;
    assert!(ok_output.status.success());
    let ok_payload: Value = serde_json::from_slice(&ok_output.stdout)?;
    assert_eq!(
        ok_payload
            .get("data")
            .and_then(|value| value.get("type"))
            .and_then(Value::as_str),
        Some("tab_opened")
    );

    let invalid_command = r#"{"type":"update_pc_access_transport","sessionId":"cli-agent","settings":{"securityMode":"http_trusted_network","bindHost":"127.0.0.1","port":8080,"allowHttpOverrideAcknowledged":false,"autoResetHttpToTlsOnDisable":true,"autoResetHttpToTlsOnNetworkChange":true}}"#;
    let err_output = Command::new(cli_binary())
        .args(["--json", "dispatch", "--command-json", invalid_command])
        .output()?;
    assert!(!err_output.status.success());
    let err_payload: Value = serde_json::from_slice(&err_output.stderr)?;
    assert_eq!(
        err_payload
            .get("data")
            .and_then(|value| value.get("code"))
            .and_then(Value::as_str),
        Some("transport_security_violation")
    );

    let stateful_without_root = serde_json::to_string(&CoreCommand::ListTrash {
        session_id: SessionId::new("cli-agent")?,
    })?;
    let stateful_err = Command::new(cli_binary())
        .args([
            "--json",
            "dispatch",
            "--command-json",
            &stateful_without_root,
        ])
        .output()?;
    assert!(!stateful_err.status.success());
    Ok(())
}

fn run_cli_json_ok(args: &[&str]) -> Result<Value, Box<dyn Error>> {
    let output = Command::new(cli_binary()).args(args).output()?;
    assert!(
        output.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn cli_copy_overwrite_moves_replaced_entry_to_trash_and_restores_it() -> TestResult {
    let temp = TempTestDir::create("copy-restore")?;
    fs::create_dir_all(temp.path().join("src"))?;
    fs::create_dir_all(temp.path().join("dst"))?;
    fs::write(temp.path().join("src").join("plan.txt"), b"v2-agent")?;
    fs::write(temp.path().join("dst").join("plan.txt"), b"v1-human")?;
    let root_arg = temp.path().to_string_lossy().into_owned();

    let prompt_payload = run_cli_json_ok(&[
        "--json",
        "copy",
        "--root",
        &root_arg,
        "--source",
        "src/plan.txt",
        "--destination-dir",
        "dst",
    ])?;
    assert_eq!(
        prompt_payload
            .get("data")
            .and_then(|value| value.get("type"))
            .and_then(Value::as_str),
        Some("conflict_required")
    );
    assert_eq!(
        fs::read(temp.path().join("dst").join("plan.txt"))?,
        b"v1-human"
    );

    let overwrite_payload = run_cli_json_ok(&[
        "--json",
        "copy",
        "--root",
        &root_arg,
        "--source",
        "src/plan.txt",
        "--destination-dir",
        "dst",
        "--on-conflict",
        "overwrite",
    ])?;
    let trash_id = overwrite_payload
        .get("data")
        .and_then(|value| value.get("entries"))
        .and_then(Value::as_array)
        .and_then(|entries| entries.first())
        .and_then(|entry| entry.get("overwrittenTrashItemId"))
        .and_then(Value::as_str)
        .ok_or("expected overwrittenTrashItemId in CLI response")?
        .to_owned();
    assert_eq!(
        fs::read(temp.path().join("dst").join("plan.txt"))?,
        b"v2-agent"
    );

    let list_trash_payload = run_cli_json_ok(&["--json", "list-trash", "--local", &root_arg])?;
    let trashed_items = list_trash_payload
        .get("data")
        .and_then(|value| value.get("items"))
        .and_then(Value::as_array)
        .ok_or("expected TrashListed items array")?;
    assert_eq!(trashed_items.len(), 1);

    let _ = run_cli_json_ok(&[
        "--json",
        "restore-trash",
        "--root",
        &root_arg,
        "--item-id",
        &trash_id,
        "--on-conflict",
        "overwrite",
    ])?;
    assert_eq!(
        fs::read(temp.path().join("dst").join("plan.txt"))?,
        b"v1-human"
    );
    Ok(())
}

#[test]
fn cli_move_dispatch_trash_and_empty_trash_honor_conflict_flags() -> TestResult {
    let temp = TempTestDir::create("move-dispatch-trash")?;
    fs::create_dir_all(temp.path().join("src"))?;
    fs::create_dir_all(temp.path().join("dst"))?;
    fs::write(temp.path().join("src").join("plan.txt"), b"v2-agent")?;
    fs::write(temp.path().join("dst").join("plan.txt"), b"v1-human")?;
    let root_arg = temp.path().to_string_lossy().into_owned();

    let _ = run_cli_json_ok(&[
        "--json",
        "move",
        "--root",
        &root_arg,
        "--source",
        "src/plan.txt",
        "--destination-dir",
        "dst",
        "--on-conflict",
        "rename",
        "--apply-to-all",
    ])?;
    assert!(!temp.path().join("src").join("plan.txt").exists());
    assert_eq!(
        fs::read(temp.path().join("dst").join("plan (1).txt"))?,
        b"v2-agent"
    );

    let dispatch_cmd = CoreCommand::CopyEntries {
        session_id: SessionId::new("cli-json-dispatch")?,
        sources: vec![String::from("dst/plan (1).txt")],
        destination_dir: String::from("src"),
        conflict_resolution: Some(ConflictResolution {
            policy: ConflictPolicy::Skip,
            apply_to_all: false,
        }),
    };
    let dispatch_json = serde_json::to_string(&dispatch_cmd)?;
    let _ = run_cli_json_ok(&[
        "--json",
        "dispatch",
        "--root",
        &root_arg,
        "--command-json",
        &dispatch_json,
    ])?;
    assert_eq!(
        fs::read(temp.path().join("src").join("plan (1).txt"))?,
        b"v2-agent"
    );

    let _ = run_cli_json_ok(&[
        "--json",
        "trash",
        "--root",
        &root_arg,
        "--path",
        "src/plan (1).txt",
    ])?;
    assert!(!temp.path().join("src").join("plan (1).txt").exists());

    let empty_payload = run_cli_json_ok(&["--json", "empty-trash", "--root", &root_arg])?;
    assert_eq!(
        empty_payload
            .get("data")
            .and_then(|value| value.get("type"))
            .and_then(Value::as_str),
        Some("trash_emptied")
    );
    Ok(())
}
