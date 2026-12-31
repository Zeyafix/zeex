use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::thread;

use zeex_core::{
    ClientKind, ConflictActualState, CoreCommand, CoreEvent, CoreRuntime,
    DEFAULT_MAX_EDITABLE_TEXT_BYTES, FsChangeKind, INTERNAL_TEMP_DIR_NAME,
    LOCAL_RUNTIME_STATE_FILE_NAME, LineEndingStyle, MAX_EDITABLE_TEXT_BYTES_LIMIT,
    MAX_OPEN_TEXT_MEMORY_BYTES, MAX_RUNTIME_STATE_BYTES, MAX_TEXT_WINDOW_BYTES, OpenedTextDocument,
    SessionEvent, SessionId, TextDocumentSaveMode, TextSearchScope, TextSearchTarget, TrashReason,
    UTF8_BOM, ZeexError,
};

use super::support::{TempTestDir, TestResult, read_file, write_file};

#[test]
fn text_commands_preserve_lf_crlf_bom_support_undo_redo_and_emit_fs_modified() -> TestResult {
    let temp = TempTestDir::create("text-lifecycle")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let actor = SessionId::new("editor-session")?;
    let observer = SessionId::new("android-observer")?;
    let _ = runtime
        .sessions_mut()
        .create_session(observer.clone(), ClientKind::Android)?;

    let mut bom_crlf = Vec::from(UTF8_BOM);
    bom_crlf.extend_from_slice("Строка 1\r\nСтрока 2\r\n".as_bytes());
    write_file(&runtime, "notes.txt", &bom_crlf)?;
    write_file(&runtime, "unix.txt", b"alpha\nbeta\n")?;

    let CoreEvent::TextDocumentOpened {
        outcome:
            OpenedTextDocument::Editable {
                document_id: crlf_doc_id,
                snapshot: crlf_open,
            },
        ..
    } = runtime.execute(CoreCommand::OpenTextDocument {
        session_id: actor.clone(),
        path: String::from("notes.txt"),
        max_editable_bytes: None,
        window_bytes: None,
    })?
    else {
        return Err("expected Editable TextDocumentOpened for notes.txt".into());
    };
    assert_eq!(crlf_open.line_ending, LineEndingStyle::Crlf);
    assert!(crlf_open.has_utf8_bom);
    assert_eq!(crlf_open.content, "Строка 1\nСтрока 2\n");
    assert!(!crlf_open.is_dirty);
    assert!(!crlf_open.can_undo);
    assert!(!crlf_open.can_redo);

    let CoreEvent::TextDocumentUpdated {
        snapshot: after_edit_1,
        ..
    } = runtime.execute(CoreCommand::UpdateTextDocument {
        session_id: actor.clone(),
        document_id: crlf_doc_id.clone(),
        content: String::from("Строка 1\nПравка\nСтрока 2\n"),
    })?
    else {
        return Err("expected TextDocumentUpdated".into());
    };
    assert!(after_edit_1.is_dirty);
    assert!(after_edit_1.can_undo);
    assert!(!after_edit_1.can_redo);
    assert_eq!(after_edit_1.undo_depth, 1);

    let _ = runtime.execute(CoreCommand::UpdateTextDocument {
        session_id: actor.clone(),
        document_id: crlf_doc_id.clone(),
        content: String::from("Строка 1\nФинал\n"),
    })?;
    let CoreEvent::TextDocumentUpdated {
        snapshot: after_undo,
        ..
    } = runtime.execute(CoreCommand::UndoTextDocument {
        session_id: actor.clone(),
        document_id: crlf_doc_id.clone(),
    })?
    else {
        return Err("expected TextDocumentUpdated after undo".into());
    };
    assert_eq!(after_undo.content, "Строка 1\nПравка\nСтрока 2\n");
    assert!(after_undo.can_undo);
    assert!(after_undo.can_redo);

    let CoreEvent::TextDocumentUpdated {
        snapshot: after_redo,
        ..
    } = runtime.execute(CoreCommand::RedoTextDocument {
        session_id: actor.clone(),
        document_id: crlf_doc_id.clone(),
    })?
    else {
        return Err("expected TextDocumentUpdated after redo".into());
    };
    assert_eq!(after_redo.content, "Строка 1\nФинал\n");
    assert!(!after_redo.can_redo);

    let CoreEvent::TextDocumentSaved {
        report,
        snapshot: after_save,
        ..
    } = runtime.execute(CoreCommand::SaveTextDocument {
        session_id: actor.clone(),
        document_id: crlf_doc_id.clone(),
        mode: TextDocumentSaveMode::StrictRevision,
    })?
    else {
        return Err("expected TextDocumentSaved".into());
    };
    assert_eq!(report.line_ending, LineEndingStyle::Crlf);
    assert!(report.has_utf8_bom);
    assert!(!after_save.is_dirty);
    assert_eq!(after_save.revision, report.revision);

    let mut expected_bytes = Vec::from(UTF8_BOM);
    expected_bytes.extend_from_slice("Строка 1\r\nФинал\r\n".as_bytes());
    assert_eq!(read_file(&runtime, "notes.txt")?, expected_bytes);

    verify_lf_text_save_and_session_cleanup(&mut runtime, &actor, &observer, crlf_doc_id)
}

