#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder, SamplingFactor};
use png::{BitDepth, ColorType as PngColorType, Compression, Encoder as PngEncoder};
use serde_json::Value;
use zeex_core::{
    ClientKind, ClipboardMode, ConflictPolicy, ConflictResolution, ContractVersion, CoreCommand,
    CoreEvent, CoreRuntime, FsChangeKind, INTERNAL_TEMP_DIR_NAME, ImageFormat, JpegRotationMode,
    LOCAL_RUNTIME_STATE_FILE_NAME, PreviewRequest, RotationDirection, SessionEvent, SessionId,
    TabId, TransportSecurityMode,
};
use zeex_server::auth::{IssuedPcSession, PcAuthManager, QrClaimOutcome, QrPairingPayload};
use zeex_server::server::PcAccessServer;
use zeex_server::transport::NetworkIdentity;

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

fn encode_cli_test_jpeg(width: u16, height: u16) -> Result<Vec<u8>, Box<dyn Error>> {
    let w = usize::from(width);
    let h = usize::from(height);
    let mut pixels = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        for col in 0..w {
            let color = match (row < h / 2, col < w / 2) {
                (true, true) => [215_u8, 35, 35],
                (true, false) => [35_u8, 215, 35],
                (false, true) => [35_u8, 35, 215],
                (false, false) => [225_u8, 215, 40],
            };
            pixels.extend_from_slice(&color);
        }
    }
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new(&mut out, 88);
    encoder.set_sampling_factor(SamplingFactor::F_1_1);
    encoder.encode(&pixels, width, height, JpegColorType::Rgb)?;
    Ok(out)
}

fn encode_cli_test_png(width: u32, height: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let pixel_width = usize::try_from(width)?;
    let pixel_height = usize::try_from(height)?;
    let mut pixels = Vec::with_capacity(pixel_width * pixel_height * 4);
    for row in 0..pixel_height {
        for col in 0..pixel_width {
            let red = u8::try_from((col * 13 + row * 5) % 256)?;
            let green = u8::try_from((row * 7 + col * 11 + 19) % 256)?;
            let blue = u8::try_from((col * 5 + row * 9 + 53) % 256)?;
            pixels.extend_from_slice(&[red, green, blue, 255]);
        }
    }
    let mut out = Vec::new();
    {
        let mut encoder = PngEncoder::new(&mut out, width, height);
        encoder.set_color(PngColorType::Rgba);
        encoder.set_depth(BitDepth::Eight);
        encoder.set_compression(Compression::Fast);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&pixels)?;
    }
    Ok(out)
}

fn verify_cli_image_dispatch_png_and_errors(
    root_arg: &str,
    initial_rgba_bytes: &[u8],
) -> TestResult {
    let rotate_left_cmd = serde_json::to_string(&CoreCommand::RotateImage {
        session_id: SessionId::new("cli-agent")?,
        path: String::from("photos/camera.jpg"),
        direction: RotationDirection::Left90,
    })?;
    let dispatched_left = run_cli_json_ok(&[
        "--json",
        "dispatch",
        "--root",
        root_arg,
        "--command-json",
        &rotate_left_cmd,
    ])?;
    assert_eq!(data_str(&dispatched_left, "type"), Some("image_rotated"));

    let preview_cmd = serde_json::to_string(&CoreCommand::LoadImagePreview {
        session_id: SessionId::new("cli-agent")?,
        path: String::from("photos/camera.jpg"),
        request: PreviewRequest::new(32, 32),
    })?;
    let restored_payload = run_cli_json_ok(&[
        "--json",
        "dispatch",
        "--root",
        root_arg,
        "--command-json",
        &preview_cmd,
    ])?;
    let restored_event: CoreEvent = serde_json::from_value(
        restored_payload
            .get("data")
            .cloned()
            .ok_or("missing data in dispatch preview response")?,
    )?;
    let CoreEvent::ImagePreviewLoaded {
        preview: restored_preview,
        ..
    } = restored_event
    else {
        return Err("expected restored ImagePreviewLoaded event".into());
    };
    assert_eq!(restored_preview.rgba_bytes, initial_rgba_bytes);

    let png_rotated = run_cli_json_ok(&[
        "--json",
        "image-rotate",
        "--local",
        root_arg,
        "--session-id",
        "cli-agent",
        "--path",
        "photos/sprite.png",
        "--direction",
        "left",
    ])?;
    let CoreEvent::ImageRotated {
        report: png_report, ..
    } = serde_json::from_value(
        png_rotated
            .get("data")
            .cloned()
            .ok_or("missing data in PNG image-rotate response")?,
    )?
    else {
        return Err("expected PNG ImageRotated event".into());
    };
    assert_eq!(png_report.format, ImageFormat::Png);
    assert_eq!((png_report.width, png_report.height), (16, 32));

    let unsupported = run_cli_json_err(&[
        "--json",
        "image-inspect",
        "--local",
        root_arg,
        "--path",
        "photos/notes.txt",
    ])?;
    assert_eq!(
        data_str(&unsupported, "code"),
        Some("unsupported_image_format")
    );

    let corrupt = run_cli_json_err(&[
        "--json",
        "image-preview",
        "--local",
        root_arg,
        "--path",
        "photos/corrupt.png",
    ])?;
    assert_eq!(data_str(&corrupt, "code"), Some("invalid_image_data"));
    Ok(())
}

