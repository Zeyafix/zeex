use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use zeex_core::{CoreCommand, CoreEvent, OpenedTextDocument, TransportSecurityMode, UTF8_BOM};
use zeex_protocol::PairingChallengeKind;
use zeex_server::auth::{IssuedPcSession, PairingClaimOutcome, PcAuthManager};
use zeex_server::server::PcAccessServer;
use zeex_server::transport::NetworkIdentity;

use super::support::{
    TempTestDir, TestResult, cli_binary, data_str, run_cli_json_err, run_cli_json_ok,
};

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

fn pair_remote_text_session(
    auth: &mut PcAuthManager,
    label: &str,
    now_unix_secs: u64,
) -> Result<IssuedPcSession, Box<dyn Error>> {
    let cert_bytes = [0x29_u8; 32];
    let cert_hex = "29".repeat(32);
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

async fn run_cli_json_async(args: Vec<String>) -> Result<Value, Box<dyn Error>> {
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

fn verify_cli_local_window_search(root_arg: &str) -> TestResult {
    let windowed = run_cli_json_ok(&[
        "--json",
        "text-search",
        "--local",
        root_arg,
        "--path",
        "notes.txt",
        "--query",
        "strasse",
        "--offset-bytes",
        "0",
        "--max-bytes",
        "128",
    ])?;
    assert_eq!(
        windowed
            .pointer("/data/result/scope/kind")
            .and_then(Value::as_str),
        Some("file_window")
    );
    assert_eq!(
        windowed
            .pointer("/data/result/matches")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(2)
    );
    Ok(())
}

#[test]
fn cli_text_search_local_supports_unsaved_document_path_and_window_bounds() -> TestResult {
    let temp = TempTestDir::create("text-search-local")?;
    let body = "Привет мир\r\nRocket 🚀 привет\r\nStraße STRASSE\r\n";
    fs::write(temp.path().join("notes.txt"), body.as_bytes())?;
    let root_arg = temp.path().to_string_lossy().into_owned();

    let path_res = run_cli_json_ok(&[
        "--json",
        "text-search",
        "--local",
        &root_arg,
        "--path",
        "notes.txt",
        "--query",
        "ПРИВЕТ",
    ])?;
    assert_eq!(data_str(&path_res, "type"), Some("text_searched"));
    let matches = path_res
        .pointer("/data/result/matches")
        .and_then(Value::as_array)
        .ok_or("missing matches array")?;
    assert_eq!(matches.len(), 2);
    assert_eq!(
        matches
            .get(1)
            .and_then(|m| m.get("utf16Start"))
            .and_then(Value::as_u64),
        Some(21)
    );

    let opened = run_cli_json_ok(&[
        "--json",
        "text-open",
        "--local",
        &root_arg,
        "--session-id",
        "search-local",
        "--path",
        "notes.txt",
    ])?;
    let document_id = opened
        .pointer("/data/outcome/documentId")
        .and_then(Value::as_str)
        .ok_or("missing documentId")?
        .to_owned();
    let _ = run_cli_json_ok(&[
        "--json",
        "text-edit",
        "--local",
        &root_arg,
        "--session-id",
        "search-local",
        "--document-id",
        &document_id,
        "--content",
        "Привет мир\nНовый ПРИВЕТ\nПривет финал\n",
    ])?;

    let doc_res = run_cli_json_ok(&[
        "--json",
        "text-search",
        "--local",
        &root_arg,
        "--session-id",
        "search-local",
        "--document-id",
        &document_id,
        "--query",
        "привет",
        "--max-matches",
        "2",
    ])?;
    assert_eq!(
        doc_res
            .pointer("/data/result/scope/kind")
            .and_then(Value::as_str),
        Some("editable_document")
    );
    assert_eq!(
        doc_res
            .pointer("/data/result/matches")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(2)
    );
    assert_eq!(
        doc_res
            .pointer("/data/result/truncated")
            .and_then(Value::as_bool),
        Some(true)
    );

    verify_cli_local_window_search(&root_arg)
}

async fn verify_cli_remote_unsaved_doc_search(
    server: &PcAccessServer,
    server_url: &str,
    fingerprint: &str,
    now: u64,
) -> TestResult {
    let doc_session = server
        .with_auth_mut(|auth| pair_remote_text_session(auth, "Remote Text Doc CLI", now))
        .await?;
    let sid = doc_session.summary.session_id.clone();
    let CoreEvent::TextDocumentOpened {
        outcome: OpenedTextDocument::Editable { document_id, .. },
        ..
    } = server
        .with_runtime_mut(|rt| {
            rt.execute(CoreCommand::OpenTextDocument {
                session_id: sid.clone(),
                path: String::from("notes.txt"),
                max_editable_bytes: None,
                window_bytes: None,
            })
        })
        .await?
    else {
        return Err("expected editable doc on server".into());
    };
    let _ = server
        .with_runtime_mut(|rt| {
            rt.execute(CoreCommand::UpdateTextDocument {
                session_id: sid,
                document_id: document_id.clone(),
                content: String::from("Unsaved ALPHA and alpha"),
            })
        })
        .await?;

    let remote_doc_res = run_cli_json_async(vec![
        String::from("--json"),
        String::from("text-search"),
        String::from("--server-url"),
        server_url.to_owned(),
        String::from("--token"),
        doc_session.bearer_token,
        String::from("--tls-fingerprint"),
        fingerprint.to_owned(),
        String::from("--document-id"),
        document_id,
        String::from("--query"),
        String::from("ALPHA"),
    ])
    .await?;
    assert_eq!(
        remote_doc_res
            .pointer("/data/result/scope/kind")
            .and_then(Value::as_str),
        Some("editable_document")
    );
    assert_eq!(
        remote_doc_res
            .pointer("/data/result/matches")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(2)
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_text_search_remote_matches_local_results_for_path_and_unsaved_document() -> TestResult
{
    let state_dir = TempTestDir::create("remote-text-search-state")?;
    let storage_dir = TempTestDir::create("remote-text-search-storage")?;
    let body = "Привет мир\r\nRocket 🚀 привет\r\nStraße STRASSE\r\n";
    fs::write(storage_dir.path().join("notes.txt"), body.as_bytes())?;

    let local_root = storage_dir.path().to_string_lossy().into_owned();
    let local_res = run_cli_json_ok(&[
        "--json",
        "text-search",
        "--local",
        &local_root,
        "--path",
        "notes.txt",
        "--query",
        "привет",
    ])?;

    let server = PcAccessServer::with_state_and_storage_dir(state_dir.path(), storage_dir.path())?;
    let network = NetworkIdentity::new(
        "wifi:text-search",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, 21))],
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
    let server_url = format!("https://127.0.0.1:{}", addr.port());
    let now = PcAccessServer::now_unix_secs();

    let path_session = server
        .with_auth_mut(|auth| pair_remote_text_session(auth, "Remote Text Path CLI", now))
        .await?;
    let remote_path_res = run_cli_json_async(vec![
        String::from("--json"),
        String::from("text-search"),
        String::from("--server-url"),
        server_url.clone(),
        String::from("--token"),
        path_session.bearer_token,
        String::from("--tls-fingerprint"),
        fingerprint.clone(),
        String::from("--path"),
        String::from("notes.txt"),
        String::from("--query"),
        String::from("привет"),
    ])
    .await?;
    assert_eq!(
        remote_path_res.pointer("/data/result"),
        local_res.pointer("/data/result")
    );

    verify_cli_remote_unsaved_doc_search(&server, &server_url, &fingerprint, now).await?;

    let _ = server.disable().await;
    Ok(())
}