fn verify_lf_text_save_and_session_cleanup(
    runtime: &mut CoreRuntime,
    actor: &SessionId,
    observer: &SessionId,
    crlf_doc_id: String,
) -> TestResult {
    let CoreEvent::TextDocumentOpened {
        outcome:
            OpenedTextDocument::Editable {
                document_id: lf_doc_id,
                ..
            },
        ..
    } = runtime.execute(CoreCommand::OpenTextDocument {
        session_id: actor.clone(),
        path: String::from("unix.txt"),
        max_editable_bytes: None,
        window_bytes: None,
    })?
    else {
        return Err("expected Editable TextDocumentOpened for unix.txt".into());
    };
    let _ = runtime.execute(CoreCommand::UpdateTextDocument {
        session_id: actor.clone(),
        document_id: lf_doc_id.clone(),
        content: String::from("alpha\r\ngamma\n"),
    })?;
    let CoreEvent::TextDocumentSaved {
        report: lf_report, ..
    } = runtime.execute(CoreCommand::SaveTextDocument {
        session_id: actor.clone(),
        document_id: lf_doc_id,
        mode: TextDocumentSaveMode::StrictRevision,
    })?
    else {
        return Err("expected TextDocumentSaved for unix.txt".into());
    };
    assert_eq!(lf_report.line_ending, LineEndingStyle::Lf);
    assert!(!lf_report.has_utf8_bom);
    assert_eq!(read_file(runtime, "unix.txt")?, b"alpha\ngamma\n");

    let observer_events = runtime.sessions_mut().drain_events(observer)?;
    assert!(observer_events.iter().any(|event| matches!(
        event,
        SessionEvent::FsChanged(change)
            if change.kind == FsChangeKind::Modified
                && change.affected_paths == vec![String::from("notes.txt")]
    )));

    assert_eq!(runtime.open_text_document_count(), 2);
    let closed = runtime.execute(CoreCommand::CloseTextDocument {
        session_id: actor.clone(),
        document_id: crlf_doc_id,
    })?;
    assert!(matches!(closed, CoreEvent::TextDocumentClosed { .. }));
    assert_eq!(runtime.open_text_document_count(), 1);

    runtime.close_session(actor)?;
    assert_eq!(runtime.open_text_document_count(), 0);
    Ok(())
}

