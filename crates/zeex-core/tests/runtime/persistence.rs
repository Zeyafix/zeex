use std::error::Error;
use std::fs;
use std::path::Path;

use zeex_core::{
    ClipboardMode, ConflictPolicy, ConflictResolution, CoreCommand, CoreEvent, CoreRuntime,
    INTERNAL_TEMP_DIR_NAME, LOCAL_RUNTIME_STATE_FILE_NAME, OpenedTextDocument,
    PcAccessTransportSettings, SessionId, TextDocumentSaveMode, TransportSecurityMode, ZeexError,
};

use crate::support::{TempTestDir, TestResult, read_file, setup_src_dst, write_file};

fn seed_persisted_conflict_state(
    root: &Path,
    owner: &SessionId,
    custom_transport: &PcAccessTransportSettings,
) -> Result<(zeex_core::TabId, String), Box<dyn Error>> {
    let mut runtime = CoreRuntime::open_persisted(root)?;
    setup_src_dst(&mut runtime, owner)?;
    write_file(&runtime, "src/a.txt", b"src-a")?;
    write_file(&runtime, "src/b.txt", b"src-b")?;
    write_file(&runtime, "dst/a.txt", b"dst-a")?;
    write_file(&runtime, "dst/b.txt", b"dst-b")?;

    let CoreEvent::TabOpened { tab_id, .. } = runtime.execute(CoreCommand::OpenTab {
        session_id: owner.clone(),
        path: String::from("src"),
    })?
    else {
        return Err("expected TabOpened".into());
    };
    runtime.execute(CoreCommand::UpdatePcAccessTransport {
        session_id: owner.clone(),
        settings: custom_transport.clone(),
    })?;
    runtime.execute(CoreCommand::SetClipboard {
        session_id: owner.clone(),
        mode: ClipboardMode::Copy,
        paths: vec![String::from("src/a.txt")],
    })?;

    let CoreEvent::ConflictRequired {
        conflict_id,
        remaining_items,
        ..
    } = runtime.execute(CoreCommand::CopyEntries {
        session_id: owner.clone(),
        sources: vec![String::from("src/a.txt"), String::from("src/b.txt")],
        destination_dir: String::from("dst"),
        conflict_resolution: None,
    })?
    else {
        return Err("expected first ConflictRequired".into());
    };
    assert_eq!(conflict_id, "conflict-1");
    assert_eq!(remaining_items, 2);
    runtime.save_persisted_state()?;
    Ok((tab_id, conflict_id))
}

fn finish_second_conflict_and_verify_cleanup(
    root: &Path,
    state_path: &Path,
    owner: &SessionId,
    first_id: String,
    second_id: String,
) -> TestResult {
    let mut final_runtime = CoreRuntime::open_persisted(root)?;
    assert_eq!(final_runtime.pending_conflict_count(), 1);
    let CoreEvent::TransferCompleted { entries, .. } =
        final_runtime.execute(CoreCommand::ResolveConflict {
            session_id: owner.clone(),
            conflict_id: second_id.clone(),
            resolution: ConflictResolution {
                policy: ConflictPolicy::Overwrite,
                apply_to_all: false,
            },
        })?
    else {
        return Err("expected TransferCompleted after resolving second conflict".into());
    };
    assert_eq!(entries.len(), 2);
    assert_eq!(final_runtime.pending_conflict_count(), 0);
    assert_eq!(read_file(&final_runtime, "dst/a.txt")?, b"dst-a");
    assert_eq!(read_file(&final_runtime, "dst/b.txt")?, b"src-b");
    assert_eq!(final_runtime.root().list_trash()?.len(), 1);
    final_runtime.save_persisted_state()?;
    drop(final_runtime);

    let mut clean_runtime = CoreRuntime::open_persisted(root)?;
    assert_eq!(clean_runtime.pending_conflict_count(), 0);
    for stale_id in [first_id, second_id] {
        assert!(matches!(
            clean_runtime.execute(CoreCommand::CancelConflict {
                session_id: owner.clone(),
                conflict_id: stale_id,
            }),
            Err(ZeexError::NotFound { .. })
        ));
    }

    clean_runtime.clear_persisted_state()?;
    assert!(!state_path.exists());
    assert!(!clean_runtime.load_persisted_state()?);
    Ok(())
}

