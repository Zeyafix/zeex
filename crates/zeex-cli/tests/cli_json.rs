#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use zeex_core::{
    ClipboardMode, ConflictPolicy, ConflictResolution, ContractVersion, CoreCommand,
    DEFAULT_MAX_EDITABLE_TEXT_BYTES, INTERNAL_TEMP_DIR_NAME, LOCAL_RUNTIME_STATE_FILE_NAME,
    MAX_EDITABLE_TEXT_BYTES_LIMIT, MAX_RUNTIME_STATE_BYTES, MAX_TEXT_WINDOW_BYTES, SessionId,
    TabId, UTF8_BOM,
};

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

fn run_cli_json_err(args: &[&str]) -> Result<Value, Box<dyn Error>> {
    let output = Command::new(cli_binary()).args(args).output()?;
    assert!(
        !output.status.success(),
        "expected cli failure, got stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(serde_json::from_slice(&output.stderr)?)
}

fn data_str<'a>(payload: &'a Value, field: &str) -> Option<&'a str> {
    payload
        .get("data")
        .and_then(|value| value.get(field))
        .and_then(Value::as_str)
}

fn data_u64(payload: &Value, field: &str) -> Option<u64> {
    payload
        .get("data")
        .and_then(|value| value.get(field))
        .and_then(Value::as_u64)
}

fn setup_colliding_files(temp: &TempTestDir) -> TestResult {
    fs::create_dir_all(temp.path().join("src"))?;
    fs::create_dir_all(temp.path().join("dst"))?;
    fs::write(temp.path().join("src").join("a.txt"), b"src-a")?;
    fs::write(temp.path().join("src").join("b.txt"), b"src-b")?;
    fs::write(temp.path().join("dst").join("a.txt"), b"dst-a")?;
    fs::write(temp.path().join("dst").join("b.txt"), b"dst-b")?;
    Ok(())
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

fn assert_root_listing_hides_internal_temp(root_arg: &str, session_id: &str) -> TestResult {
    let open_tab_cmd = serde_json::to_string(&CoreCommand::OpenTab {
        session_id: SessionId::new(session_id)?,
        path: String::new(),
    })?;
    let opened_tab = run_cli_json_ok(&[
        "--json",
        "dispatch",
        "--root",
        root_arg,
        "--command-json",
        &open_tab_cmd,
    ])?;
    let tab_id = data_str(&opened_tab, "tabId")
        .ok_or("expected tabId from OpenTab")?
        .to_owned();

    let list_root_cmd = serde_json::to_string(&CoreCommand::ListDirectory {
        session_id: SessionId::new(session_id)?,
        tab_id: TabId::new(tab_id)?,
        path: String::new(),
    })?;
    let listed_root = run_cli_json_ok(&[
        "--json",
        "dispatch",
        "--root",
        root_arg,
        "--command-json",
        &list_root_cmd,
    ])?;
    let root_entries = listed_root
        .get("data")
        .and_then(|value| value.get("entries"))
        .and_then(Value::as_array)
        .ok_or("expected entries array in DirectoryListed")?;
    assert!(root_entries.iter().all(|entry| {
        entry
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| name != INTERNAL_TEMP_DIR_NAME)
    }));
    Ok(())
}

fn restore_all_trashed_overwrite(root_arg: &str, session_id: &str, expected: usize) -> TestResult {
    let trash_payload = run_cli_json_ok(&[
        "--json",
        "list-trash",
        "--root",
        root_arg,
        "--session-id",
        session_id,
    ])?;
    let trashed_items = trash_payload
        .get("data")
        .and_then(|value| value.get("items"))
        .and_then(Value::as_array)
        .ok_or("expected trashed items array")?;
    assert_eq!(trashed_items.len(), expected);

    let mut args = vec![
        String::from("--json"),
        String::from("restore-trash"),
        String::from("--root"),
        root_arg.to_owned(),
        String::from("--session-id"),
        session_id.to_owned(),
    ];
    for item in trashed_items {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .ok_or("missing trash item id")?;
        args.push(String::from("--item-id"));
        args.push(id.to_owned());
    }
    args.push(String::from("--on-conflict"));
    args.push(String::from("overwrite"));
    args.push(String::from("--apply-to-all"));

    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let _ = run_cli_json_ok(&arg_refs)?;
    Ok(())
}