#[test]
fn text_commands_detect_external_conflicts_and_enforce_session_isolation() -> TestResult {
    let temp = TempTestDir::create("text-conflicts")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let session_a = SessionId::new("session-a")?;
    let session_b = SessionId::new("session-b")?;

    write_file(&runtime, "shared.txt", b"v0\r\n")?;

    let CoreEvent::TextDocumentOpened {
        outcome:
            OpenedTextDocument::Editable {
                document_id: doc_a,
                snapshot: open_a,
            },
        ..
    } = runtime.execute(CoreCommand::OpenTextDocument {
        session_id: session_a.clone(),
        path: String::from("shared.txt"),
        max_editable_bytes: None,
        window_bytes: None,
    })?
    else {
        return Err("expected editable doc_a".into());
    };

    let CoreEvent::TextDocumentOpened {
        outcome: OpenedTextDocument::Editable {
            document_id: doc_b, ..
        },
        ..
    } = runtime.execute(CoreCommand::OpenTextDocument {
        session_id: session_b.clone(),
        path: String::from("shared.txt"),
        max_editable_bytes: None,
        window_bytes: None,
    })?
    else {
        return Err("expected editable doc_b".into());
    };

    let wrong_owner = runtime.execute(CoreCommand::UpdateTextDocument {
        session_id: session_b.clone(),
        document_id: doc_a.clone(),
        content: String::from("hijack\n"),
    });
    assert!(matches!(
        wrong_owner,
        Err(ZeexError::PermissionDenied { .. })
    ));

    let _ = runtime.execute(CoreCommand::UpdateTextDocument {
        session_id: session_b.clone(),
        document_id: doc_b.clone(),
        content: String::from("from-b\n"),
    })?;
    let CoreEvent::TextDocumentSaved {
        report: b_report, ..
    } = runtime.execute(CoreCommand::SaveTextDocument {
        session_id: session_b,
        document_id: doc_b,
        mode: TextDocumentSaveMode::StrictRevision,
    })?
    else {
        return Err("expected doc_b save".into());
    };

    let _ = runtime.execute(CoreCommand::UpdateTextDocument {
        session_id: session_a.clone(),
        document_id: doc_a.clone(),
        content: String::from("from-a\n"),
    })?;
    let CoreEvent::TextDocumentExternalConflict {
        relative_path,
        expected_revision,
        actual_state,
        ..
    } = runtime.execute(CoreCommand::SaveTextDocument {
        session_id: session_a.clone(),
        document_id: doc_a.clone(),
        mode: TextDocumentSaveMode::StrictRevision,
    })?
    else {
        return Err("expected TextDocumentExternalConflict".into());
    };
    assert_eq!(relative_path, "shared.txt");
    assert_eq!(expected_revision, open_a.revision);
    assert!(matches!(
        actual_state,
        ConflictActualState::Modified { revision }
            if revision.content_hash == b_report.revision.content_hash
    ));
    assert_eq!(read_file(&runtime, "shared.txt")?, b"from-b\r\n");

    let CoreEvent::TextDocumentSaved { snapshot, .. } =
        runtime.execute(CoreCommand::SaveTextDocument {
            session_id: session_a.clone(),
            document_id: doc_a.clone(),
            mode: TextDocumentSaveMode::ForceOverwrite,
        })?
    else {
        return Err("expected ForceOverwrite save".into());
    };
    assert!(!snapshot.is_dirty);
    assert_eq!(read_file(&runtime, "shared.txt")?, b"from-a\r\n");

    verify_deleted_text_conflict_and_recreate(&mut runtime, session_a, doc_a)
}

fn verify_deleted_text_conflict_and_recreate(
    runtime: &mut CoreRuntime,
    session_a: SessionId,
    doc_a: String,
) -> TestResult {
    let _ = runtime
        .root()
        .move_to_trash("shared.txt", TrashReason::Deleted)?;
    let _ = runtime.execute(CoreCommand::UpdateTextDocument {
        session_id: session_a.clone(),
        document_id: doc_a.clone(),
        content: String::from("recreated\n"),
    })?;
    let CoreEvent::TextDocumentExternalConflict { actual_state, .. } =
        runtime.execute(CoreCommand::SaveTextDocument {
            session_id: session_a.clone(),
            document_id: doc_a.clone(),
            mode: TextDocumentSaveMode::StrictRevision,
        })?
    else {
        return Err("expected Deleted conflict".into());
    };
    assert_eq!(actual_state, ConflictActualState::Deleted);

    let _ = runtime.execute(CoreCommand::SaveTextDocument {
        session_id: session_a,
        document_id: doc_a,
        mode: TextDocumentSaveMode::ForceOverwrite,
    })?;
    assert_eq!(read_file(runtime, "shared.txt")?, b"recreated\r\n");
    Ok(())
}

fn assert_opens_non_txt_editable(
    runtime: &mut CoreRuntime,
    session: &SessionId,
    path: &str,
    expected: &str,
) -> TestResult {
    let CoreEvent::TextDocumentOpened {
        outcome:
            OpenedTextDocument::Editable {
                document_id,
                snapshot,
            },
        ..
    } = runtime.execute(CoreCommand::OpenTextDocument {
        session_id: session.clone(),
        path: String::from(path),
        max_editable_bytes: None,
        window_bytes: None,
    })?
    else {
        return Err("expected markdown file to open as editable text".into());
    };
    assert_eq!(snapshot.content, expected);
    let _ = runtime.execute(CoreCommand::CloseTextDocument {
        session_id: session.clone(),
        document_id,
    })?;
    Ok(())
}

