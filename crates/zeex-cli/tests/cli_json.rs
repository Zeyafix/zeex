#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use http::header::{
    AUTHORIZATION, CONNECTION, HOST, ORIGIN, SEC_WEBSOCKET_KEY, SEC_WEBSOCKET_VERSION, UPGRADE,
};
use http::{HeaderValue, Method, Request};
use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder, SamplingFactor};
use png::{BitDepth, ColorType as PngColorType, Compression, Encoder as PngEncoder};
use rustls::version::TLS13;
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::{CertificateDer, ServerName};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use zeex_core::{
    ClientKind, ClipboardMode, ConflictPolicy, ConflictResolution, ContractVersion, CoreCommand,
    CoreEvent, CoreRuntime, DEFAULT_MAX_EDITABLE_TEXT_BYTES, FsChangeKind, INTERNAL_TEMP_DIR_NAME,
    ImageFormat, JpegRotationMode, LOCAL_RUNTIME_STATE_FILE_NAME, MAX_EDITABLE_TEXT_BYTES_LIMIT,
    MAX_RUNTIME_STATE_BYTES, MAX_TEXT_WINDOW_BYTES, PreviewRequest, RotationDirection,
    SessionEvent, SessionId, TabId, TransportSecurityMode, UTF8_BOM,
};
use zeex_protocol::PairingChallengeKind;
use zeex_server::auth::{IssuedPcSession, PairingClaimOutcome, PcAuthManager, QrPairingPayload};
use zeex_server::server::{PcAccessServer, WsServerMessage};
use zeex_server::transport::{NetworkIdentity, default_crypto_provider};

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
    if cfg!(target_os = "android") {
        return Ok(std::env::current_dir()?);
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("failed to resolve workspace root")?;
    Ok(root.to_path_buf())
}