#[test]
fn cli_copy_conflict_resume_overwrite_apply_to_all_restores_from_trash_and_hides_state_file()
-> TestResult {
    let temp = TempTestDir::create("copy-resume-overwrite-all")?;
    setup_colliding_files(&temp)?;
    let root_arg = temp.path().to_string_lossy().into_owned();

    let prompt_payload = run_cli_json_ok(&[
        "--json",
        "copy",
        "--root",
        &root_arg,
        "--session-id",
        "owner",
        "--source",
        "src/a.txt",
        "--source",
        "src/b.txt",
        "--destination-dir",
        "dst",
    ])?;
    assert_eq!(data_str(&prompt_payload, "type"), Some("conflict_required"));
    assert_eq!(data_str(&prompt_payload, "conflictId"), Some("conflict-1"));
    assert_eq!(data_u64(&prompt_payload, "remainingItems"), Some(2));
    assert!(
        temp.path()
            .join(INTERNAL_TEMP_DIR_NAME)
            .join(LOCAL_RUNTIME_STATE_FILE_NAME)
            .exists()
    );

    let wrong_session_cmd = r#"{"type":"resolve_conflict","sessionId":"intruder","conflictId":"conflict-1","resolution":{"policy":"skip","applyToAll":true}}"#;
    let denied_payload = run_cli_json_err(&[
        "--json",
        "dispatch",
        "--root",
        &root_arg,
        "--command-json",
        wrong_session_cmd,
    ])?;
    assert_eq!(data_str(&denied_payload, "code"), Some("permission_denied"));
    assert_eq!(fs::read(temp.path().join("dst").join("a.txt"))?, b"dst-a");
    assert_eq!(fs::read(temp.path().join("dst").join("b.txt"))?, b"dst-b");

    let resolve_cmd = r#"{"type":"resolve_conflict","sessionId":"owner","conflictId":"conflict-1","resolution":{"policy":"overwrite","applyToAll":true}}"#;
    let resolved_payload = run_cli_json_ok(&[
        "--json",
        "dispatch",
        "--root",
        &root_arg,
        "--command-json",
        resolve_cmd,
    ])?;
    assert_eq!(
        data_str(&resolved_payload, "type"),
        Some("transfer_completed")
    );
    assert_eq!(
        data_str(&resolved_payload, "appliedToAllPolicy"),
        Some("overwrite")
    );
    assert_eq!(fs::read(temp.path().join("dst").join("a.txt"))?, b"src-a");
    assert_eq!(fs::read(temp.path().join("dst").join("b.txt"))?, b"src-b");

    let stale_payload = run_cli_json_err(&[
        "--json",
        "dispatch",
        "--root",
        &root_arg,
        "--command-json",
        resolve_cmd,
    ])?;
    assert_eq!(data_str(&stale_payload, "code"), Some("not_found"));
    assert_eq!(data_str(&stale_payload, "path"), Some("conflict-1"));

    restore_all_trashed_overwrite(&root_arg, "owner", 2)?;
    assert_eq!(fs::read(temp.path().join("dst").join("a.txt"))?, b"dst-a");
    assert_eq!(fs::read(temp.path().join("dst").join("b.txt"))?, b"dst-b");

    assert_root_listing_hides_internal_temp(&root_arg, "owner")
}