#[test]
fn text_commands_handle_oversized_windowing_and_reject_invalid_or_binary_files() -> TestResult {
    let temp = TempTestDir::create("text-window-and-guards")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let session = SessionId::new("reader")?;

    let payload = "Привет 🚀 строка\r\n".repeat(30);
    write_file(&runtime, "large.txt", payload.as_bytes())?;
    write_file(
        &runtime,
        "binary.txt",
        &[0x89, b'P', b'N', b'G', 0x00, 0x01],
    )?;
    write_file(&runtime, "bad-utf8.txt", b"ok \xFF\xFE bad")?;
    write_file(&runtime, "note.md", b"# markdown")?;

    assert!(matches!(
        runtime.execute(CoreCommand::OpenTextDocument {
            session_id: session.clone(),
            path: String::from("binary.txt"),
            max_editable_bytes: None,
            window_bytes: None,
        }),
        Err(ZeexError::BinaryTextFile { .. })
    ));
    assert!(matches!(
        runtime.execute(CoreCommand::OpenTextDocument {
            session_id: session.clone(),
            path: String::from("bad-utf8.txt"),
            max_editable_bytes: None,
            window_bytes: None,
        }),
        Err(ZeexError::InvalidTextEncoding { valid_up_to: 3, .. })
    ));
    assert_opens_non_txt_editable(&mut runtime, &session, "note.md", "# markdown")?;
    assert!(matches!(
        runtime.execute(CoreCommand::ReadTextWindow {
            session_id: session.clone(),
            path: String::from("large.txt"),
            offset_bytes: 0,
            max_bytes: Some(0),
        }),
        Err(ZeexError::InvalidTextWindow { .. })
    ));

    let CoreEvent::TextDocumentOpened {
        outcome:
            OpenedTextDocument::ReadOnlyTooLarge {
                document,
                initial_window,
            },
        ..
    } = runtime.execute(CoreCommand::OpenTextDocument {
        session_id: session.clone(),
        path: String::from("large.txt"),
        max_editable_bytes: Some(64),
        window_bytes: Some(29),
    })?
    else {
        return Err("expected ReadOnlyTooLarge outcome".into());
    };
    assert_eq!(runtime.open_text_document_count(), 0);
    assert_eq!(document.max_editable_bytes, 64);
    assert_eq!(document.line_ending, LineEndingStyle::Crlf);
    assert!(initial_window.has_more);

    let mut reconstructed = initial_window.content;
    let mut next_offset = initial_window.next_byte_offset;
    while next_offset < document.size_bytes {
        let CoreEvent::TextWindowRead { window, .. } =
            runtime.execute(CoreCommand::ReadTextWindow {
                session_id: session.clone(),
                path: String::from("large.txt"),
                offset_bytes: next_offset,
                max_bytes: Some(29),
            })?
        else {
            return Err("expected TextWindowRead".into());
        };
        reconstructed.push_str(&window.content);
        next_offset = window.next_byte_offset;
        if !window.has_more {
            break;
        }
    }
    assert_eq!(reconstructed, payload.replace("\r\n", "\n"));
    Ok(())
}