fn verify_cli_inspect_and_preview(root_arg: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let inspected = run_cli_json_ok(&[
        "--json",
        "image-inspect",
        "--local",
        root_arg,
        "--session-id",
        "cli-agent",
        "--path",
        "photos/camera.jpg",
    ])?;
    assert_eq!(data_str(&inspected, "type"), Some("image_inspected"));
    let inspect_event: CoreEvent = serde_json::from_value(
        inspected
            .get("data")
            .cloned()
            .ok_or("missing data in image-inspect response")?,
    )?;
    let CoreEvent::ImageInspected { metadata, .. } = inspect_event else {
        return Err("expected ImageInspected event".into());
    };
    assert_eq!(metadata.format, ImageFormat::Jpeg);
    assert_eq!((metadata.display_width, metadata.display_height), (64, 32));

    let preview_payload = run_cli_json_ok(&[
        "--json",
        "image-preview",
        "--local",
        root_arg,
        "--session-id",
        "cli-agent",
        "--path",
        "photos/camera.jpg",
        "--max-width",
        "32",
        "--max-height",
        "32",
    ])?;
    assert_eq!(
        data_str(&preview_payload, "type"),
        Some("image_preview_loaded")
    );
    assert!(
        preview_payload
            .get("data")
            .and_then(|value| value.get("preview"))
            .and_then(|value| value.get("rgbaBytes"))
            .and_then(Value::as_str)
            .is_some()
    );
    let initial_preview_event: CoreEvent = serde_json::from_value(
        preview_payload
            .get("data")
            .cloned()
            .ok_or("missing data in image-preview response")?,
    )?;
    let CoreEvent::ImagePreviewLoaded {
        preview: initial_preview,
        ..
    } = initial_preview_event
    else {
        return Err("expected ImagePreviewLoaded event".into());
    };
    assert_eq!((initial_preview.width, initial_preview.height), (32, 16));
    assert_eq!(initial_preview.rgba_bytes.len(), 32 * 16 * 4);
    Ok(initial_preview.rgba_bytes)
}

