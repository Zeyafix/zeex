use std::fs;
use std::path::Path;
use std::sync::Arc;

use zeex_core::{
    ConflictActualState, CoreCommand, CoreEvent, DEFAULT_MAX_EDITABLE_TEXT_BYTES, LineEndingStyle,
    OpenedTextDocument, SessionId, TextDocumentSaveMode, UTF8_BOM, ZeexError,
};
use zeex_server::server::MAX_COMMANDS_BODY_BYTES;

use crate::support::{
    LiveCommandClient, TempTestDir, TestResult, post_raw_command_https, setup_live_server,
};

async fn verify_https_text_conflict_and_guards(
    client: &LiveCommandClient,
    session_id: &SessionId,
    document_id: &str,
    note_path: &Path,
) -> TestResult {
    fs::write(note_path, b"external-disk-edit\r\n")?;
    let _ = client
        .execute(&CoreCommand::UpdateTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.to_owned(),
            content: String::from("pc-resolved\n"),
        })
        .await?;
    let conflict = client
        .execute(&CoreCommand::SaveTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.to_owned(),
            mode: TextDocumentSaveMode::StrictRevision,
        })
        .await?;
    assert!(matches!(
        conflict,
        CoreEvent::TextDocumentExternalConflict {
            actual_state: ConflictActualState::Modified { .. },
            ..
        }
    ));
    assert_eq!(fs::read(note_path)?, b"external-disk-edit\r\n");

    let forced = client
        .execute(&CoreCommand::SaveTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.to_owned(),
            mode: TextDocumentSaveMode::ForceOverwrite,
        })
        .await?;
    assert!(matches!(forced, CoreEvent::TextDocumentSaved { .. }));

    let mut expected_forced = Vec::from(UTF8_BOM);
    expected_forced.extend_from_slice(b"pc-resolved\r\n");
    assert_eq!(fs::read(note_path)?, expected_forced);

    let wrong_session = SessionId::new("other-pc-client")?;
    let denied = client
        .execute_error(
            &CoreCommand::UpdateTextDocument {
                session_id: wrong_session,
                document_id: document_id.to_owned(),
                content: String::from("forbidden\n"),
            },
            403,
        )
        .await?;
    assert!(matches!(denied, ZeexError::PermissionDenied { .. }));

    let closed = client
        .execute(&CoreCommand::CloseTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.to_owned(),
        })
        .await?;
    assert!(matches!(closed, CoreEvent::TextDocumentClosed { .. }));

    let missing = client
        .execute_error(
            &CoreCommand::UndoTextDocument {
                session_id: session_id.clone(),
                document_id: document_id.to_owned(),
            },
            404,
        )
        .await?;
    assert!(matches!(missing, ZeexError::NotFound { .. }));
    Ok(())
}

async fn verify_https_text_validation_errors(
    client: &LiveCommandClient,
    session_id: &SessionId,
) -> TestResult {
    let binary_err = client
        .execute_error(
            &CoreCommand::OpenTextDocument {
                session_id: session_id.clone(),
                path: String::from("binary.txt"),
                max_editable_bytes: None,
                window_bytes: None,
            },
            422,
        )
        .await?;
    assert!(matches!(binary_err, ZeexError::BinaryTextFile { .. }));

    let invalid_window_err = client
        .execute_error(
            &CoreCommand::ReadTextWindow {
                session_id: session_id.clone(),
                path: String::from("pc-note.txt"),
                offset_bytes: 0,
                max_bytes: Some(0),
            },
            400,
        )
        .await?;
    assert!(matches!(
        invalid_window_err,
        ZeexError::InvalidTextWindow { .. }
    ));
    Ok(())
}