#[test]
fn concurrent_strict_saves_across_two_core_runtimes_never_double_succeed() -> TestResult {
    let temp = TempTestDir::create("runtime-concurrent-strict-save")?;
    let setup = CoreRuntime::open(temp.path())?;

    for round in 0_u32..12 {
        let initial = format!("runtime-round-{round}-initial\n");
        write_file(&setup, "shared.txt", initial.as_bytes())?;

        let barrier = Arc::new(Barrier::new(2));
        let path_a = temp.path().to_path_buf();
        let path_b = temp.path().to_path_buf();
        let barrier_a = Arc::clone(&barrier);
        let barrier_b = Arc::clone(&barrier);
        let content_a = format!("runtime-round-{round}-session-a\n");
        let content_b = format!("runtime-round-{round}-session-b\n");
        let expected_a = content_a.clone();
        let expected_b = content_b.clone();

        let run_worker = |storage_path: PathBuf,
                          session_name: &'static str,
                          new_content: String,
                          sync_barrier: Arc<Barrier>| {
            thread::spawn(move || -> Result<bool, String> {
                let mut runtime =
                    CoreRuntime::open(&storage_path).map_err(|error| error.to_string())?;
                let session_id = SessionId::new(session_name).map_err(|error| error.to_string())?;
                let CoreEvent::TextDocumentOpened {
                    outcome: OpenedTextDocument::Editable { document_id, .. },
                    ..
                } = runtime
                    .execute(CoreCommand::OpenTextDocument {
                        session_id: session_id.clone(),
                        path: String::from("shared.txt"),
                        max_editable_bytes: None,
                        window_bytes: None,
                    })
                    .map_err(|error| error.to_string())?
                else {
                    return Err(String::from("expected editable shared.txt"));
                };
                let _ = runtime
                    .execute(CoreCommand::UpdateTextDocument {
                        session_id: session_id.clone(),
                        document_id: document_id.clone(),
                        content: new_content,
                    })
                    .map_err(|error| error.to_string())?;
                let _ = sync_barrier.wait();
                let save_event = runtime
                    .execute(CoreCommand::SaveTextDocument {
                        session_id,
                        document_id,
                        mode: TextDocumentSaveMode::StrictRevision,
                    })
                    .map_err(|error| error.to_string())?;
                match save_event {
                    CoreEvent::TextDocumentSaved { .. } => Ok(true),
                    CoreEvent::TextDocumentExternalConflict {
                        actual_state: ConflictActualState::Modified { .. },
                        ..
                    } => Ok(false),
                    other => Err(format!("unexpected save event: {other:?}")),
                }
            })
        };

        let worker_a = run_worker(path_a, "runtime-a", content_a, barrier_a);
        let worker_b = run_worker(path_b, "runtime-b", content_b, barrier_b);

        let a_saved = worker_a
            .join()
            .map_err(|_| "runtime worker A panicked")?
            .map_err(|error| -> Box<dyn Error> { error.into() })?;
        let b_saved = worker_b
            .join()
            .map_err(|_| "runtime worker B panicked")?
            .map_err(|error| -> Box<dyn Error> { error.into() })?;

        assert_ne!(a_saved, b_saved);
        let final_bytes = read_file(&setup, "shared.txt")?;
        if a_saved {
            assert_eq!(final_bytes, expected_a.as_bytes());
        } else {
            assert_eq!(final_bytes, expected_b.as_bytes());
        }
    }

    Ok(())
}

fn assert_text_command_hard_ceilings(runtime: &mut CoreRuntime, session: &SessionId) -> TestResult {
    let huge_editable = runtime.execute(CoreCommand::OpenTextDocument {
        session_id: session.clone(),
        path: String::from("doc-0.txt"),
        max_editable_bytes: Some(u64::try_from(MAX_EDITABLE_TEXT_BYTES_LIMIT)?.saturating_add(1)),
        window_bytes: None,
    });
    assert!(matches!(
        huge_editable,
        Err(ZeexError::ResourceLimitExceeded { .. })
    ));

    let huge_open_window = runtime.execute(CoreCommand::OpenTextDocument {
        session_id: session.clone(),
        path: String::from("doc-0.txt"),
        max_editable_bytes: Some(16),
        window_bytes: Some(u64::try_from(MAX_TEXT_WINDOW_BYTES)?.saturating_add(1)),
    });
    assert!(matches!(
        huge_open_window,
        Err(ZeexError::InvalidTextWindow { .. })
    ));

    let huge_read_window = runtime.execute(CoreCommand::ReadTextWindow {
        session_id: session.clone(),
        path: String::from("doc-0.txt"),
        offset_bytes: 0,
        max_bytes: Some(u64::try_from(MAX_TEXT_WINDOW_BYTES)?.saturating_add(1)),
    });
    assert!(matches!(
        huge_read_window,
        Err(ZeexError::InvalidTextWindow { .. })
    ));
    Ok(())
}