#[test]
fn cli_copy_conflict_step_by_step_skip_then_rename_across_processes() -> TestResult {
    let temp = TempTestDir::create("copy-step-skip-rename")?;
    setup_colliding_files(&temp)?;
    let root_arg = temp.path().to_string_lossy().into_owned();

    let first_prompt = run_cli_json_ok(&[
        "--json",
        "copy",
        "--root",
        &root_arg,
        "--session-id",
        "owner",
        "--source",
        "src/a.txt",
        "--source",
        "src/b.txt",
        "--destination-dir",
        "dst",
    ])?;
    let first_id = data_str(&first_prompt, "conflictId")
        .ok_or("expected first conflictId")?
        .to_owned();
    assert_eq!(data_u64(&first_prompt, "remainingItems"), Some(2));

    let second_prompt = run_cli_json_ok(&[
        "--json",
        "resolve-conflict",
        "--root",
        &root_arg,
        "--session-id",
        "owner",
        "--conflict-id",
        &first_id,
        "--policy",
        "skip",
    ])?;
    assert_eq!(data_str(&second_prompt, "type"), Some("conflict_required"));
    let second_id = data_str(&second_prompt, "conflictId")
        .ok_or("expected second conflictId")?
        .to_owned();
    assert_ne!(first_id, second_id);
    assert_eq!(data_u64(&second_prompt, "completedCount"), Some(1));
    assert_eq!(data_u64(&second_prompt, "remainingItems"), Some(1));

    let completed = run_cli_json_ok(&[
        "--json",
        "resolve-conflict",
        "--root",
        &root_arg,
        "--session-id",
        "owner",
        "--conflict-id",
        &second_id,
        "--policy",
        "rename",
    ])?;
    assert_eq!(data_str(&completed, "type"), Some("transfer_completed"));
    assert_eq!(fs::read(temp.path().join("dst").join("a.txt"))?, b"dst-a");
    assert_eq!(fs::read(temp.path().join("dst").join("b.txt"))?, b"dst-b");
    assert_eq!(
        fs::read(temp.path().join("dst").join("b (1).txt"))?,
        b"src-b"
    );
    Ok(())
}

#[test]
fn cli_copy_conflict_cancel_preserves_files_and_rejects_stale_retry() -> TestResult {
    let temp = TempTestDir::create("copy-cancel-stale")?;
    setup_colliding_files(&temp)?;
    let root_arg = temp.path().to_string_lossy().into_owned();

    let cancel_prompt = run_cli_json_ok(&[
        "--json",
        "copy",
        "--root",
        &root_arg,
        "--session-id",
        "owner",
        "--source",
        "src/a.txt",
        "--source",
        "src/b.txt",
        "--destination-dir",
        "dst",
    ])?;
    let cancel_id = data_str(&cancel_prompt, "conflictId")
        .ok_or("expected cancel conflictId")?
        .to_owned();

    let cancelled = run_cli_json_ok(&[
        "--json",
        "cancel-conflict",
        "--root",
        &root_arg,
        "--session-id",
        "owner",
        "--conflict-id",
        &cancel_id,
    ])?;
    assert_eq!(data_str(&cancelled, "type"), Some("conflict_cancelled"));
    assert_eq!(data_u64(&cancelled, "cancelledItems"), Some(2));
    assert_eq!(fs::read(temp.path().join("dst").join("a.txt"))?, b"dst-a");
    assert_eq!(fs::read(temp.path().join("dst").join("b.txt"))?, b"dst-b");

    let stale_cancel = run_cli_json_err(&[
        "--json",
        "cancel-conflict",
        "--root",
        &root_arg,
        "--session-id",
        "owner",
        "--conflict-id",
        &cancel_id,
    ])?;
    assert_eq!(data_str(&stale_cancel, "code"), Some("not_found"));
    assert_eq!(data_str(&stale_cancel, "path"), Some(cancel_id.as_str()));
    Ok(())
}