#[test]
fn cli_image_inspect_preview_rotate_and_dispatch_match_core_contracts() -> TestResult {
    let temp = TempTestDir::create("image-commands")?;
    fs::create_dir_all(temp.path().join("photos"))?;
    fs::write(
        temp.path().join("photos").join("camera.jpg"),
        encode_cli_test_jpeg(64, 32)?,
    )?;
    fs::write(
        temp.path().join("photos").join("sprite.png"),
        encode_cli_test_png(32, 16)?,
    )?;
    fs::write(temp.path().join("photos").join("notes.txt"), b"hello")?;
    fs::write(
        temp.path().join("photos").join("corrupt.png"),
        b"\x89PNG\r\n\x1a\nbroken",
    )?;
    let root_arg = temp.path().to_string_lossy().into_owned();

    let observer_id = SessionId::new("android-observer")?;
    {
        let mut runtime = CoreRuntime::open_persisted(temp.path())?;
        let _ = runtime
            .sessions_mut()
            .create_session(observer_id.clone(), ClientKind::Android)?;
        runtime.save_persisted_state()?;
    }

    let initial_rgba_bytes = verify_cli_inspect_and_preview(&root_arg)?;

    let rotated_right = run_cli_json_ok(&[
        "--json",
        "image-rotate",
        "--local",
        &root_arg,
        "--session-id",
        "cli-agent",
        "--path",
        "photos/camera.jpg",
        "--direction",
        "right",
    ])?;
    let right_event: CoreEvent = serde_json::from_value(
        rotated_right
            .get("data")
            .cloned()
            .ok_or("missing data in image-rotate response")?,
    )?;
    let CoreEvent::ImageRotated { report, .. } = right_event else {
        return Err("expected ImageRotated event".into());
    };
    assert_eq!(
        report.jpeg_rotation_mode,
        Some(JpegRotationMode::LosslessDct)
    );
    assert_eq!((report.width, report.height), (32, 64));

    {
        let mut persisted_runtime = CoreRuntime::open_persisted(temp.path())?;
        let observer_events = persisted_runtime
            .sessions_mut()
            .drain_events(&observer_id)?;
        assert!(observer_events.iter().any(|event| matches!(
            event,
            SessionEvent::FsChanged(change)
                if change.kind == FsChangeKind::Modified
                    && change.origin_session_id.as_str() == "cli-agent"
                    && change.affected_paths == vec![String::from("photos/camera.jpg")]
                    && change.parent_directories == vec![String::from("photos")]
        )));
    }

    verify_cli_image_dispatch_png_and_errors(&root_arg, &initial_rgba_bytes)
}

fn pair_remote_cli_session(
    auth: &mut PcAuthManager,
    label: &str,
    now_unix_secs: u64,
) -> Result<IssuedPcSession, Box<dyn Error>> {
    let challenge = auth.create_qr_challenge(label, TransportSecurityMode::Tls, now_unix_secs)?;
    let parsed = QrPairingPayload::parse(&challenge.qr_payload)?;
    auth.approve_qr_challenge(
        &parsed.challenge_id,
        &parsed.verification_nonce,
        now_unix_secs,
    )?;
    match auth.claim_qr_challenge(
        &challenge.challenge_id,
        &challenge.claim_secret,
        now_unix_secs,
    )? {
        QrClaimOutcome::Approved(issued) => Ok(issued),
        other => Err(format!("expected approved QR claim, got {other:?}").into()),
    }
}

