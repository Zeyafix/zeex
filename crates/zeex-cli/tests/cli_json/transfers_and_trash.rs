use std::fs;

use serde_json::Value;
use zeex_core::{
    ClipboardMode, ConflictPolicy, ConflictResolution, CoreCommand, INTERNAL_TEMP_DIR_NAME,
    LOCAL_RUNTIME_STATE_FILE_NAME, SessionId, TabId,
};

use crate::support::{
    TempTestDir, TestResult, data_str, data_u64, run_cli_json_err, run_cli_json_ok,
};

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