#[test]
fn cli_clipboard_copy_paste_rename_and_clear_across_processes() -> TestResult {
    let temp = TempTestDir::create("clipboard-copy-paste")?;
    setup_colliding_files(&temp)?;
    let root_arg = temp.path().to_string_lossy().into_owned();

    let set_copy_cmd = serde_json::to_string(&CoreCommand::SetClipboard {
        session_id: SessionId::new("owner")?,
        mode: ClipboardMode::Copy,
        paths: vec![String::from("src/a.txt")],
    })?;
    let set_copy = run_cli_json_ok(&[
        "--json",
        "dispatch",
        "--root",
        &root_arg,
        "--command-json",
        &set_copy_cmd,
    ])?;
    assert_eq!(data_str(&set_copy, "type"), Some("clipboard_updated"));

    let paste_rename_cmd = serde_json::to_string(&CoreCommand::PasteClipboard {
        session_id: SessionId::new("owner")?,
        destination_dir: String::from("dst"),
        conflict_resolution: Some(ConflictResolution {
            policy: ConflictPolicy::Rename,
            apply_to_all: false,
        }),
    })?;
    let pasted_copy = run_cli_json_ok(&[
        "--json",
        "dispatch",
        "--root",
        &root_arg,
        "--command-json",
        &paste_rename_cmd,
    ])?;
    assert_eq!(data_str(&pasted_copy, "type"), Some("transfer_completed"));
    assert!(temp.path().join("src").join("a.txt").exists());
    assert_eq!(
        fs::read(temp.path().join("dst").join("a (1).txt"))?,
        b"src-a"
    );

    let cleared = run_cli_json_ok(&[
        "--json",
        "clear-clipboard",
        "--root",
        &root_arg,
        "--session-id",
        "owner",
    ])?;
    assert_eq!(data_str(&cleared, "type"), Some("clipboard_updated"));
    let paste_after_clear = run_cli_json_err(&[
        "--json",
        "paste",
        "--root",
        &root_arg,
        "--session-id",
        "owner",
        "--destination-dir",
        "src",
    ])?;
    assert_eq!(data_str(&paste_after_clear, "code"), Some("not_found"));
    assert_eq!(data_str(&paste_after_clear, "path"), Some("clipboard"));
    Ok(())
}

#[test]
fn cli_clipboard_cut_paste_conflict_cancel_and_overwrite_across_processes() -> TestResult {
    let temp = TempTestDir::create("clipboard-cut-paste")?;
    setup_colliding_files(&temp)?;
    let root_arg = temp.path().to_string_lossy().into_owned();

    let set_cut = run_cli_json_ok(&[
        "--json",
        "set-clipboard",
        "--root",
        &root_arg,
        "--session-id",
        "owner",
        "--mode",
        "cut",
        "--path",
        "src/a.txt",
        "--path",
        "src/b.txt",
    ])?;
    assert_eq!(data_str(&set_cut, "type"), Some("clipboard_updated"));

    let cut_prompt = run_cli_json_ok(&[
        "--json",
        "paste",
        "--root",
        &root_arg,
        "--session-id",
        "owner",
        "--destination-dir",
        "dst",
    ])?;
    assert_eq!(data_str(&cut_prompt, "type"), Some("conflict_required"));
    let cut_conflict_id = data_str(&cut_prompt, "conflictId")
        .ok_or("expected cut conflictId")?
        .to_owned();
    assert!(temp.path().join("src").join("a.txt").exists());
    assert!(temp.path().join("src").join("b.txt").exists());

    let cut_cancelled = run_cli_json_ok(&[
        "--json",
        "cancel-conflict",
        "--root",
        &root_arg,
        "--session-id",
        "owner",
        "--conflict-id",
        &cut_conflict_id,
    ])?;
    assert_eq!(data_str(&cut_cancelled, "type"), Some("conflict_cancelled"));
    assert!(temp.path().join("src").join("a.txt").exists());
    assert!(temp.path().join("src").join("b.txt").exists());

    let retry_cut_prompt = run_cli_json_ok(&[
        "--json",
        "paste",
        "--root",
        &root_arg,
        "--session-id",
        "owner",
        "--destination-dir",
        "dst",
    ])?;
    let retry_conflict_id = data_str(&retry_cut_prompt, "conflictId")
        .ok_or("expected retry cut conflictId")?
        .to_owned();

    let cut_resolved = run_cli_json_ok(&[
        "--json",
        "resolve-conflict",
        "--root",
        &root_arg,
        "--session-id",
        "owner",
        "--conflict-id",
        &retry_conflict_id,
        "--policy",
        "overwrite",
        "--apply-to-all",
    ])?;
    assert_eq!(data_str(&cut_resolved, "type"), Some("transfer_completed"));
    assert!(!temp.path().join("src").join("a.txt").exists());
    assert!(!temp.path().join("src").join("b.txt").exists());
    assert_eq!(fs::read(temp.path().join("dst").join("a.txt"))?, b"src-a");
    assert_eq!(fs::read(temp.path().join("dst").join("b.txt"))?, b"src-b");

    let empty_paste = run_cli_json_err(&[
        "--json",
        "paste",
        "--root",
        &root_arg,
        "--session-id",
        "owner",
        "--destination-dir",
        "dst",
    ])?;
    assert_eq!(data_str(&empty_paste, "code"), Some("not_found"));
    assert_eq!(data_str(&empty_paste, "path"), Some("clipboard"));

    restore_all_trashed_overwrite(&root_arg, "owner", 2)?;
    assert_eq!(fs::read(temp.path().join("dst").join("a.txt"))?, b"dst-a");
    assert_eq!(fs::read(temp.path().join("dst").join("b.txt"))?, b"dst-b");
    Ok(())
}