#[test]
fn persisted_runtime_state_resumes_conflicts_clipboard_tabs_and_transport_across_reopens()
-> TestResult {
    let temp = TempTestDir::create("persisted-runtime")?;
    let state_path = temp
        .path()
        .join(INTERNAL_TEMP_DIR_NAME)
        .join(LOCAL_RUNTIME_STATE_FILE_NAME);
    let owner = SessionId::new("owner")?;
    let intruder = SessionId::new("intruder")?;
    let custom_transport = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("127.0.0.1"),
        port: 9191,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };

    assert!(!state_path.exists());
    let (tab_id, first_id) = seed_persisted_conflict_state(temp.path(), &owner, &custom_transport)?;
    assert!(state_path.exists());

    let mut reopened = CoreRuntime::open_persisted(temp.path())?;
    assert_eq!(reopened.pending_conflict_count(), 1);
    assert_eq!(*reopened.transport_settings(), custom_transport);
    let saved_clipboard = reopened
        .sessions()
        .clipboard(&owner)?
        .ok_or("expected persisted clipboard")?;
    assert_eq!(saved_clipboard.mode, ClipboardMode::Copy);
    assert_eq!(saved_clipboard.entries, vec![String::from("src/a.txt")]);

    let CoreEvent::DirectoryListed { entries, .. } =
        reopened.execute(CoreCommand::ListDirectory {
            session_id: owner.clone(),
            tab_id,
            path: String::new(),
        })?
    else {
        return Err("expected DirectoryListed".into());
    };
    let temp_entry = entries
        .iter()
        .find(|entry| entry.name == INTERNAL_TEMP_DIR_NAME)
        .ok_or("expected .zeex-temp to be visible in root listing")?;
    assert!(temp_entry.hidden);
    assert!(temp_entry.readonly);
    assert_eq!(
        temp_entry.protection,
        zeex_core::PathProtection::InternalReadOnly
    );

    let denied = reopened.execute(CoreCommand::ResolveConflict {
        session_id: intruder,
        conflict_id: first_id.clone(),
        resolution: ConflictResolution {
            policy: ConflictPolicy::Skip,
            apply_to_all: false,
        },
    });
    assert!(matches!(denied, Err(ZeexError::PermissionDenied { .. })));
    assert_eq!(reopened.pending_conflict_count(), 1);

    let CoreEvent::ConflictRequired {
        conflict_id: second_id,
        completed_count,
        remaining_items,
        ..
    } = reopened.execute(CoreCommand::ResolveConflict {
        session_id: owner.clone(),
        conflict_id: first_id.clone(),
        resolution: ConflictResolution {
            policy: ConflictPolicy::Skip,
            apply_to_all: false,
        },
    })?
    else {
        return Err("expected second ConflictRequired".into());
    };
    assert_eq!(second_id, "conflict-2");
    assert_eq!(completed_count, 1);
    assert_eq!(remaining_items, 1);
    reopened.save_persisted_state()?;
    drop(reopened);

    finish_second_conflict_and_verify_cleanup(temp.path(), &state_path, &owner, first_id, second_id)
}

#[test]
fn persisted_runtime_state_rejects_corrupt_files_without_mutating_runtime() -> TestResult {
    let temp = TempTestDir::create("persisted-corrupt")?;
    let temp_dir = temp.path().join(INTERNAL_TEMP_DIR_NAME);
    let state_path = temp_dir.join(LOCAL_RUNTIME_STATE_FILE_NAME);
    fs::create_dir_all(&temp_dir)?;

    let mut runtime = CoreRuntime::open(temp.path())?;
    let owner = SessionId::new("owner")?;
    setup_src_dst(&mut runtime, &owner)?;
    write_file(&runtime, "src/a.txt", b"src-a")?;
    runtime.execute(CoreCommand::SetClipboard {
        session_id: owner.clone(),
        mode: ClipboardMode::Copy,
        paths: vec![String::from("src/a.txt")],
    })?;

    fs::write(&state_path, b"{ not-valid-json")?;
    assert!(matches!(
        CoreRuntime::open_persisted(temp.path()),
        Err(ZeexError::Internal { .. })
    ));
    assert!(matches!(
        runtime.load_persisted_state(),
        Err(ZeexError::Internal { .. })
    ));
    assert!(runtime.sessions().clipboard(&owner)?.is_some());

    fs::write(
        &state_path,
        br#"{"schemaVersion":99,"sessions":{"sessions":{},"nextTabSequence":0,"nextEventSequence":0},"transportSettings":{"securityMode":"tls","bindHost":"127.0.0.1","port":8443,"allowHttpOverrideAcknowledged":false,"autoResetHttpToTlsOnDisable":true,"autoResetHttpToTlsOnNetworkChange":true},"pendingConflicts":{},"nextConflictSequence":0}"#,
    )?;
    assert!(matches!(
        CoreRuntime::open_persisted(temp.path()),
        Err(ZeexError::Internal { .. })
    ));

    fs::write(
        &state_path,
        br#"{"schemaVersion":1,"sessions":{"sessions":{"owner":{"sessionId":"owner","clientKind":"cli","activeTabId":"tab-1","tabs":[{"tabId":"tab-1","currentPath":"","selectedPaths":[]}],"closedTabs":[],"clipboard":{"mode":"copy","entries":["../escape.txt"]},"events":[]}},"nextTabSequence":1,"nextEventSequence":0},"transportSettings":{"securityMode":"tls","bindHost":"127.0.0.1","port":8443,"allowHttpOverrideAcknowledged":false,"autoResetHttpToTlsOnDisable":true,"autoResetHttpToTlsOnNetworkChange":true},"pendingConflicts":{},"nextConflictSequence":0}"#,
    )?;
    assert!(matches!(
        CoreRuntime::open_persisted(temp.path()),
        Err(ZeexError::InvalidPath { .. })
    ));

    fs::write(
        &state_path,
        br#"{"schemaVersion":1,"sessions":{"sessions":{},"nextTabSequence":0,"nextEventSequence":0},"transportSettings":{"securityMode":"tls","bindHost":"127.0.0.1","port":8443,"allowHttpOverrideAcknowledged":false,"autoResetHttpToTlsOnDisable":true,"autoResetHttpToTlsOnNetworkChange":true},"pendingConflicts":{"conflict-1":{"sessionId":"ghost","kind":"restore","batch":{"completed":[],"remainingItemIds":["trash-1"]}}},"nextConflictSequence":1}"#,
    )?;
    assert!(matches!(
        CoreRuntime::open_persisted(temp.path()),
        Err(ZeexError::Internal { .. })
    ));
    assert!(runtime.sessions().clipboard(&owner)?.is_some());
    Ok(())
}

