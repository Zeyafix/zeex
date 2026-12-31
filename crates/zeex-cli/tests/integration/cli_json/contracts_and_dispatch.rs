use std::fs;
use std::process::Command;

use serde_json::Value;
use zeex_core::{ContractVersion, CoreCommand, SessionId};

use super::support::{TempTestDir, TestResult, cli_binary, data_str, run_cli_json_ok};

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
        Some("navigated_up")
    );
    assert_eq!(
        back.pointer("/data/outcome/path").and_then(Value::as_str),
        Some("")
    );
    assert_eq!(
        back.pointer("/data/snapshot/tabs/1/currentPath")
            .and_then(Value::as_str),
        Some("")
    );
    assert_eq!(
        back.pointer("/data/snapshot/tabs/1/selection/selectedPaths"),
        Some(&serde_json::json!([]))
    );
    dispatch(
        r#"{"type":"session","sessionId":"agent","action":{"type":"select_only","path":"notes"}}"#,
    )?;
    let at_root = dispatch(r#"{"type":"session","sessionId":"agent","action":{"type":"back"}}"#)?;
    assert_eq!(
        at_root
            .pointer("/data/outcome/status")
            .and_then(Value::as_str),
        Some("at_root")
    );
    assert_eq!(
        at_root.pointer("/data/snapshot/tabs/1/selection/selectedPaths"),
        Some(&serde_json::json!(["notes"]))
    );
    let cleared =
        dispatch(r#"{"type":"session","sessionId":"agent","action":{"type":"clear_selection"}}"#)?;
    assert_eq!(
        cleared.pointer("/data/snapshot/tabs/1/selection/selectedPaths"),
        Some(&serde_json::json!([]))
    );
    Ok(())
}

#[test]
fn dispatch_json_handles_valid_and_invalid_commands() -> TestResult {
    let temp = TempTestDir::create("dispatch-json")?;
    let root = temp.path().to_string_lossy().into_owned();
    fs::create_dir(temp.path().join("Download"))?;

    let command = CoreCommand::OpenTab {
        session_id: SessionId::new("cli-agent")?,
        path: String::from("Download"),
    };
    let command_json = serde_json::to_string(&command)?;

    let missing_target = Command::new(cli_binary())
        .args(["--json", "dispatch", "--command-json", &command_json])
        .output()?;
    assert_eq!(missing_target.status.code(), Some(2));
    assert_eq!(missing_target.stdout, b"");
    let missing_payload: Value = serde_json::from_slice(&missing_target.stderr)?;
    assert_eq!(
        data_str(&missing_payload, "code"),
        Some("invalid_arguments")
    );

    let ok_output = Command::new(cli_binary())
        .args([
            "--json",
            "dispatch",
            "--root",
            &root,
            "--command-json",
            &command_json,
        ])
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
        .args([
            "--json",
            "dispatch",
            "--root",
            &root,
            "--command-json",
            invalid_command,
        ])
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
    Ok(())
}

#[test]
fn json_cli_rejects_bad_arguments_and_commands_without_echoing_input() -> TestResult {
    let temp = TempTestDir::create("bad-args")?;
    let root = temp.path().to_string_lossy().into_owned();
    for (args, code, status) in [
        (
            vec!["session", "--bad-argument", "sensitive-value"],
            "invalid_arguments",
            2,
        ),
        (
            vec![
                "dispatch",
                "--root",
                root.as_str(),
                "--command-json",
                "sensitive-value",
            ],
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