#[test]
fn text_commands_enforce_hard_ceilings_and_reversible_aggregate_memory_budget() -> TestResult {
    let temp = TempTestDir::create("runtime-text-budgets")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let session = SessionId::new("budget-owner")?;

    let two_mib_bytes = "a".repeat(DEFAULT_MAX_EDITABLE_TEXT_BYTES);
    for index in 0_usize..4 {
        let name = format!("doc-{index}.txt");
        write_file(&runtime, &name, two_mib_bytes.as_bytes())?;
    }

    assert_text_command_hard_ceilings(&mut runtime, &session)?;

    let mut opened_ids = Vec::new();
    for index in 0_usize..3 {
        let CoreEvent::TextDocumentOpened {
            outcome: OpenedTextDocument::Editable { document_id, .. },
            ..
        } = runtime.execute(CoreCommand::OpenTextDocument {
            session_id: session.clone(),
            path: format!("doc-{index}.txt"),
            max_editable_bytes: None,
            window_bytes: None,
        })?
        else {
            return Err("expected editable document within budget".into());
        };
        opened_ids.push(document_id);
    }
    assert_eq!(runtime.open_text_document_count(), 3);
    assert_eq!(runtime.open_text_memory_bytes(), MAX_OPEN_TEXT_MEMORY_BYTES);

    let oversized_edit = runtime.execute(CoreCommand::UpdateTextDocument {
        session_id: session.clone(),
        document_id: opened_ids
            .first()
            .ok_or("missing first document id")?
            .clone(),
        content: "b".repeat(MAX_EDITABLE_TEXT_BYTES_LIMIT.saturating_add(1)),
    });
    assert!(matches!(
        oversized_edit,
        Err(ZeexError::ResourceLimitExceeded { .. })
    ));

    let fourth_rejected = runtime.execute(CoreCommand::OpenTextDocument {
        session_id: session.clone(),
        path: String::from("doc-3.txt"),
        max_editable_bytes: None,
        window_bytes: None,
    });
    assert!(matches!(
        fourth_rejected,
        Err(ZeexError::ResourceLimitExceeded { .. })
    ));
    assert_eq!(runtime.open_text_document_count(), 3);

    runtime.save_persisted_state()?;
    let state_file = temp
        .path()
        .join(INTERNAL_TEMP_DIR_NAME)
        .join(LOCAL_RUNTIME_STATE_FILE_NAME);
    assert!(fs::metadata(&state_file)?.len() <= MAX_RUNTIME_STATE_BYTES);

    let first_id = opened_ids
        .first()
        .ok_or("missing first document id")?
        .clone();
    let _ = runtime.execute(CoreCommand::CloseTextDocument {
        session_id: session.clone(),
        document_id: first_id,
    })?;
    assert_eq!(runtime.open_text_document_count(), 2);

    let CoreEvent::TextDocumentOpened {
        outcome: OpenedTextDocument::Editable { .. },
        ..
    } = runtime.execute(CoreCommand::OpenTextDocument {
        session_id: session,
        path: String::from("doc-3.txt"),
        max_editable_bytes: None,
        window_bytes: None,
    })?
    else {
        return Err("expected doc-3.txt to open after closing doc-0.txt".into());
    };
    assert_eq!(runtime.open_text_document_count(), 3);
    runtime.save_persisted_state()?;

    let reloaded = CoreRuntime::open_persisted(temp.path())?;
    assert_eq!(reloaded.open_text_document_count(), 3);
    Ok(())
}