#[test]
fn persisted_runtime_state_preserves_open_text_documents_and_undo_redo_across_reopens() -> TestResult
{
    let temp = TempTestDir::create("text-persisted")?;
    let owner = SessionId::new("cli-text-owner")?;

    let mut first = CoreRuntime::open_persisted(temp.path())?;
    write_file(&first, "draft.txt", b"line-0\r\n")?;
    let CoreEvent::TextDocumentOpened {
        outcome: OpenedTextDocument::Editable { document_id, .. },
        ..
    } = first.execute(CoreCommand::OpenTextDocument {
        session_id: owner.clone(),
        path: String::from("draft.txt"),
        max_editable_bytes: None,
        window_bytes: None,
    })?
    else {
        return Err("expected editable draft.txt".into());
    };
    let _ = first.execute(CoreCommand::UpdateTextDocument {
        session_id: owner.clone(),
        document_id: document_id.clone(),
        content: String::from("line-1\n"),
    })?;
    let _ = first.execute(CoreCommand::UpdateTextDocument {
        session_id: owner.clone(),
        document_id: document_id.clone(),
        content: String::from("line-2\n"),
    })?;
    first.save_persisted_state()?;
    drop(first);

    let mut second = CoreRuntime::open_persisted(temp.path())?;
    assert_eq!(second.open_text_document_count(), 1);
    let CoreEvent::TextDocumentUpdated { snapshot, .. } =
        second.execute(CoreCommand::UndoTextDocument {
            session_id: owner.clone(),
            document_id: document_id.clone(),
        })?
    else {
        return Err("expected TextDocumentUpdated after persisted undo".into());
    };
    assert_eq!(snapshot.content, "line-1\n");
    assert!(snapshot.can_undo);
    assert!(snapshot.can_redo);
    second.save_persisted_state()?;
    drop(second);

    let mut third = CoreRuntime::open_persisted(temp.path())?;
    let CoreEvent::TextDocumentUpdated {
        snapshot: redone, ..
    } = third.execute(CoreCommand::RedoTextDocument {
        session_id: owner.clone(),
        document_id: document_id.clone(),
    })?
    else {
        return Err("expected TextDocumentUpdated after persisted redo".into());
    };
    assert_eq!(redone.content, "line-2\n");
    let CoreEvent::TextDocumentSaved { .. } = third.execute(CoreCommand::SaveTextDocument {
        session_id: owner.clone(),
        document_id: document_id.clone(),
        mode: TextDocumentSaveMode::StrictRevision,
    })?
    else {
        return Err("expected TextDocumentSaved after reload".into());
    };
    assert_eq!(read_file(&third, "draft.txt")?, b"line-2\r\n");

    let _ = third.execute(CoreCommand::CloseTextDocument {
        session_id: owner.clone(),
        document_id: document_id.clone(),
    })?;
    third.save_persisted_state()?;
    drop(third);

    let mut fourth = CoreRuntime::open_persisted(temp.path())?;
    assert_eq!(fourth.open_text_document_count(), 0);
    assert!(matches!(
        fourth.execute(CoreCommand::UndoTextDocument {
            session_id: owner,
            document_id,
        }),
        Err(ZeexError::NotFound { .. })
    ));
    Ok(())
}