#[tokio::test]
async fn live_https_commands_endpoint_executes_text_edit_undo_redo_save_and_conflict_detection()
-> TestResult {
    let state_dir = TempTestDir::create("text-state")?;
    let storage_dir = TempTestDir::create("text-storage")?;
    let note_path = storage_dir.path().join("pc-note.txt");
    let mut bom_crlf = Vec::from(UTF8_BOM);
    bom_crlf.extend_from_slice("Строка 1\r\nСтрока 2\r\n".as_bytes());
    fs::write(&note_path, &bom_crlf)?;
    fs::write(
        storage_dir.path().join("binary.txt"),
        [0x89, b'P', b'N', b'G', 0x00, 0x02],
    )?;

    let (server, client) = setup_live_server(state_dir.path(), storage_dir.path()).await?;
    let session_id = client.session_id.clone();
    verify_https_text_validation_errors(&client, &session_id).await?;

    let CoreEvent::TextDocumentOpened {
        outcome:
            OpenedTextDocument::Editable {
                document_id,
                snapshot: opened,
            },
        ..
    } = client
        .execute(&CoreCommand::OpenTextDocument {
            session_id: session_id.clone(),
            path: String::from("pc-note.txt"),
            max_editable_bytes: None,
            window_bytes: None,
        })
        .await?
    else {
        return Err("expected Editable TextDocumentOpened over HTTPS".into());
    };
    assert_eq!(opened.line_ending, LineEndingStyle::Crlf);
    assert!(opened.has_utf8_bom);

    let _ = client
        .execute(&CoreCommand::UpdateTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.clone(),
            content: String::from("Строка 1\nШаг 1\n"),
        })
        .await?;
    let _ = client
        .execute(&CoreCommand::UpdateTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.clone(),
            content: String::from("Строка 1\nШаг 2\n"),
        })
        .await?;
    let CoreEvent::TextDocumentUpdated {
        snapshot: undone, ..
    } = client
        .execute(&CoreCommand::UndoTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.clone(),
        })
        .await?
    else {
        return Err("expected TextDocumentUpdated after undo".into());
    };
    assert_eq!(undone.content, "Строка 1\nШаг 1\n");

    let CoreEvent::TextDocumentUpdated {
        snapshot: redone, ..
    } = client
        .execute(&CoreCommand::RedoTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.clone(),
        })
        .await?
    else {
        return Err("expected TextDocumentUpdated after redo".into());
    };
    assert_eq!(redone.content, "Строка 1\nШаг 2\n");

    let CoreEvent::TextDocumentSaved { report, .. } = client
        .execute(&CoreCommand::SaveTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.clone(),
            mode: TextDocumentSaveMode::StrictRevision,
        })
        .await?
    else {
        return Err("expected TextDocumentSaved over HTTPS".into());
    };
    assert_eq!(report.line_ending, LineEndingStyle::Crlf);
    assert!(report.has_utf8_bom);

    let mut expected_saved = Vec::from(UTF8_BOM);
    expected_saved.extend_from_slice("Строка 1\r\nШаг 2\r\n".as_bytes());
    assert_eq!(fs::read(&note_path)?, expected_saved);

    verify_https_text_conflict_and_guards(&client, &session_id, &document_id, &note_path).await?;
    let _ = server.disable().await;
    Ok(())
}

#[tokio::test]
async fn live_https_commands_accepts_full_two_mib_text_edit_and_rejects_oversized_body()
-> TestResult {
    let state_dir = TempTestDir::create("two-mib-state")?;
    let storage_dir = TempTestDir::create("two-mib-storage")?;
    let note_path = storage_dir.path().join("large-edit.txt");
    fs::write(&note_path, b"seed\n")?;

    let (server, client) = setup_live_server(state_dir.path(), storage_dir.path()).await?;
    let session_id = client.session_id.clone();

    let CoreEvent::TextDocumentOpened {
        outcome: OpenedTextDocument::Editable { document_id, .. },
        ..
    } = client
        .execute(&CoreCommand::OpenTextDocument {
            session_id: session_id.clone(),
            path: String::from("large-edit.txt"),
            max_editable_bytes: None,
            window_bytes: None,
        })
        .await?
    else {
        return Err("expected Editable TextDocumentOpened for large-edit.txt".into());
    };

    let line = "quoted \"line\" payload 0123456789abcdef\n";
    let mut full_two_mib = String::with_capacity(DEFAULT_MAX_EDITABLE_TEXT_BYTES);
    while full_two_mib.len().saturating_add(line.len()) <= DEFAULT_MAX_EDITABLE_TEXT_BYTES {
        full_two_mib.push_str(line);
    }
    while full_two_mib.len() < DEFAULT_MAX_EDITABLE_TEXT_BYTES {
        full_two_mib.push('z');
    }
    assert_eq!(full_two_mib.len(), DEFAULT_MAX_EDITABLE_TEXT_BYTES);

    let CoreEvent::TextDocumentUpdated { snapshot, .. } = client
        .execute(&CoreCommand::UpdateTextDocument {
            session_id: session_id.clone(),
            document_id: document_id.clone(),
            content: full_two_mib.clone(),
        })
        .await?
    else {
        return Err("expected TextDocumentUpdated for full 2 MiB edit".into());
    };
    assert_eq!(snapshot.content.len(), DEFAULT_MAX_EDITABLE_TEXT_BYTES);

    let CoreEvent::TextDocumentSaved { report, .. } = client
        .execute(&CoreCommand::SaveTextDocument {
            session_id,
            document_id,
            mode: TextDocumentSaveMode::StrictRevision,
        })
        .await?
    else {
        return Err("expected TextDocumentSaved for full 2 MiB edit".into());
    };
    assert_eq!(
        report.bytes_written,
        u64::try_from(DEFAULT_MAX_EDITABLE_TEXT_BYTES)?
    );
    assert_eq!(fs::read(&note_path)?, full_two_mib.as_bytes());

    let oversized_body = vec![b'a'; MAX_COMMANDS_BODY_BYTES.saturating_add(1024)];
    let (oversized_status, _) = post_raw_command_https(
        client.addr,
        Arc::clone(&client.client_config),
        Some(&client.bearer_token),
        Some(&client.ws_binding_token),
        &oversized_body,
    )
    .await?;
    assert_eq!(oversized_status, 413);

    let _ = server.disable().await;
    Ok(())
}