fn snapshot_content(payload: &Value) -> Option<&str> {
    payload
        .get("data")
        .and_then(|value| value.get("snapshot"))
        .and_then(|snap| snap.get("content"))
        .and_then(Value::as_str)
}

#[test]
fn cli_text_open_edit_undo_redo_save_conflict_force_and_close_across_processes() -> TestResult {
    let temp = TempTestDir::create("text-edit-save-conflict")?;
    let note_path = temp.path().join("note.txt");
    let mut initial_bytes = Vec::from(UTF8_BOM);
    initial_bytes.extend_from_slice("Первая\r\nВторая\r\n".as_bytes());
    fs::write(&note_path, &initial_bytes)?;
    let root_arg = temp.path().to_string_lossy().into_owned();

    let opened = run_cli_json_ok(&[
        "--json",
        "text-open",
        "--root",
        &root_arg,
        "--session-id",
        "cli-editor",
        "--path",
        "note.txt",
    ])?;
    assert_eq!(data_str(&opened, "type"), Some("text_document_opened"));
    let outcome = opened
        .get("data")
        .and_then(|value| value.get("outcome"))
        .ok_or("missing outcome in text_document_opened")?;
    assert_eq!(
        outcome.get("mode").and_then(Value::as_str),
        Some("editable")
    );
    let document_id = outcome
        .get("documentId")
        .and_then(Value::as_str)
        .ok_or("missing documentId in text_document_opened")?
        .to_owned();

    for content in ["Первая\nШаг 1\n", "Первая\nШаг 2\n"] {
        let _ = run_cli_json_ok(&[
            "--json",
            "text-edit",
            "--root",
            &root_arg,
            "--session-id",
            "cli-editor",
            "--document-id",
            &document_id,
            "--content",
            content,
        ])?;
    }

    let undone = run_cli_json_ok(&[
        "--json",
        "text-undo",
        "--root",
        &root_arg,
        "--session-id",
        "cli-editor",
        "--document-id",
        &document_id,
    ])?;
    assert_eq!(snapshot_content(&undone), Some("Первая\nШаг 1\n"));

    let redone = run_cli_json_ok(&[
        "--json",
        "text-redo",
        "--root",
        &root_arg,
        "--session-id",
        "cli-editor",
        "--document-id",
        &document_id,
    ])?;
    assert_eq!(snapshot_content(&redone), Some("Первая\nШаг 2\n"));

    let saved = run_cli_json_ok(&[
        "--json",
        "text-save",
        "--root",
        &root_arg,
        "--session-id",
        "cli-editor",
        "--document-id",
        &document_id,
    ])?;
    assert_eq!(data_str(&saved, "type"), Some("text_document_saved"));
    let mut expected_saved = Vec::from(UTF8_BOM);
    expected_saved.extend_from_slice("Первая\r\nШаг 2\r\n".as_bytes());
    assert_eq!(fs::read(&note_path)?, expected_saved);

    verify_cli_text_conflict_force_and_close(&root_arg, &document_id, &note_path)
}

