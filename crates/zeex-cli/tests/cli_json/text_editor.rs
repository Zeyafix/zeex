use std::fs;
use std::path::Path;

use serde_json::Value;
use zeex_core::{
    DEFAULT_MAX_EDITABLE_TEXT_BYTES, INTERNAL_TEMP_DIR_NAME, LOCAL_RUNTIME_STATE_FILE_NAME,
    MAX_EDITABLE_TEXT_BYTES_LIMIT, MAX_RUNTIME_STATE_BYTES, MAX_TEXT_WINDOW_BYTES, UTF8_BOM,
};

use crate::support::{TempTestDir, TestResult, data_str, run_cli_json_err, run_cli_json_ok};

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