fn cli_binary() -> &'static str {
    if cfg!(target_os = "android") {
        "./zeex-cli"
    } else {
        env!("CARGO_BIN_EXE_zeex-cli")
    }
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
    let manifest = schemas
        .get("protocol-manifest.json")
        .ok_or("missing protocol manifest")?;
    assert_eq!(
        manifest
            .pointer("/webSocketEvents/version")
            .and_then(Value::as_str),
        Some("1")
    );
    for name in manifest
        .get("schemas")
        .and_then(Value::as_array)
        .ok_or("missing protocol schema list")?
    {
        assert!(schemas.contains_key(name.as_str().ok_or("invalid schema name")?));
    }
    assert!(schemas.contains_key("session-update.schema.json"));
    assert!(schemas.contains_key("file-upload.schema.json"));
    assert!(schemas.contains_key("folder-upload-entry.schema.json"));
    assert!(schemas.contains_key("file-upload-response.schema.json"));
    assert_eq!(
        manifest
            .pointer("/folderUpload/path")
            .and_then(Value::as_str),
        Some("/api/upload/folder")
    );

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
fn session_dispatch_keeps_selection_and_tabs_across_cli_processes() -> TestResult {
    let temp = TempTestDir::create("session-dispatch")?;
    let root = temp.path().to_string_lossy();
    fs::create_dir(temp.path().join("notes"))?;
    fs::write(temp.path().join("notes/draft.txt"), b"draft")?;
    let dispatch = |command: &str| {
        run_cli_json_ok(&[
            "--json",
            "dispatch",
            "--root",
            &root,
            "--command-json",
            command,
        ])
    };
    let opened = dispatch(r#"{"type":"open_tab","sessionId":"agent","path":"notes"}"#)?;
    let tab = data_str(&opened, "tabId").ok_or("missing tab")?;
    dispatch(
        r#"{"type":"session","sessionId":"agent","action":{"type":"select_only","path":"notes/draft.txt"}}"#,
    )?;
    let resumed =
        dispatch(r#"{"type":"session","sessionId":"agent","action":{"type":"get_snapshot"}}"#)?;
    assert_eq!(
        resumed
            .pointer("/data/snapshot/activeTabId")
            .and_then(Value::as_str),
        Some(tab)
    );
    assert_eq!(
        resumed
            .pointer("/data/snapshot/clientKind")
            .and_then(Value::as_str),
        Some("cli")
    );
    assert_eq!(
        resumed.pointer("/data/snapshot/tabs/1/selection/selectedPaths"),
        Some(&serde_json::json!(["notes/draft.txt"]))
    );
    let back = dispatch(r#"{"type":"session","sessionId":"agent","action":{"type":"back"}}"#)?;
    assert_eq!(
        back.pointer("/data/outcome/status").and_then(Value::as_str),
        Some("selection_cleared")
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
    let temp_entry = root_entries
        .iter()
        .find(|entry| entry.get("name").and_then(Value::as_str) == Some(INTERNAL_TEMP_DIR_NAME))
        .ok_or("expected .zeex-temp to be visible in root listing")?;
    assert_eq!(temp_entry.get("hidden"), Some(&Value::Bool(true)));
    assert_eq!(temp_entry.get("readonly"), Some(&Value::Bool(true)));
    assert_eq!(
        temp_entry.get("protection").and_then(Value::as_str),
        Some("internal_read_only")
    );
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
    let cert_bytes = [0x42_u8; 32];
    let cert_hex = "42".repeat(32);
    let challenge = auth.create_pairing_challenge(
        "127.0.0.1",
        PairingChallengeKind::Qr,
        label,
        TransportSecurityMode::Tls,
        None,
        Some(cert_bytes),
        now_unix_secs,
    )?;
    let nonce = challenge
        .verification_nonce
        .as_deref()
        .ok_or("missing qr nonce")?;
    auth.approve_pairing_challenge(
        &challenge.challenge_id,
        Some(nonce),
        Some(&cert_hex),
        None,
        Some(cert_bytes),
        now_unix_secs,
    )?;
    match auth.claim_pairing_challenge(
        "127.0.0.1",
        &challenge.challenge_id,
        &challenge.claim_secret,
        now_unix_secs,
    )? {
        PairingClaimOutcome::Approved(issued) => Ok(issued),
        other => Err(format!("expected approved QR claim, got {other:?}").into()),
    }
}

async fn bind_test_wss_session(
    addr: SocketAddr,
    ca_cert_der: CertificateDer<'static>,
    bearer_token: &str,
) -> Result<(WebSocketStream<TlsStream<TcpStream>>, String), Box<dyn Error>> {
    let mut roots = RootCertStore::empty();
    roots.add(ca_cert_der)?;
    let tls_config = Arc::new(
        ClientConfig::builder_with_provider(default_crypto_provider())
            .with_protocol_versions(&[&TLS13])?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let tcp = TcpStream::connect(addr).await?;
    let server_name = ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into());
    let tls = TlsConnector::from(tls_config)
        .connect(server_name, tcp)
        .await?;
    let host_header = format!("127.0.0.1:{}", addr.port());
    let ws_request = Request::builder()
        .method(Method::GET)
        .uri(format!("wss://{host_header}/api/ws"))
        .header(HOST, HeaderValue::from_str(&host_header)?)
        .header(
            ORIGIN,
            HeaderValue::from_str(&format!("https://{host_header}"))?,
        )
        .header(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {bearer_token}"))?,
        )
        .header(CONNECTION, HeaderValue::from_static("Upgrade"))
        .header(UPGRADE, HeaderValue::from_static("websocket"))
        .header(SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13"))
        .header(SEC_WEBSOCKET_KEY, HeaderValue::from_str(&generate_key())?)
        .body(())?;
    let (mut ws_stream, _) = tokio_tungstenite::client_async(ws_request, tls).await?;
    let Some(Ok(WsMessage::Text(text))) =
        tokio::time::timeout(Duration::from_secs(5), ws_stream.next()).await?
    else {
        return Err("expected initial session_bound text frame".into());
    };
    let WsServerMessage::SessionBound {
        ws_binding_token, ..
    } = serde_json::from_str::<WsServerMessage>(&text)?
    else {
        return Err(format!("unexpected WS frame: {text}").into());
    };
    Ok((ws_stream, ws_binding_token))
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

struct RemoteSessionParams<'a> {
    server_url: &'a str,
    token: &'a str,
    fingerprint: &'a str,
    ws_binding: Option<&'a str>,
}

fn remote_cli_args(
    subcommand: &str,
    params: &RemoteSessionParams<'_>,
    session_id: Option<&str>,
    extra: &[&str],
) -> Vec<String> {
    let mut args = vec![
        String::from("--json"),
        subcommand.to_owned(),
        String::from("--server-url"),
        params.server_url.to_owned(),
        String::from("--token"),
        params.token.to_owned(),
        String::from("--tls-fingerprint"),
        params.fingerprint.to_owned(),
    ];
    if let Some(binding) = params.ws_binding {
        args.push(String::from("--ws-binding-token"));
        args.push(binding.to_owned());
    }
    if let Some(sid) = session_id {
        args.push(String::from("--session-id"));
        args.push(sid.to_owned());
    }
    for item in extra {
        args.push((*item).to_owned());
    }
    args
}

fn verify_credentials_on_stdin(params: &RemoteSessionParams<'_>) -> TestResult {
    use std::io::Write;
    use std::process::Stdio;
    let credentials = serde_json::json!({
        "bearerToken": params.token,
        "wsBindingToken": params.ws_binding,
    });
    for (line, success) in [
        (credentials.to_string(), true),
        (format!("{credentials} trailing"), false),
    ] {
        let mut child = Command::new(cli_binary())
            .args([
                "--json",
                "image-inspect",
                "--server-url",
                params.server_url,
                "--tls-fingerprint",
                params.fingerprint,
                "--token-stdin",
                "--path",
                "photos/camera.jpg",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        writeln!(child.stdin.take().ok_or("no stdin")?, "{line}")?;
        let out = child.wait_with_output()?;
        for stream in [&out.stdout, &out.stderr] {
            let text = std::str::from_utf8(stream)?;
            assert!(!text.contains(params.token));
            assert!(!text.contains(params.ws_binding.ok_or("no binding")?));
        }
        if success {
            assert!(out.status.success() && out.stderr.is_empty());
            assert_eq!(
                data_str(&serde_json::from_slice(&out.stdout)?, "type"),
                Some("image_inspected")
            );
        } else {
            assert_eq!(out.status.code(), Some(1));
            assert_eq!(out.stdout, b"");
            assert_eq!(
                data_str(&serde_json::from_slice(&out.stderr)?, "code"),
                Some("invalid_credentials")
            );
        }
    }
    Ok(())
}

async fn verify_remote_cli_negative_cases(
    params: &RemoteSessionParams<'_>,
    session_id: &str,
) -> TestResult {
    let wrong_fp = "00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00";
    let bad_fp_params = RemoteSessionParams {
        fingerprint: wrong_fp,
        ..*params
    };
    let bad_fp_err = run_cli_json_err_async(remote_cli_args(
        "image-inspect",
        &bad_fp_params,
        Some(session_id),
        &["--path", "photos/camera.jpg"],
    ))
    .await?;
    assert_eq!(
        data_str(&bad_fp_err, "code"),
        Some("tls_verification_failed")
    );

    let missing_fp_err = run_cli_json_err_async(vec![
        String::from("--json"),
        String::from("image-inspect"),
        String::from("--server-url"),
        params.server_url.to_owned(),
        String::from("--token"),
        params.token.to_owned(),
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

    let forged_binding_params = RemoteSessionParams {
        ws_binding: Some("zx_wsb_forged_cli_token"),
        ..*params
    };
    let forged_binding_err = run_cli_json_err_async(remote_cli_args(
        "image-inspect",
        &forged_binding_params,
        Some(session_id),
        &["--path", "photos/camera.jpg"],
    ))
    .await?;
    assert_eq!(
        data_str(&forged_binding_err, "code"),
        Some("invalid_ws_binding")
    );

    let mismatch_err = run_cli_json_err_async(remote_cli_args(
        "image-rotate",
        params,
        Some("android-observer"),
        &["--path", "photos/camera.jpg", "--direction", "right"],
    ))
    .await?;
    assert_eq!(data_str(&mismatch_err, "code"), Some("permission_denied"));

    let unsupported_err = run_cli_json_err_async(remote_cli_args(
        "image-inspect",
        params,
        Some(session_id),
        &["--path", "photos/notes.txt"],
    ))
    .await?;
    assert_eq!(
        data_str(&unsupported_err, "code"),
        Some("unsupported_image_format")
    );

    let corrupt_err = run_cli_json_err_async(remote_cli_args(
        "image-preview",
        params,
        Some(session_id),
        &["--path", "photos/corrupt.png"],
    ))
    .await?;
    assert_eq!(data_str(&corrupt_err, "code"), Some("invalid_image_data"));
    Ok(())
}

async fn verify_remote_cli_inspect_and_cached_preview(
    params: &RemoteSessionParams<'_>,
    session_id: &str,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let inspected = run_cli_json_ok_async(remote_cli_args(
        "image-inspect",
        params,
        Some(session_id),
        &["--path", "photos/camera.jpg"],
    ))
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

    let preview_first = run_cli_json_ok_async(remote_cli_args(
        "image-preview",
        params,
        None,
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

    let preview_cached = run_cli_json_ok_async(remote_cli_args(
        "image-preview",
        params,
        Some(session_id),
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

async fn verify_remote_cli_rotations_and_dispatch(
    server: &PcAccessServer,
    params: &RemoteSessionParams<'_>,
    pc_session: &SessionId,
    android_observer: &SessionId,
    initial_rgba: &[u8],
) -> TestResult {
    let sid = pc_session.as_str();
    let rotated_right = run_cli_json_ok_async(remote_cli_args(
        "image-rotate",
        params,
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
        params,
        Some(sid),
        &["--path", "photos/camera.jpg", "--direction", "left"],
    ))
    .await?;

    let restored_preview = run_cli_json_ok_async(remote_cli_args(
        "image-preview",
        params,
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
        params,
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

async fn verify_remote_cli_auto_ws_binding_and_teardown(
    server: &PcAccessServer,
    server_url: &str,
    fingerprint: &str,
) -> TestResult {
    let now = PcAccessServer::now_unix_secs();
    let auto_session = server
        .with_auth_mut(|auth| pair_remote_cli_session(auth, "Auto-Bind CLI", now))
        .await?;
    let auto_params = RemoteSessionParams {
        server_url,
        token: &auto_session.bearer_token,
        fingerprint,
        ws_binding: None,
    };
    let auto_preview = run_cli_json_ok_async(remote_cli_args(
        "image-preview",
        &auto_params,
        None,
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
    let CoreEvent::ImagePreviewLoaded {
        session_id: bound_session_id,
        preview,
        ..
    } = serde_json::from_value(
        auto_preview
            .get("data")
            .cloned()
            .ok_or("missing data in auto-bound image-preview response")?,
    )?
    else {
        return Err("expected ImagePreviewLoaded from auto-bound CLI".into());
    };
    assert_eq!(bound_session_id, auto_session.summary.session_id);
    assert_eq!((preview.width, preview.height), (32, 16));

    let mut cleaned_up = false;
    for _ in 0..40 {
        let alive = server
            .with_auth(|auth| auth.has_session_id(&auto_session.summary.session_id))
            .await;
        if !alive {
            cleaned_up = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(cleaned_up);

    let dispatch_session = server
        .with_auth_mut(|auth| pair_remote_cli_session(auth, "Auto-Bind Dispatch CLI", now))
        .await?;
    let dispatch_params = RemoteSessionParams {
        server_url,
        token: &dispatch_session.bearer_token,
        fingerprint,
        ws_binding: None,
    };
    let inspect_json = serde_json::to_string(&CoreCommand::InspectImage {
        session_id: dispatch_session.summary.session_id.clone(),
        path: String::from("photos/camera.jpg"),
    })?;
    let dispatched = run_cli_json_ok_async(remote_cli_args(
        "dispatch",
        &dispatch_params,
        None,
        &["--command-json", &inspect_json],
    ))
    .await?;
    assert_eq!(data_str(&dispatched, "type"), Some("image_inspected"));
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

    let (_ws_stream, ws_binding_token) =
        bind_test_wss_session(addr, server.ca_cert_der().await, &issued.bearer_token).await?;
    let server_url = format!("https://127.0.0.1:{}", addr.port());
    let session_str = pc_session.as_str().to_owned();
    let params = RemoteSessionParams {
        server_url: &server_url,
        token: &issued.bearer_token,
        fingerprint: &fingerprint,
        ws_binding: Some(&ws_binding_token),
    };

    let initial_rgba = verify_remote_cli_inspect_and_cached_preview(&params, &session_str).await?;

    verify_remote_cli_rotations_and_dispatch(
        &server,
        &params,
        &pc_session,
        &android_observer,
        &initial_rgba,
    )
    .await?;

    verify_remote_cli_negative_cases(&params, &session_str).await?;
    verify_credentials_on_stdin(&params)?;
    verify_remote_cli_auto_ws_binding_and_teardown(&server, &server_url, &fingerprint).await?;
    let _ = server.disable().await;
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

struct ScriptSessionOutput {
    status: process::ExitStatus,
    stdout: String,
    pairing_line: Value,
    trailing_stderr: String,
}

async fn approve_cli_pending_line(
    server: &PcAccessServer,
    line: &str,
) -> Result<Value, Box<dyn Error>> {
    let parsed: Value = serde_json::from_str(line)?;
    assert_eq!(data_str(&parsed, "type"), Some("pairing_pending"));
    let challenge_id = data_str(&parsed, "challengeId")
        .ok_or("missing challengeId in pairing_pending")?
        .to_owned();
    let cli_code = data_str(&parsed, "verificationCode").map(str::to_owned);
    let phone_id = SessionId::new("android-phone")?;
    let CoreEvent::PendingPcPairingsListed { requests, .. } = server
        .execute_phone_command(CoreCommand::ListPendingPcPairings {
            session_id: phone_id.clone(),
        })
        .await?
    else {
        return Err("expected pending pairings list".into());
    };
    let matching = requests
        .iter()
        .find(|item| item.challenge_id == challenge_id)
        .ok_or("pending pairing not listed on phone")?;
    assert_eq!(matching.verification_code, cli_code);
    server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: phone_id,
            challenge_id,
            verification_nonce: None,
            observed_cert_sha256: None,
            client_label: None,
        })
        .await?;
    Ok(parsed)
}

async fn run_session_script(
    server: &PcAccessServer,
    port: u16,
    pin: Option<&str>,
    commands: &[&str],
    download_root: Option<&Path>,
    upload_root: Option<&Path>,
) -> Result<ScriptSessionOutput, Box<dyn Error>> {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::Stdio;
    let mut command = Command::new(cli_binary());
    command
        .args([
            "--json",
            "session",
            "--server-url",
            &format!("https://127.0.0.1:{port}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(expected_pin) = pin {
        command.args(["--tls-fingerprint", expected_pin]);
    }
    if let Some(root) = download_root {
        command.arg("--events").arg("--download-root").arg(root);
    }
    if let Some(root) = upload_root {
        command.arg("--upload-root").arg(root);
    }
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().ok_or("stdin missing")?;
    let mut stdout_pipe = child.stdout.take().ok_or("stdout missing")?;
    let stderr_pipe = child.stderr.take().ok_or("stderr missing")?;
    let stdout_handle = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = stdout_pipe.read_to_string(&mut buf);
        buf
    });
    let (err_tx, mut err_rx) = tokio::sync::mpsc::channel(4);
    let stderr_handle = std::thread::spawn(move || {
        for line in BufReader::new(stderr_pipe).lines() {
            if err_tx.blocking_send(line).is_err() {
                break;
            }
        }
    });
    let first_err = tokio::time::timeout(Duration::from_secs(10), err_rx.recv())
        .await?
        .ok_or("missing pairing_pending line on stderr")??;
    let pairing_line = approve_cli_pending_line(server, &first_err).await?;
    writeln!(stdin, "{}", commands.join("\n"))?;
    drop(stdin);
    let mut trailing_lines = Vec::new();
    while let Some(line) = tokio::time::timeout(Duration::from_secs(10), err_rx.recv()).await? {
        trailing_lines.push(line?);
    }
    let status = child.wait()?;
    let stdout = stdout_handle
        .join()
        .map_err(|_| "stdout reader thread panicked")?;
    let _ = stderr_handle.join();
    Ok(ScriptSessionOutput {
        status,
        stdout,
        pairing_line,
        trailing_stderr: trailing_lines.join("\n"),
    })
}

fn verify_session_output(
    output: &ScriptSessionOutput,
    commands: usize,
    expected_error: Option<&str>,
) -> TestResult {
    let pairing_text = output.pairing_line.to_string();
    for stream in [&output.stdout, &output.trailing_stderr, &pairing_text] {
        assert!(!stream.contains("bearerToken"));
        assert!(!stream.contains("wsBindingToken"));
    }
    if let Some(error) = expected_error {
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, "");
        assert_eq!(
            data_str(&serde_json::from_str(&output.trailing_stderr)?, "code"),
            Some(error)
        );
    } else {
        assert!(output.status.success(), "{}", output.trailing_stderr);
        assert_eq!(output.trailing_stderr, "");
        let results = output
            .stdout
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(results.len(), commands);
        let first = results.first().ok_or("no events")?;
        let last = results.last().ok_or("no snapshot")?;
        let id = first.pointer("/data/sessionId").ok_or("no session")?;
        assert_eq!(last.pointer("/data/snapshot/sessionId"), Some(id));
        assert_eq!(last.pointer("/data/snapshot/clipboard"), Some(&Value::Null));
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_pairs_once_streams_json_lines_and_disconnects_on_eof_or_error() -> TestResult {
    let state = TempTestDir::create("script-state")?;
    let storage = TempTestDir::create("script-files")?;
    fs::create_dir(storage.path().join("docs"))?;
    fs::write(storage.path().join("docs/a.txt"), b"a")?;
    let server = PcAccessServer::with_state_and_storage_dir(state.path(), storage.path())?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:script",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, 15))],
        )?)
        .await?;
    let port = server.local_addr().await.ok_or("no listener")?.port();
    let pin = server
        .leaf_sha256_fingerprint()
        .await
        .ok_or("no fingerprint")?;
    let policy = serde_json::json!({"type":"update_pc_access_transport","settings":zeex_core::PcAccessTransportSettings::secure_default()}).to_string();
    for (commands, expected_error) in [
        (
            vec![
                r#"{"type":"open_tab","path":"docs"}"#,
                r#"{"type":"session","action":{"type":"select_only","path":"docs/a.txt"}}"#,
                r#"{"type":"session","action":{"type":"copy_selected"}}"#,
                r#"{"type":"session","action":{"type":"switch_previous_tab"}}"#,
                r#"{"type":"paste_clipboard","destinationDir":""}"#,
                r#"{"type":"clear_clipboard"}"#,
                r#"{"type":"session","action":{"type":"get_snapshot"}}"#,
            ],
            None,
        ),
        (
            vec![r#"{"type":"list_pending_pc_pairings"}"#],
            Some("permission_denied"),
        ),
        (vec![policy.as_str()], Some("permission_denied")),
        (
            vec![r#"{"type":"reset_pc_access_transport"}"#],
            Some("permission_denied"),
        ),
        (
            vec![r#"{"type":"list_pc_sessions"}"#],
            Some("permission_denied"),
        ),
        (
            vec![r#"{"type":"approve_pc_pairing","challengeId":"id"}"#],
            Some("permission_denied"),
        ),
        (
            vec![r#"{"type":"reject_pc_pairing","challengeId":"id"}"#],
            Some("permission_denied"),
        ),
        (
            vec![r#"{"type":"revoke_pc_session","targetSessionId":"other"}"#],
            Some("permission_denied"),
        ),
        (
            vec![r#"{"type":"disconnect","sessionId":"other"}"#],
            Some("invalid_command"),
        ),
        (
            vec![r#"{"type":"revoke_all_pc_sessions"}"#],
            Some("permission_denied"),
        ),
        (vec!["not-json"], Some("invalid_command")),
    ] {
        let output = run_session_script(&server, port, Some(&pin), &commands, None, None).await?;
        verify_session_output(&output, commands.len(), expected_error)?;
        assert_eq!(fs::read(storage.path().join("a.txt"))?, b"a");
        tokio::time::timeout(Duration::from_secs(3), async {
            while server
                .with_auth(|auth| !auth.session_ids().is_empty())
                .await
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
    }
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_discover_and_qr_json_session_pair_with_cert_binding_and_reject_mitm() -> TestResult {
    let discover = run_cli_json_ok(&["--json", "discover", "--timeout-ms", "100"])?;
    assert!(discover.get("data").is_some_and(Value::is_array));

    let state = TempTestDir::create("cli-qr-state")?;
    let storage = TempTestDir::create("cli-qr-files")?;
    let server = PcAccessServer::with_state_and_storage_dir(state.path(), storage.path())?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:cli-qr",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, 25))],
        )?)
        .await?;
    let port = server.local_addr().await.ok_or("no listener")?.port();
    let url = format!("https://127.0.0.1:{port}");
    let phone_id = SessionId::new("android-phone")?;

    for tamper in [true, false] {
        use std::io::{BufRead, BufReader, Write};
        use std::process::Stdio;
        let mut child = Command::new(cli_binary())
            .args(["--json", "session", "--qr", "--server-url", &url])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().ok_or("missing stdin")?;
        let stderr_pipe = child.stderr.take().ok_or("missing stderr")?;
        let (err_tx, mut err_rx) = tokio::sync::mpsc::channel(4);
        let stderr_handle = std::thread::spawn(move || {
            for line in BufReader::new(stderr_pipe).lines() {
                if err_tx.blocking_send(line).is_err() {
                    break;
                }
            }
        });
        let first_err = tokio::time::timeout(Duration::from_secs(10), err_rx.recv())
            .await?
            .ok_or("missing qr pairing_pending")??;
        let pending: Value = serde_json::from_str(&first_err)?;
        assert_eq!(data_str(&pending, "type"), Some("pairing_pending"));
        assert_eq!(data_str(&pending, "method"), Some("qr"));
        let raw_qr = data_str(&pending, "qrPayload").ok_or("missing qrPayload")?;
        let parsed = QrPairingPayload::parse(raw_qr)?;
        assert!(parsed.cert_sha256.is_some());

        let observed = if tamper {
            Some("00".repeat(32))
        } else {
            parsed.cert_sha256
        };
        let decision = server
            .execute_phone_command(CoreCommand::ApprovePcPairing {
                session_id: phone_id.clone(),
                challenge_id: parsed.challenge_id,
                verification_nonce: Some(parsed.verification_nonce),
                observed_cert_sha256: observed,
                client_label: None,
            })
            .await;
        if tamper {
            assert!(decision.is_err());
            drop(stdin);
            let output = child.wait_with_output()?;
            let _ = stderr_handle.join();
            assert!(!output.status.success());
        } else {
            decision?;
            writeln!(
                stdin,
                r#"{{"type":"session","action":{{"type":"get_snapshot"}}}}"#
            )?;
            drop(stdin);
            let output = child.wait_with_output()?;
            let _ = stderr_handle.join();
            assert!(output.status.success());
            let stdout = String::from_utf8(output.stdout)?;
            let reply: Value = serde_json::from_str(stdout.trim())?;
            assert_eq!(data_str(&reply, "type"), Some("session_state"));
        }
    }
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scripted_downloads_cancel_retry_and_continue_without_leaking_tokens() -> TestResult {
    let state = TempTestDir::create("download-state")?;
    let storage = TempTestDir::create("download-files")?;
    let local = TempTestDir::create("download-client")?;
    fs::write(storage.path().join("file"), b"0123456789")?;
    let server = PcAccessServer::with_state_and_storage_dir(state.path(), storage.path())?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:download",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, 15))],
        )?)
        .await?;
    let port = server.local_addr().await.ok_or("no listener")?.port();
    let commands = [
        r#"{"type":"download_file","path":"file","destination":"discard"}"#,
        r#"{"type":"cancel_download"}"#,
        r#"{"type":"download_file","path":"file","destination":"saved","offset":3}"#,
        r#"{"type":"download_folder","path":"","destination":"all.zip"}"#,
        r#"{"type":"session","action":{"type":"get_snapshot"}}"#,
    ];
    let output =
        run_session_script(&server, port, None, &commands, Some(local.path()), None).await?;
    assert!(output.status.success(), "{}", output.trailing_stderr);
    assert_eq!(output.trailing_stderr, "");
    assert!(!output.stdout.contains("zx_dl_"));
    assert!(!output.stdout.contains("bearerToken"));
    let results = output
        .stdout
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let kinds = results
        .iter()
        .filter_map(|v| data_str(v, "type"))
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            "download_cancelled",
            "download_progress",
            "file_downloaded",
            "download_progress",
            "folder_downloaded",
            "session_state"
        ]
    );
    assert_eq!(
        results
            .get(2)
            .and_then(|v| v.pointer("/data/progress/receivedBytes"))
            .and_then(Value::as_u64),
        Some(7)
    );
    assert_eq!(fs::read(local.path().join("saved"))?, b"3456789");
    assert!(fs::read(local.path().join("all.zip"))?.starts_with(b"PK\x03\x04"));
    assert!(!local.path().join("discard").exists());
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scripted_uploads_require_read_access_and_round_trip_in_one_session() -> TestResult {
    let state = TempTestDir::create("upload-state")?;
    let storage = TempTestDir::create("upload-phone")?;
    let local = TempTestDir::create("upload-pc")?;
    fs::write(storage.path().join("file"), b"original")?;
    fs::write(local.path().join("source"), b"from PC")?;
    let server = PcAccessServer::with_state_and_storage_dir(state.path(), storage.path())?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:upload",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, 15))],
        )?)
        .await?;
    let port = server.local_addr().await.ok_or("no listener")?.port();
    let commands = [
        r#"{"type":"upload_file","path":"source","destination":"discard"}"#,
        r#"{"type":"cancel_upload"}"#,
        r#"{"type":"upload_file","path":"source","destination":"file","onConflict":"rename"}"#,
        r#"{"type":"download_file","path":"file (1)","destination":"copy"}"#,
    ];
    let root = Some(local.path());
    let denied = run_session_script(&server, port, None, &commands, root, None).await?;
    assert_eq!(denied.status.code(), Some(1));
    assert_eq!(
        data_str(&serde_json::from_str(&denied.trailing_stderr)?, "code"),
        Some("missing_upload_root")
    );
    let output = run_session_script(&server, port, None, &commands, root, root).await?;
    assert!(output.status.success(), "{}", output.trailing_stderr);
    assert_eq!(output.trailing_stderr, "");
    let results = output
        .stdout
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let kinds = results
        .iter()
        .filter_map(|v| data_str(v, "type"))
        .filter(|kind| *kind != "session_update")
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            "upload_cancelled",
            "upload_progress",
            "upload_finished",
            "download_progress",
            "file_downloaded"
        ]
    );
    assert!(
        results
            .iter()
            .any(|v| v.pointer("/data/outcome/path").and_then(Value::as_str) == Some("file (1)"))
    );
    assert_eq!(fs::read(local.path().join("copy"))?, b"from PC");
    assert_eq!(fs::read(storage.path().join("file"))?, b"original");
    assert!(!storage.path().join("discard").exists());
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scripted_folder_and_batch_uploads_handle_conflicts_and_cancel() -> TestResult {
    let state = TempTestDir::create("folder-upload-state")?;
    let storage = TempTestDir::create("folder-upload-phone")?;
    let local = TempTestDir::create("folder-upload-pc")?;
    fs::create_dir_all(storage.path().join("docs/sub"))?;
    fs::write(storage.path().join("docs/a.txt"), b"phone-a")?;
    fs::write(storage.path().join("docs/sub/old.txt"), b"phone-sub")?;
    fs::create_dir_all(local.path().join("pack/empty"))?;
    fs::write(local.path().join("pack/note.txt"), b"pc-pack")?;
    fs::write(local.path().join("a.txt"), b"pc-a")?;
    fs::create_dir_all(local.path().join("sub"))?;
    fs::write(local.path().join("sub/new.txt"), b"pc-sub")?;
    let server = PcAccessServer::with_state_and_storage_dir(state.path(), storage.path())?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:folder-upload",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, 17))],
        )?)
        .await?;
    let port = server.local_addr().await.ok_or("no listener")?.port();
    let commands = [
        r#"{"type":"upload_folder","path":"pack","destination":"discard"}"#,
        r#"{"type":"cancel_upload"}"#,
        r#"{"type":"upload_folder","path":"pack","destination":"docs/sub","onConflict":"overwrite"}"#,
        r#"{"type":"upload_entries","sources":["a.txt","sub"],"destinationDir":"docs","conflictResolution":{"policy":"rename","applyToAll":true}}"#,
        r#"{"type":"upload_entries","sources":["a.txt","sub"],"destinationDir":"docs"}"#,
        r#"{"type":"download_folder","path":"docs","destination":"docs.zip"}"#,
    ];
    let root = Some(local.path());
    let output = run_session_script(&server, port, None, &commands, root, root).await?;
    assert!(output.status.success(), "{}", output.trailing_stderr);
    assert_eq!(output.trailing_stderr, "");
    assert!(!output.stdout.contains("bearerToken") && !output.stdout.contains("zx_dl_"));
    let results = output
        .stdout
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let finished: Vec<&Value> = results
        .iter()
        .filter(|v| {
            matches!(
                data_str(v, "type"),
                Some(
                    "upload_cancelled"
                        | "upload_finished"
                        | "uploads_finished"
                        | "folder_downloaded"
                )
            )
        })
        .collect();
    let kinds: Vec<_> = finished
        .iter()
        .filter_map(|v| data_str(v, "type"))
        .collect();
    assert_eq!(
        kinds,
        [
            "upload_cancelled",
            "upload_finished",
            "uploads_finished",
            "uploads_finished",
            "folder_downloaded"
        ]
    );
    let ptr = |i: usize, p: &str| {
        finished
            .get(i)
            .and_then(|v| v.pointer(p))
            .and_then(Value::as_str)
    };
    assert!(ptr(1, "/data/outcome/overwrittenTrashItemId").is_some());
    assert_eq!(ptr(2, "/data/outcome/appliedToAllPolicy"), Some("rename"));
    assert_eq!(ptr(3, "/data/outcome/status"), Some("conflict_required"));
    assert_eq!(
        fs::read(storage.path().join("docs/sub/note.txt"))?,
        b"pc-pack"
    );
    assert!(storage.path().join("docs/sub/empty").is_dir());
    assert_eq!(fs::read(storage.path().join("docs/a (1).txt"))?, b"pc-a");
    assert_eq!(
        fs::read(storage.path().join("docs/sub (1)/new.txt"))?,
        b"pc-sub"
    );
    assert!(!storage.path().join("discard").exists());
    assert!(fs::read(local.path().join("docs.zip"))?.starts_with(b"PK\x03\x04"));
    server.disable().await;
    Ok(())
}

#[test]
fn json_cli_rejects_bad_arguments_and_commands_without_echoing_input() -> TestResult {
    for (args, code, status) in [
        (
            vec!["session", "--bad-argument", "sensitive-value"],
            "invalid_arguments",
            2,
        ),
        (
            vec!["dispatch", "--command-json", "sensitive-value"],
            "invalid_command",
            1,
        ),
        (vec!["schema", "--name", "missing"], "unknown_schema", 1),
    ] {
        let output = Command::new(cli_binary())
            .arg("--json")
            .args(args)
            .output()?;
        assert_eq!(output.status.code(), Some(status));
        assert_eq!(output.stdout, b"");
        let error: Value = serde_json::from_slice(&output.stderr)?;
        assert_eq!(data_str(&error, "code"), Some(code));
        assert!(!error.to_string().contains("sensitive-value"));
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_events_are_distinct_json_lines_while_stdin_is_idle() -> TestResult {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;
    let state = TempTestDir::create("stream-state")?;
    let storage = TempTestDir::create("stream-files")?;
    let server = PcAccessServer::with_state_and_storage_dir(state.path(), storage.path())?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:events",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, 16))],
        )?)
        .await?;
    let port = server.local_addr().await.ok_or("missing listener")?.port();
    let mut child = Command::new(cli_binary())
        .args([
            "--json",
            "session",
            "--events",
            "--server-url",
            &format!("https://127.0.0.1:{port}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().ok_or("missing stdin")?;
    let output = child.stdout.take().ok_or("missing stdout")?;
    let stderr_pipe = child.stderr.take().ok_or("missing stderr")?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            if tx.blocking_send(line).is_err() {
                break;
            }
        }
    });
    let (err_tx, mut err_rx) = tokio::sync::mpsc::channel(4);
    let err_reader = std::thread::spawn(move || {
        for line in BufReader::new(stderr_pipe).lines() {
            if err_tx.blocking_send(line).is_err() {
                break;
            }
        }
    });
    let pending_line = tokio::time::timeout(Duration::from_secs(10), err_rx.recv())
        .await?
        .ok_or("missing pairing_pending")??;
    let _ = approve_cli_pending_line(&server, &pending_line).await?;
    let snapshot = r#"{"type":"session","action":{"type":"get_snapshot"}}"#;
    writeln!(input, "{snapshot}")?;
    let first = tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await?
        .ok_or("missing command result")??;
    assert_eq!(
        data_str(&serde_json::from_str(&first)?, "type"),
        Some("session_state")
    );
    server
        .execute_phone_command(CoreCommand::CreateDirectory {
            session_id: SessionId::new("private-android-id")?,
            path: "shared".into(),
        })
        .await?;
    let update = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await?
        .ok_or("missing notification")??;
    assert!(!update.contains("private-android-id"));
    let payload: Value = serde_json::from_str(&update)?;
    assert_eq!(data_str(&payload, "type"), Some("session_update"));
    assert_eq!(
        payload.pointer("/data/update/type").and_then(Value::as_str),
        Some("fs_changed")
    );
    assert_eq!(
        payload
            .pointer("/data/update/affectedPaths/0")
            .and_then(Value::as_str),
        Some("shared")
    );
    drop(input);
    let result = child.wait_with_output()?;
    assert!(result.status.success());
    reader.join().map_err(|_| "reader failed")?;
    let _ = err_reader.join();
    server.disable().await;
    Ok(())
}

mod session_parity {
    use super::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, ChildStdout, Stdio};

    struct Session {
        child: Child,
        output: BufReader<ChildStdout>,
    }

    impl Session {
        fn start(args: &[&str]) -> Result<Self, Box<dyn Error>> {
            let mut child = Command::new(cli_binary())
                .args(["--json", "session"])
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            let output = BufReader::new(child.stdout.take().ok_or("missing stdout")?);
            Ok(Self { child, output })
        }

        fn send(&mut self, line: &str) -> TestResult {
            writeln!(self.child.stdin.as_mut().ok_or("missing stdin")?, "{line}")?;
            Ok(())
        }

        fn request(&mut self, command: &Value) -> Result<Value, Box<dyn Error>> {
            self.send(&command.to_string())?;
            let mut line = String::new();
            if self.output.read_line(&mut line)? == 0 {
                return Err(std::io::read_to_string(
                    self.child.stderr.take().ok_or("missing stderr")?,
                )?
                .into());
            }
            let mut event: Value = serde_json::from_str(&line)?;
            Ok(event.get_mut("data").ok_or("missing data")?.take())
        }

        fn end(mut self, code: Option<&str>) -> TestResult {
            drop(self.child.stdin.take());
            let result = self.child.wait_with_output()?;
            let stderr = String::from_utf8(result.stderr)?;
            let remaining = if let Some((first, rest)) = stderr.split_once('\n') {
                if serde_json::from_str::<Value>(first)
                    .ok()
                    .and_then(|v| data_str(&v, "type").map(str::to_owned))
                    .as_deref()
                    == Some("pairing_pending")
                {
                    rest.trim()
                } else {
                    stderr.trim()
                }
            } else if serde_json::from_str::<Value>(stderr.trim())
                .ok()
                .and_then(|v| data_str(&v, "type").map(str::to_owned))
                .as_deref()
                == Some("pairing_pending")
            {
                ""
            } else {
                stderr.trim()
            };
            if let Some(expected) = code {
                assert_eq!(result.status.code(), Some(1));
                let error: Value = serde_json::from_str(remaining)?;
                assert_eq!(data_str(&error, "code"), Some(expected));
            } else {
                assert!(result.status.success(), "{stderr}");
                assert_eq!(remaining, "");
            }
            Ok(())
        }
    }

    async fn approve_pending_on_server(server: &PcAccessServer, approve: bool) -> TestResult {
        let phone_id = SessionId::new("android-phone")?;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let CoreEvent::PendingPcPairingsListed { requests, .. } = server
                .execute_phone_command(CoreCommand::ListPendingPcPairings {
                    session_id: phone_id.clone(),
                })
                .await?
            else {
                return Err("expected pending list".into());
            };
            if let Some(first) = requests.into_iter().next() {
                if approve {
                    server
                        .execute_phone_command(CoreCommand::ApprovePcPairing {
                            session_id: phone_id,
                            challenge_id: first.challenge_id,
                            verification_nonce: None,
                            observed_cert_sha256: None,
                            client_label: None,
                        })
                        .await?;
                } else {
                    server
                        .execute_phone_command(CoreCommand::RejectPcPairing {
                            session_id: phone_id,
                            challenge_id: first.challenge_id,
                        })
                        .await?;
                }
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Err("timed out waiting for pending manual pairing".into())
    }

    fn page(tab: &Value, offset: u32, revision: &Value) -> Value {
        json!({"type":"list_directory_range","tabId":tab,"path":"docs","range":{"offset":offset,"limit":1,"revision":revision}})
    }

    fn edit_text(session: &mut Session, root: &Path) -> TestResult {
        let opened =
            session.request(&json!({"type":"open_text_document","path":"new/renamed.txt"}))?;
        let id = opened
            .pointer("/outcome/documentId")
            .ok_or("missing document")?;
        session
            .request(&json!({"type":"update_text_document","documentId":id,"content":"Правка"}))?;
        for command in ["undo_text_document", "redo_text_document"] {
            session.request(&json!({"type":command,"documentId":id}))?;
        }
        session.request(
            &json!({"type":"save_text_document","documentId":id,"mode":"strict_revision"}),
        )?;
        session.request(&json!({"type":"close_text_document","documentId":id}))?;
        let read = session.request(
            &json!({"type":"read_text_window","path":"new/renamed.txt","offsetBytes":0}),
        )?;
        assert_eq!(read.pointer("/window/content"), Some(&json!("Правка")));
        assert_eq!(fs::read_to_string(root.join("new/renamed.txt"))?, "Правка");
        Ok(())
    }

    fn navigation_and_selection(session: &mut Session, tab: &Value) -> TestResult {
        let mut action = |input: Value| -> Result<zeex_core::SessionSnapshot, Box<dyn Error>> {
            let event = session.request(&json!({"type":"session","action":input}))?;
            Ok(serde_json::from_value(
                event.get("snapshot").ok_or("missing snapshot")?.clone(),
            )?)
        };
        let all = action(json!({"type":"select_all"}))?;
        let active = all.active_tab().ok_or("no active tab")?;
        assert_eq!(
            active.selection.selected_paths,
            ["docs/a.txt", "docs/b.txt"]
        );
        assert!(
            !all.context_actions
                .selection_actions
                .contains(&zeex_core::SelectionContextAction::Rename)
        );
        let single = action(json!({"type":"toggle_selection","path":"docs/b.txt"}))?;
        assert!(
            single
                .context_actions
                .selection_actions
                .contains(&zeex_core::SelectionContextAction::Rename)
        );
        let back = action(json!({"type":"back"}))?;
        let active = back.active_tab().ok_or("no active tab")?;
        assert!(active.selection.is_empty());
        assert_eq!(active.current_path, "docs");
        let many = action(json!({"type":"select_many","paths":["docs/b.txt","docs/a.txt"]}))?;
        assert_eq!(many.active_tab().ok_or("no active tab")?.selection.len(), 2);
        let cleared = action(json!({"type":"clear_selection"}))?;
        assert_eq!(cleared, back);
        let parent = action(json!({"type":"navigate_to_breadcrumb","index":0}))?;
        assert_eq!(parent.active_tab().ok_or("no active tab")?.current_path, "");
        let docs = json!({"type":"navigate_to","path":"docs"});
        action(docs.clone())?;
        assert_eq!(action(json!({"type":"navigate_up"}))?, parent);
        action(docs)?;
        action(json!({"type":"switch_next_tab"}))?;
        let switched = action(json!({"type":"switch_tab","tabId":tab}))?;
        assert_eq!(switched, back);
        Ok(())
    }

    fn overwrite_and_restore(session: &mut Session, root: &Path) -> TestResult {
        let copy = json!({"type":"copy_entries","sources":["docs/a.txt","docs/b.txt"],"destinationDir":"backup"});
        let conflict = session.request(&copy)?;
        let resolved = session.request(&json!({
            "type":"resolve_conflict","conflictId":conflict.get("conflictId").ok_or("missing conflict")?,
            "resolution":{"policy":"overwrite","applyToAll":true}
        }))?;
        assert_eq!(
            resolved.get("appliedToAllPolicy"),
            Some(&json!("overwrite"))
        );
        assert_eq!(fs::read(root.join("backup/a.txt"))?, b"a");
        assert_eq!(fs::read(root.join("backup/b.txt"))?, b"b");
        let trash = session.request(&json!({"type":"list_trash"}))?;
        let CoreEvent::TrashListed { items, .. } = serde_json::from_value(trash)? else {
            return Err("expected replaced files".into());
        };
        assert_eq!(items.len(), 2);
        let ids: Vec<_> = items.iter().map(|item| &item.id).collect();
        session.request(&json!({"type":"restore_from_trash","itemIds":ids,"conflictResolution":{"policy":"overwrite","applyToAll":true}}))?;
        for name in ["a.txt", "b.txt"] {
            assert_eq!(fs::read(root.join("backup").join(name))?, b"old");
        }
        let trash = session.request(&json!({"type":"list_trash"}))?;
        let CoreEvent::TrashListed { items, .. } = serde_json::from_value(trash)? else {
            return Err("expected displaced copies".into());
        };
        assert_eq!(items.len(), 2);
        for item in items {
            session.request(&json!({"type":"delete_trash_item_permanently","itemId":item.id}))?;
        }
        Ok(())
    }

    fn exercise(session: &mut Session, root: &Path) -> TestResult {
        let tab = session
            .request(&json!({"type":"open_tab","path":"docs"}))?
            .get("tabId")
            .ok_or("missing tab")?
            .clone();
        navigation_and_selection(session, &tab)?;
        let first = session.request(&page(&tab, 0, &Value::Null))?;
        assert_eq!(
            first
                .pointer("/page/entries/0/name")
                .ok_or("missing entry")?,
            "a.txt"
        );
        assert_eq!(
            first
                .pointer("/page/nextOffset")
                .ok_or("missing next offset")?,
            1
        );
        let second = session.request(&page(
            &tab,
            1,
            first.pointer("/page/revision").ok_or("missing revision")?,
        ))?;
        assert_eq!(
            second
                .pointer("/page/entries/0/name")
                .ok_or("missing entry")?,
            "b.txt"
        );
        assert!(
            second
                .pointer("/page/nextOffset")
                .ok_or("missing next offset")?
                .is_null()
        );
        let action = |kind| json!({"type":"session","action":{"type":kind}});
        session.request(
            &json!({"type":"session","action":{"type":"select_only","path":"docs/a.txt"}}),
        )?;
        session.request(&action("copy_selected"))?;
        session.request(&action("switch_previous_tab"))?;
        session.request(&json!({"type":"paste_clipboard","destinationDir":""}))?;
        let conflict = session.request(&json!({"type":"paste_clipboard","destinationDir":""}))?;
        session.request(&json!({"type":"cancel_conflict","conflictId":conflict.get("conflictId").ok_or("missing conflict")?}))?;
        session.request(&json!({"type":"clear_clipboard"}))?;
        session.request(&json!({"type":"close_tab","tabId":tab}))?;
        let restored = session.request(&action("reopen_last_closed_tab"))?;
        assert_eq!(
            restored
                .pointer("/snapshot/tabs/1/currentPath")
                .ok_or("missing restored tab")?,
            "docs"
        );
        session.request(&json!({"type":"create_directory","path":"new"}))?;
        session.request(&json!({"type":"create_file","path":"new/name.txt"}))?;
        session.request(
            &json!({"type":"rename_entry","fromPath":"new/name.txt","toPath":"new/renamed.txt"}),
        )?;
        session.request(
            &json!({"type":"session","action":{"type":"select_only","path":"docs/b.txt"}}),
        )?;
        session.request(&action("cut_selected"))?;
        session.request(&json!({"type":"paste_clipboard","destinationDir":"new"}))?;
        session.request(
            &json!({"type":"move_entries","sources":["new/b.txt"],"destinationDir":"docs"}),
        )?;
        let removed = session.request(&json!({"type":"move_to_trash","paths":["a.txt"]}))?;
        assert!(!root.join("a.txt").exists());
        let trash: CoreEvent = serde_json::from_value(removed)?;
        let CoreEvent::TrashItemsMoved { items, .. } = trash else {
            return Err("expected trash items".into());
        };
        let id = &items.first().ok_or("no trash item")?.id;
        session.request(&json!({"type":"restore_from_trash","itemIds":[id]}))?;
        assert_eq!(fs::read(root.join("a.txt"))?, b"a");
        assert_eq!(fs::read(root.join("docs/b.txt"))?, b"b");
        session.request(&json!({"type":"move_to_trash","paths":["a.txt"]}))?;
        for expected in [1, 0] {
            let cleared = session.request(&json!({"type":"empty_trash"}))?;
            assert_eq!(cleared.get("removedCount"), Some(&json!(expected)));
        }
        assert_eq!(fs::read(root.join("docs/a.txt"))?, b"a");
        overwrite_and_restore(session, root)?;
        edit_text(session, root)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn offline_and_https_sessions_page_restore_and_reject_revoked_access() -> TestResult {
        let state = TempTestDir::create("parity-state")?;
        let local = TempTestDir::create("parity-local")?;
        let phone = TempTestDir::create("parity-phone")?;
        for root in [local.path(), phone.path()] {
            fs::create_dir(root.join("docs"))?;
            fs::create_dir(root.join("backup"))?;
            fs::write(root.join("backup/a.txt"), b"old")?;
            fs::write(root.join("backup/b.txt"), b"old")?;
            fs::write(root.join("docs/a.txt"), b"a")?;
            fs::write(root.join("docs/b.txt"), b"b")?;
        }
        let root = &local.path().to_string_lossy();
        let mut offline = Session::start(&["--root", root])?;
        exercise(&mut offline, local.path())?;
        let defaults = zeex_core::PcAccessTransportSettings::secure_default();
        let mut settings = defaults.clone();
        settings.port += 1;
        let updated =
            offline.request(&json!({"type":"update_pc_access_transport","settings":settings}))?;
        assert_eq!(updated.get("settings"), Some(&json!(settings)));
        let reset = offline.request(&json!({"type":"reset_pc_access_transport"}))?;
        assert_eq!(reset.get("settings"), Some(&json!(defaults)));
        let busy = run_cli_json_err(&["--json", "list-trash", "--root", root])?;
        assert_eq!(data_str(&busy, "code"), Some("local_runtime_busy"));
        offline.end(None)?;
        let server = PcAccessServer::with_state_and_storage_dir(state.path(), phone.path())?;
        server
            .enable_with_ephemeral_port(NetworkIdentity::new(
                "wifi:parity",
                vec!["192.168.8.18".parse()?],
            )?)
            .await?;
        let url = format!(
            "https://127.0.0.1:{}",
            server.local_addr().await.ok_or("no listener")?.port()
        );
        let pin = server.leaf_sha256_fingerprint().await.ok_or("no pin")?;
        let remote_args = ["--server-url", &url, "--tls-fingerprint", &pin];
        let mut remote = Session::start(&remote_args)?;
        approve_pending_on_server(&server, true).await?;
        exercise(&mut remote, phone.path())?;
        let id = server
            .with_auth(|a| a.session_ids().into_iter().next())
            .await
            .ok_or("no session")?;
        assert!(server.revoke_session(&id).await);
        for _ in 0..100 {
            if remote.child.try_wait()?.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        remote.end(Some("session_revoked"))?;
        let retry = Session::start(&remote_args)?;
        approve_pending_on_server(&server, false).await?;
        retry.end(Some("pairing_rejected"))?;
        let mut fresh = Session::start(&remote_args)?;
        approve_pending_on_server(&server, true).await?;
        let snapshot =
            fresh.request(&json!({"type":"session","action":{"type":"get_snapshot"}}))?;
        assert_ne!(
            snapshot
                .pointer("/snapshot/sessionId")
                .ok_or("missing session")?,
            id.as_str()
        );
        let disconnected = fresh.request(&json!({"type":"disconnect"}))?;
        assert_eq!(disconnected, json!({"type":"disconnected"}));
        fresh.end(None)?;
        server.disable().await;
        Ok(())
    }

    #[test]
    fn local_pages_expire_on_mutation_and_process_exit_without_losing_tabs() -> TestResult {
        let temp = TempTestDir::create("offline-pages")?;
        fs::create_dir(temp.path().join("docs"))?;
        let root = temp.path().to_string_lossy();
        let args = ["--local", &root, "--session-id", "agent"];
        let mut session = Session::start(&args)?;
        let tab = session
            .request(&json!({"type":"open_tab","path":"docs"}))?
            .get("tabId")
            .ok_or("missing tab")?
            .clone();
        let first = session.request(&page(&tab, 0, &Value::Null))?;
        let old = page(
            &tab,
            0,
            first.pointer("/page/revision").ok_or("missing revision")?,
        );
        session.request(&json!({"type":"create_file","path":"docs/new.txt"}))?;
        session.send(&old.to_string())?;
        session.end(Some("stale_directory"))?;
        let mut next = Session::start(&args)?;
        let current = next.request(&page(&tab, 0, &Value::Null))?;
        assert_eq!(
            current
                .pointer("/page/entries/0/name")
                .ok_or("missing entry")?,
            "new.txt"
        );
        let stale = page(
            &tab,
            0,
            current
                .pointer("/page/revision")
                .ok_or("missing revision")?,
        );
        next.end(None)?;
        let mut restarted = Session::start(&args)?;
        restarted.send(&stale.to_string())?;
        restarted.end(Some("stale_directory"))?;
        let mut wrong = Session::start(&args)?;
        wrong.send(r#"{"type":"create_file","sessionId":"someone","path":"forbidden"}"#)?;
        wrong.end(Some("permission_denied"))?;
        assert!(!temp.path().join("forbidden").exists());
        Ok(())
    }
}

fn strip_pairing_pending_stderr(stderr: &str) -> &str {
    if let Some((first, rest)) = stderr.split_once('\n')
        && serde_json::from_str::<Value>(first)
            .ok()
            .and_then(|v| data_str(&v, "type").map(str::to_owned))
            .as_deref()
            == Some("pairing_pending")
    {
        rest.trim()
    } else {
        stderr.trim()
    }
}

async fn mock_http_reply(
    listener: &tokio::net::TcpListener,
    path: &str,
    response: zeex_protocol::ApiEnvelope<Value>,
) -> TestResult {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let mut conn = BufReader::new(listener.accept().await?.0);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert!(conn.read_line(&mut head).await? > 0);
    }
    assert!(head.starts_with(path));
    let len: usize = head
        .to_lowercase()
        .lines()
        .find_map(|s| s.strip_prefix("content-length: ")?.parse().ok())
        .unwrap_or_default();
    conn.read_exact(&mut vec![0; len]).await?;
    let body = serde_json::to_string(&response)?;
    conn.write_all(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
    .await?;
    Ok(())
}

async fn serve_mock_heartbeat_timeout(listener: &tokio::net::TcpListener) -> TestResult {
    use futures_util::SinkExt;
    use zeex_protocol::ApiEnvelope;
    let created = serde_json::json!({
        "challengeId": "man-1234",
        "claimSecret": "test-claim-secret",
        "expiresAtUnixSecs": 4_102_444_800_u64
    });
    mock_http_reply(
        listener,
        "POST /api/auth/pairing/challenge ",
        ApiEnvelope::new(created),
    )
    .await?;
    let claimed = serde_json::json!({
        "status": "approved",
        "summary": {
            "sessionId": "test",
            "clientLabel": "cli",
            "transportMode": "http_trusted_network",
            "createdAtUnixSecs": 1,
            "lastHeartbeatUnixSecs": 1,
            "wsConnected": false
        },
        "bearerToken": "test-credential"
    });
    mock_http_reply(
        listener,
        "POST /api/auth/pairing/claim ",
        ApiEnvelope::new(claimed),
    )
    .await?;
    let mut socket = tokio_tungstenite::accept_async(listener.accept().await?.0).await?;
    let frame = WsServerMessage::SessionBound {
        session_id: SessionId::new("test")?,
        connection_id: String::from("test").into(),
        ws_binding_token: "test-binding".into(),
        heartbeat_timeout_secs: 1,
    };
    socket
        .send(WsMessage::Text(serde_json::to_string(&frame)?.into()))
        .await?;
    assert!(matches!(socket.next().await, Some(Ok(WsMessage::Close(_)))));
    Ok(())
}

#[tokio::test]
async fn session_reports_version_mismatch_and_heartbeat_loss_without_credentials() -> TestResult {
    use std::process::Stdio;
    use tokio::net::TcpListener;
    use zeex_protocol::ApiEnvelope;

    for expected in ["incompatible_contract_version", "heartbeat_timeout"] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let mut child = Command::new(cli_binary())
            .args([
                "--json",
                "session",
                "--server-url",
                &format!("http://{}", listener.local_addr()?),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let _input = child.stdin.take().ok_or("no stdin")?;
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut health = ApiEnvelope::new(Value::Null);
            if expected == "incompatible_contract_version" {
                health.contract_version.minor += 1;
            }
            mock_http_reply(&listener, "GET /api/health ", health).await?;
            if expected == "heartbeat_timeout" {
                serve_mock_heartbeat_timeout(&listener).await?;
            }
            while child.try_wait()?.is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok::<_, Box<dyn Error>>(())
        })
        .await??;
        let result = child.wait_with_output()?;
        assert_eq!(result.status.code(), Some(1));
        assert_eq!(result.stdout, b"");
        let stderr = std::str::from_utf8(&result.stderr)?;
        for secret in ["test-credential", "test-binding", "test-claim-secret"] {
            assert!(!stderr.contains(secret));
        }
        let error_json = strip_pairing_pending_stderr(stderr);
        assert_eq!(
            data_str(&serde_json::from_str(error_json)?, "code"),
            Some(expected)
        );
    }
    Ok(())
}

#[test]
fn cli_lists_and_switches_volumes_in_single_and_multi_volume_modes() -> TestResult {
    let temp = TempTestDir::create("cli-volumes")?;
    let primary = temp.path().join("primary");
    let sd = temp.path().join("sd");
    fs::create_dir_all(&primary)?;
    fs::create_dir_all(&sd)?;
    fs::write(primary.join("internal.txt"), b"internal")?;
    fs::write(sd.join("card.txt"), b"from-sd")?;
    let primary_arg = primary.to_string_lossy().into_owned();
    let volume_arg = format!("sd-card:SD Card={}", sd.display());

    let single = run_cli_json_ok(&["--json", "list-volumes", "--root", &primary_arg])?;
    assert_eq!(data_str(&single, "type"), Some("volumes_listed"));
    assert_eq!(data_str(&single, "activeVolumeId"), Some("primary"));
    let single_vols = single
        .pointer("/data/volumes")
        .and_then(Value::as_array)
        .ok_or("missing single volume list")?;
    assert_eq!(single_vols.len(), 1);

    let multi = run_cli_json_ok(&[
        "--json",
        "list-volumes",
        "--root",
        &primary_arg,
        "--volume",
        &volume_arg,
    ])?;
    assert_eq!(data_str(&multi, "activeVolumeId"), Some("primary"));
    let multi_vols = multi
        .pointer("/data/volumes")
        .and_then(Value::as_array)
        .ok_or("missing multi volume list")?;
    assert_eq!(multi_vols.len(), 2);
    assert_eq!(
        multi_vols
            .get(1)
            .and_then(|v| v.get("label"))
            .and_then(Value::as_str),
        Some("SD Card")
    );

    let switched = run_cli_json_ok(&[
        "--json",
        "switch-volume",
        "--root",
        &primary_arg,
        "--volume",
        &volume_arg,
        "--volume-id",
        "sd-card",
    ])?;
    assert_eq!(data_str(&switched, "type"), Some("session_state"));
    let active_vol = switched
        .pointer("/data/snapshot/tabs/0/volumeId")
        .and_then(Value::as_str);
    assert_eq!(active_vol, Some("sd-card"));

    let listed_sd = run_cli_json_ok(&[
        "--json",
        "list-volumes",
        "--root",
        &primary_arg,
        "--volume",
        &volume_arg,
    ])?;
    assert_eq!(data_str(&listed_sd, "activeVolumeId"), Some("sd-card"));
    Ok(())
}