fn verify_cli_text_conflict_force_and_close(
    root_arg: &str,
    document_id: &str,
    note_path: &Path,
) -> TestResult {
    fs::write(note_path, b"concurrent-change\r\n")?;
    let _ = run_cli_json_ok(&[
        "--json",
        "text-edit",
        "--root",
        root_arg,
        "--session-id",
        "cli-editor",
        "--document-id",
        document_id,
        "--content",
        "cli-final\n",
    ])?;
    let conflict = run_cli_json_ok(&[
        "--json",
        "text-save",
        "--root",
        root_arg,
        "--session-id",
        "cli-editor",
        "--document-id",
        document_id,
    ])?;
    assert_eq!(
        data_str(&conflict, "type"),
        Some("text_document_external_conflict")
    );
    assert_eq!(fs::read(note_path)?, b"concurrent-change\r\n");

    let forced = run_cli_json_ok(&[
        "--json",
        "text-save",
        "--root",
        root_arg,
        "--session-id",
        "cli-editor",
        "--document-id",
        document_id,
        "--force",
    ])?;
    assert_eq!(data_str(&forced, "type"), Some("text_document_saved"));
    let mut expected_forced = Vec::from(UTF8_BOM);
    expected_forced.extend_from_slice(b"cli-final\r\n");
    assert_eq!(fs::read(note_path)?, expected_forced);

    let closed = run_cli_json_ok(&[
        "--json",
        "text-close",
        "--root",
        root_arg,
        "--session-id",
        "cli-editor",
        "--document-id",
        document_id,
    ])?;
    assert_eq!(data_str(&closed, "type"), Some("text_document_closed"));

    let after_close = run_cli_json_err(&[
        "--json",
        "text-edit",
        "--root",
        root_arg,
        "--session-id",
        "cli-editor",
        "--document-id",
        document_id,
        "--content",
        "stale\n",
    ])?;
    assert_eq!(data_str(&after_close, "code"), Some("not_found"));
    Ok(())
}

#[test]
fn cli_text_rejects_binary_files_and_paginates_oversized_windows() -> TestResult {
    let temp = TempTestDir::create("text-binary-and-windows")?;
    let binary_bytes = [0x89, b'P', b'N', b'G', 0x00, 0x01, 0x02];
    let binary_path = temp.path().join("fake.txt");
    fs::write(&binary_path, binary_bytes)?;

    let large_text = "Строка 🚀 данных\r\n".repeat(12);
    fs::write(temp.path().join("huge.txt"), large_text.as_bytes())?;
    let root_arg = temp.path().to_string_lossy().into_owned();

    let binary_err = run_cli_json_err(&[
        "--json",
        "text-open",
        "--root",
        &root_arg,
        "--path",
        "fake.txt",
    ])?;
    assert_eq!(data_str(&binary_err, "code"), Some("binary_text_file"));
    assert_eq!(fs::read(&binary_path)?, binary_bytes);

    let opened_large = run_cli_json_ok(&[
        "--json",
        "text-open",
        "--root",
        &root_arg,
        "--path",
        "huge.txt",
        "--max-editable-bytes",
        "32",
        "--window-bytes",
        "25",
    ])?;
    let outcome = opened_large
        .get("data")
        .and_then(|value| value.get("outcome"))
        .ok_or("missing outcome for oversized open")?;
    assert_eq!(
        outcome.get("mode").and_then(Value::as_str),
        Some("read_only_too_large")
    );
    let initial_window = outcome
        .get("initialWindow")
        .ok_or("missing initialWindow in oversized open")?;
    let mut reconstructed = initial_window
        .get("content")
        .and_then(Value::as_str)
        .ok_or("missing initialWindow content")?
        .to_owned();
    let mut has_more = initial_window
        .get("hasMore")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut next_offset = initial_window
        .get("nextByteOffset")
        .and_then(Value::as_u64)
        .ok_or("missing initialWindow nextByteOffset")?;

    while has_more {
        let offset_arg = next_offset.to_string();
        let page = run_cli_json_ok(&[
            "--json",
            "text-window",
            "--root",
            &root_arg,
            "--path",
            "huge.txt",
            "--offset-bytes",
            &offset_arg,
            "--max-bytes",
            "25",
        ])?;
        assert_eq!(data_str(&page, "type"), Some("text_window_read"));
        let window = page
            .get("data")
            .and_then(|value| value.get("window"))
            .ok_or("missing window in text_window_read")?;
        reconstructed.push_str(
            window
                .get("content")
                .and_then(Value::as_str)
                .ok_or("missing window content")?,
        );
        has_more = window
            .get("hasMore")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        next_offset = window
            .get("nextByteOffset")
            .and_then(Value::as_u64)
            .ok_or("missing window nextByteOffset")?;
    }

    assert_eq!(reconstructed, large_text.replace("\r\n", "\n"));
    Ok(())
}