async fn run_cli_json_ok_async(args: Vec<String>) -> Result<Value, Box<dyn Error>> {
    let output =
        tokio::task::spawn_blocking(move || Command::new(cli_binary()).args(&args).output())
            .await??;
    assert!(
        output.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

async fn run_cli_json_err_async(args: Vec<String>) -> Result<Value, Box<dyn Error>> {
    let output =
        tokio::task::spawn_blocking(move || Command::new(cli_binary()).args(&args).output())
            .await??;
    assert!(
        !output.status.success(),
        "expected cli failure, got stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(serde_json::from_slice(&output.stderr)?)
}

async fn verify_remote_cli_negative_cases(
    server_url: &str,
    token: &str,
    fingerprint: &str,
    session_id: &str,
) -> TestResult {
    let wrong_fp = "00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00";
    let bad_fp_err = run_cli_json_err_async(vec![
        String::from("--json"),
        String::from("image-inspect"),
        String::from("--server-url"),
        server_url.to_owned(),
        String::from("--token"),
        token.to_owned(),
        String::from("--session-id"),
        session_id.to_owned(),
        String::from("--tls-fingerprint"),
        String::from(wrong_fp),
        String::from("--path"),
        String::from("photos/camera.jpg"),
    ])
    .await?;
    assert_eq!(
        data_str(&bad_fp_err, "code"),
        Some("tls_verification_failed")
    );

    let missing_fp_err = run_cli_json_err_async(vec![
        String::from("--json"),
        String::from("image-inspect"),
        String::from("--server-url"),
        server_url.to_owned(),
        String::from("--token"),
        token.to_owned(),
        String::from("--session-id"),
        session_id.to_owned(),
        String::from("--path"),
        String::from("photos/camera.jpg"),
    ])
    .await?;
    assert_eq!(
        data_str(&missing_fp_err, "code"),
        Some("missing_tls_fingerprint")
    );

    let mismatch_err = run_cli_json_err_async(vec![
        String::from("--json"),
        String::from("image-rotate"),
        String::from("--server-url"),
        server_url.to_owned(),
        String::from("--token"),
        token.to_owned(),
        String::from("--session-id"),
        String::from("android-observer"),
        String::from("--tls-fingerprint"),
        fingerprint.to_owned(),
        String::from("--path"),
        String::from("photos/camera.jpg"),
        String::from("--direction"),
        String::from("right"),
    ])
    .await?;
    assert_eq!(data_str(&mismatch_err, "code"), Some("session_mismatch"));

    let unsupported_err = run_cli_json_err_async(vec![
        String::from("--json"),
        String::from("image-inspect"),
        String::from("--server-url"),
        server_url.to_owned(),
        String::from("--token"),
        token.to_owned(),
        String::from("--session-id"),
        session_id.to_owned(),
        String::from("--tls-fingerprint"),
        fingerprint.to_owned(),
        String::from("--path"),
        String::from("photos/notes.txt"),
    ])
    .await?;
    assert_eq!(
        data_str(&unsupported_err, "code"),
        Some("unsupported_image_format")
    );

    let corrupt_err = run_cli_json_err_async(vec![
        String::from("--json"),
        String::from("image-preview"),
        String::from("--server-url"),
        server_url.to_owned(),
        String::from("--token"),
        token.to_owned(),
        String::from("--session-id"),
        session_id.to_owned(),
        String::from("--tls-fingerprint"),
        fingerprint.to_owned(),
        String::from("--path"),
        String::from("photos/corrupt.png"),
    ])
    .await?;
    assert_eq!(data_str(&corrupt_err, "code"), Some("invalid_image_data"));
    Ok(())
}

async fn verify_remote_cli_inspect_and_cached_preview(
    server_url: &str,
    token: &str,
    fingerprint: &str,
    session_id: &str,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let inspected = run_cli_json_ok_async(vec![
        String::from("--json"),
        String::from("image-inspect"),
        String::from("--server-url"),
        server_url.to_owned(),
        String::from("--token"),
        token.to_owned(),
        String::from("--session-id"),
        session_id.to_owned(),
        String::from("--tls-fingerprint"),
        fingerprint.to_owned(),
        String::from("--path"),
        String::from("photos/camera.jpg"),
    ])
    .await?;
    assert_eq!(data_str(&inspected, "type"), Some("image_inspected"));
    let CoreEvent::ImageInspected { metadata, .. } = serde_json::from_value(
        inspected
            .get("data")
            .cloned()
            .ok_or("missing data in remote image-inspect response")?,
    )?
    else {
        return Err("expected remote ImageInspected event".into());
    };
    assert_eq!(metadata.format, ImageFormat::Jpeg);
    assert_eq!((metadata.display_width, metadata.display_height), (64, 32));

    let preview_first = run_cli_json_ok_async(vec![
        String::from("--json"),
        String::from("image-preview"),
        String::from("--server-url"),
        server_url.to_owned(),
        String::from("--token"),
        token.to_owned(),
        String::from("--tls-fingerprint"),
        fingerprint.to_owned(),
        String::from("--path"),
        String::from("photos/camera.jpg"),
        String::from("--max-width"),
        String::from("32"),
        String::from("--max-height"),
        String::from("32"),
    ])
    .await?;
    let CoreEvent::ImagePreviewLoaded {
        preview: first_preview,
        cache_hit: first_hit,
        ..
    } = serde_json::from_value(
        preview_first
            .get("data")
            .cloned()
            .ok_or("missing data in remote image-preview response")?,
    )?
    else {
        return Err("expected remote ImagePreviewLoaded event".into());
    };
    assert!(!first_hit);
    assert_eq!((first_preview.width, first_preview.height), (32, 16));

    let preview_cached = run_cli_json_ok_async(vec![
        String::from("--json"),
        String::from("image-preview"),
        String::from("--server-url"),
        server_url.to_owned(),
        String::from("--token"),
        token.to_owned(),
        String::from("--session-id"),
        session_id.to_owned(),
        String::from("--tls-fingerprint"),
        fingerprint.to_owned(),
        String::from("--path"),
        String::from("photos/camera.jpg"),
        String::from("--max-width"),
        String::from("32"),
        String::from("--max-height"),
        String::from("32"),
    ])
    .await?;
    let CoreEvent::ImagePreviewLoaded {
        preview: cached_preview,
        cache_hit: second_hit,
        ..
    } = serde_json::from_value(
        preview_cached
            .get("data")
            .cloned()
            .ok_or("missing data in cached remote image-preview response")?,
    )?
    else {
        return Err("expected cached remote ImagePreviewLoaded event".into());
    };
    assert!(second_hit);
    assert_eq!(cached_preview, first_preview);
    Ok(first_preview.rgba_bytes)
}

fn remote_cli_args(
    subcommand: &str,
    server_url: &str,
    token: &str,
    fingerprint: &str,
    session_id: Option<&str>,
    extra: &[&str],
) -> Vec<String> {
    let mut args = vec![
        String::from("--json"),
        subcommand.to_owned(),
        String::from("--server-url"),
        server_url.to_owned(),
        String::from("--token"),
        token.to_owned(),
        String::from("--tls-fingerprint"),
        fingerprint.to_owned(),
    ];
    if let Some(sid) = session_id {
        args.push(String::from("--session-id"));
        args.push(sid.to_owned());
    }
    for item in extra {
        args.push((*item).to_owned());
    }
    args
}

async fn verify_remote_cli_rotations_and_dispatch(
    server: &PcAccessServer,
    server_url: &str,
    token: &str,
    fingerprint: &str,
    pc_session: &SessionId,
    android_observer: &SessionId,
    initial_rgba: &[u8],
) -> TestResult {
    let sid = pc_session.as_str();
    let rotated_right = run_cli_json_ok_async(remote_cli_args(
        "image-rotate",
        server_url,
        token,
        fingerprint,
        Some(sid),
        &["--path", "photos/camera.jpg", "--direction", "right"],
    ))
    .await?;
    let CoreEvent::ImageRotated { report, .. } = serde_json::from_value(
        rotated_right
            .get("data")
            .cloned()
            .ok_or("missing data in remote image-rotate response")?,
    )?
    else {
        return Err("expected remote ImageRotated event".into());
    };
    assert_eq!(
        report.jpeg_rotation_mode,
        Some(JpegRotationMode::LosslessDct)
    );
    assert_eq!((report.width, report.height), (32, 64));

    let observer_events = server
        .with_runtime_mut(|rt| rt.sessions_mut().drain_events(android_observer))
        .await?;
    assert!(observer_events.iter().any(|event| matches!(
        event,
        SessionEvent::FsChanged(change)
            if change.kind == FsChangeKind::Modified
                && change.origin_session_id == *pc_session
                && change.affected_paths == vec![String::from("photos/camera.jpg")]
                && change.parent_directories == vec![String::from("photos")]
    )));

    let _ = run_cli_json_ok_async(remote_cli_args(
        "image-rotate",
        server_url,
        token,
        fingerprint,
        Some(sid),
        &["--path", "photos/camera.jpg", "--direction", "left"],
    ))
    .await?;

    let restored_preview = run_cli_json_ok_async(remote_cli_args(
        "image-preview",
        server_url,
        token,
        fingerprint,
        Some(sid),
        &[
            "--path",
            "photos/camera.jpg",
            "--max-width",
            "32",
            "--max-height",
            "32",
        ],
    ))
    .await?;
    let CoreEvent::ImagePreviewLoaded { preview, .. } = serde_json::from_value(
        restored_preview
            .get("data")
            .cloned()
            .ok_or("missing data in restored remote preview")?,
    )?
    else {
        return Err("expected restored remote ImagePreviewLoaded event".into());
    };
    assert_eq!(preview.rgba_bytes, initial_rgba);

    let png_dispatch_json = serde_json::to_string(&CoreCommand::RotateImage {
        session_id: pc_session.clone(),
        path: String::from("photos/sprite.png"),
        direction: RotationDirection::Left90,
    })?;
    let png_dispatched = run_cli_json_ok_async(remote_cli_args(
        "dispatch",
        server_url,
        token,
        fingerprint,
        None,
        &["--command-json", &png_dispatch_json],
    ))
    .await?;
    let CoreEvent::ImageRotated {
        report: png_report, ..
    } = serde_json::from_value(
        png_dispatched
            .get("data")
            .cloned()
            .ok_or("missing data in remote dispatch PNG rotate")?,
    )?
    else {
        return Err("expected remote PNG ImageRotated event".into());
    };
    assert_eq!(png_report.format, ImageFormat::Png);
    assert_eq!((png_report.width, png_report.height), (16, 32));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_remote_https_image_inspect_preview_rotate_and_dispatch_match_local_contracts()
-> TestResult {
    let state_dir = TempTestDir::create("remote-image-state")?;
    let storage_dir = TempTestDir::create("remote-image-storage")?;
    fs::create_dir_all(storage_dir.path().join("photos"))?;
    fs::write(
        storage_dir.path().join("photos").join("camera.jpg"),
        encode_cli_test_jpeg(64, 32)?,
    )?;
    fs::write(
        storage_dir.path().join("photos").join("sprite.png"),
        encode_cli_test_png(32, 16)?,
    )?;
    fs::write(
        storage_dir.path().join("photos").join("notes.txt"),
        b"hello",
    )?;
    fs::write(
        storage_dir.path().join("photos").join("corrupt.png"),
        b"\x89PNG\r\n\x1a\nbroken",
    )?;

    let server = PcAccessServer::with_state_and_storage_dir(state_dir.path(), storage_dir.path())?;
    let network = NetworkIdentity::new(
        "wifi:studio",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, 20))],
    )?;
    let _ = server.enable_with_ephemeral_port(network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let fingerprint = server
        .leaf_sha256_fingerprint()
        .await
        .ok_or("missing leaf TLS fingerprint")?;
    let now = PcAccessServer::now_unix_secs();
    let issued = server
        .with_auth_mut(|auth| pair_remote_cli_session(auth, "Remote CLI Agent", now))
        .await?;
    let pc_session = issued.summary.session_id;
    let android_observer = SessionId::new("android-observer")?;
    server
        .with_runtime_mut(|rt| {
            rt.sessions_mut()
                .create_session(android_observer.clone(), ClientKind::Android)
        })
        .await?;

    let server_url = format!("https://127.0.0.1:{}", addr.port());
    let token = issued.bearer_token;
    let session_str = pc_session.as_str().to_owned();

    let initial_rgba = verify_remote_cli_inspect_and_cached_preview(
        &server_url,
        &token,
        &fingerprint,
        &session_str,
    )
    .await?;

    verify_remote_cli_rotations_and_dispatch(
        &server,
        &server_url,
        &token,
        &fingerprint,
        &pc_session,
        &android_observer,
        &initial_rgba,
    )
    .await?;

    verify_remote_cli_negative_cases(&server_url, &token, &fingerprint, &session_str).await?;
    let _ = server.disable().await;
    Ok(())
}