#[test]
fn search_text_command_searches_unsaved_buffer_without_mutating_state() -> TestResult {
    let temp = TempTestDir::create("text-search-runtime")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let session = SessionId::new("search-session")?;
    let other_session = SessionId::new("other-session")?;

    write_file(
        &runtime,
        "notes.txt",
        "Начало\r\nПривет мир\r\n🚀 Café\r\n".as_bytes(),
    )?;

    let CoreEvent::TextDocumentOpened {
        outcome:
            OpenedTextDocument::Editable {
                document_id,
                snapshot: initial_snap,
            },
        ..
    } = runtime.execute(CoreCommand::OpenTextDocument {
        session_id: session.clone(),
        path: String::from("notes.txt"),
        max_editable_bytes: None,
        window_bytes: None,
    })?
    else {
        return Err("expected editable notes.txt".into());
    };
    assert!(!initial_snap.is_dirty);

    let CoreEvent::TextSearched {
        result: clean_res, ..
    } = runtime.execute(CoreCommand::SearchText {
        session_id: session.clone(),
        target: TextSearchTarget::Document {
            document_id: document_id.clone(),
        },
        query: String::from("ПРИВЕТ"),
        max_matches: None,
    })?
    else {
        return Err("expected TextSearched for clean document".into());
    };
    assert_eq!(clean_res.relative_path, "notes.txt");
    assert_eq!(
        clean_res.scope,
        TextSearchScope::EditableDocument {
            document_id: document_id.clone(),
        }
    );
    assert_eq!(clean_res.matches.len(), 1);
    assert_eq!(
        clean_res.matches.first().map(|m| (m.line, m.column)),
        Some((2, 1))
    );

    let CoreEvent::TextDocumentUpdated {
        snapshot: after_clean_search,
        ..
    } = runtime.execute(CoreCommand::GetTextDocument {
        session_id: session.clone(),
        document_id: document_id.clone(),
    })?
    else {
        return Err("expected TextDocumentUpdated".into());
    };
    assert!(!after_clean_search.is_dirty);
    assert!(!after_clean_search.can_undo);
    assert!(!after_clean_search.can_redo);

    let _ = runtime.execute(CoreCommand::UpdateTextDocument {
        session_id: session.clone(),
        document_id: document_id.clone(),
        content: String::from("Начало\nПривет мир\nНесохраненный ПРИВЕТ\n🚀 CAFÉ"),
    })?;
    let CoreEvent::TextSearched {
        result: unsaved_res,
        ..
    } = runtime.execute(CoreCommand::SearchText {
        session_id: session,
        target: TextSearchTarget::Document {
            document_id: document_id.clone(),
        },
        query: String::from("привет"),
        max_matches: None,
    })?
    else {
        return Err("expected TextSearched on unsaved buffer".into());
    };
    assert_eq!(unsaved_res.matches.len(), 2);
    assert_eq!(
        unsaved_res.matches.get(1).map(|m| (m.line, m.column)),
        Some((3, 15))
    );

    let unauthorized = runtime.execute(CoreCommand::SearchText {
        session_id: other_session,
        target: TextSearchTarget::Document { document_id },
        query: String::from("привет"),
        max_matches: None,
    });
    assert!(matches!(
        unauthorized,
        Err(ZeexError::PermissionDenied { .. })
    ));
    Ok(())
}

#[test]
fn search_text_command_supports_full_path_windows_and_limits() -> TestResult {
    let temp = TempTestDir::create("text-search-windows")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let session = SessionId::new("search-window-session")?;

    write_file(
        &runtime,
        "notes.txt",
        "Начало\r\nПривет мир\r\n🚀 Café\r\n".as_bytes(),
    )?;

    let CoreEvent::TextSearched {
        result: path_full, ..
    } = runtime.execute(CoreCommand::SearchText {
        session_id: session.clone(),
        target: TextSearchTarget::Path {
            path: String::from("notes.txt"),
            offset_bytes: None,
            max_bytes: None,
        },
        query: String::from("café"),
        max_matches: None,
    })?
    else {
        return Err("expected TextSearched for path full".into());
    };
    assert_eq!(path_full.scope, TextSearchScope::FileFull);
    assert_eq!(path_full.matches.len(), 1);
    assert_eq!(
        path_full.matches.first().map(|m| (m.line, m.column)),
        Some((3, 3))
    );

    let large_body = "Header line\n".to_owned() + &"Alpha beta gamma\n".repeat(40);
    write_file(&runtime, "paged.txt", large_body.as_bytes())?;
    let CoreEvent::TextSearched {
        result: window_res, ..
    } = runtime.execute(CoreCommand::SearchText {
        session_id: session.clone(),
        target: TextSearchTarget::Path {
            path: String::from("paged.txt"),
            offset_bytes: Some(0),
            max_bytes: Some(128),
        },
        query: String::from("BETA"),
        max_matches: Some(2),
    })?
    else {
        return Err("expected TextSearched for bounded window".into());
    };
    assert!(matches!(
        window_res.scope,
        TextSearchScope::FileWindow {
            byte_offset: 0,
            has_more: true,
            ..
        }
    ));
    assert_eq!(window_res.matches.len(), 2);
    assert!(window_res.truncated);

    let zero_limit = runtime.execute(CoreCommand::SearchText {
        session_id: session,
        target: TextSearchTarget::Path {
            path: String::from("notes.txt"),
            offset_bytes: None,
            max_bytes: None,
        },
        query: String::from("a"),
        max_matches: Some(0),
    });
    assert!(matches!(
        zero_limit,
        Err(ZeexError::ResourceLimitExceeded { .. })
    ));

    Ok(())
}