fn assert_cli_rejects_excessive_text_limits(root_arg: &str) -> TestResult {
    let huge_editable_arg = MAX_EDITABLE_TEXT_BYTES_LIMIT.saturating_add(1).to_string();
    let huge_editable_err = run_cli_json_err(&[
        "--json",
        "text-open",
        "--root",
        root_arg,
        "--path",
        "big-0.txt",
        "--max-editable-bytes",
        &huge_editable_arg,
    ])?;
    assert_eq!(
        data_str(&huge_editable_err, "code"),
        Some("resource_limit_exceeded")
    );

    let huge_window_arg = MAX_TEXT_WINDOW_BYTES.saturating_add(1).to_string();
    let huge_window_err = run_cli_json_err(&[
        "--json",
        "text-window",
        "--root",
        root_arg,
        "--path",
        "big-0.txt",
        "--max-bytes",
        &huge_window_arg,
    ])?;
    assert_eq!(
        data_str(&huge_window_err, "code"),
        Some("invalid_text_window")
    );
    Ok(())
}

#[test]
fn cli_text_memory_budget_prevents_persisted_state_lockout_and_allows_reversible_close()
-> TestResult {
    let temp = TempTestDir::create("text-budget-recovery")?;
    let two_mib = "x".repeat(DEFAULT_MAX_EDITABLE_TEXT_BYTES);
    for index in 0_usize..4 {
        fs::write(temp.path().join(format!("big-{index}.txt")), &two_mib)?;
    }
    let root_arg = temp.path().to_string_lossy().into_owned();

    assert_cli_rejects_excessive_text_limits(&root_arg)?;

    let mut opened_ids = Vec::new();
    for index in 0_usize..3 {
        let path_arg = format!("big-{index}.txt");
        let opened = run_cli_json_ok(&[
            "--json",
            "text-open",
            "--root",
            &root_arg,
            "--session-id",
            "cli-budget",
            "--path",
            &path_arg,
        ])?;
        let doc_id = opened
            .get("data")
            .and_then(|value| value.get("outcome"))
            .and_then(|value| value.get("documentId"))
            .and_then(Value::as_str)
            .ok_or("missing documentId from text-open")?
            .to_owned();
        opened_ids.push(doc_id);
    }

    let fourth_err = run_cli_json_err(&[
        "--json",
        "text-open",
        "--root",
        &root_arg,
        "--session-id",
        "cli-budget",
        "--path",
        "big-3.txt",
    ])?;
    assert_eq!(
        data_str(&fourth_err, "code"),
        Some("resource_limit_exceeded")
    );

    let state_file = temp
        .path()
        .join(INTERNAL_TEMP_DIR_NAME)
        .join(LOCAL_RUNTIME_STATE_FILE_NAME);
    assert!(fs::metadata(&state_file)?.len() <= MAX_RUNTIME_STATE_BYTES);

    let first_id = opened_ids
        .first()
        .ok_or("missing first opened document id")?;
    let closed = run_cli_json_ok(&[
        "--json",
        "text-close",
        "--root",
        &root_arg,
        "--session-id",
        "cli-budget",
        "--document-id",
        first_id,
    ])?;
    assert_eq!(data_str(&closed, "type"), Some("text_document_closed"));

    let fourth_ok = run_cli_json_ok(&[
        "--json",
        "text-open",
        "--root",
        &root_arg,
        "--session-id",
        "cli-budget",
        "--path",
        "big-3.txt",
    ])?;
    assert_eq!(data_str(&fourth_ok, "type"), Some("text_document_opened"));
    Ok(())
}
