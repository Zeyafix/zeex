use zeex_core::{
    ClipboardMode, ConflictOperation, ConflictPolicy, ConflictResolution, CoreCommand, CoreEvent,
    CoreRuntime, PcAccessTransportSettings, RestoreEntryOutcome, SessionId, StorageEntryKind,
    TransportSecurityMode,
};

use crate::support::{TempTestDir, TestResult, read_file, write_file};

#[test]
fn clipboard_paste_tabs_and_transport_commands_execute_against_storage() -> TestResult {
    let temp = TempTestDir::create("clipboard-tabs")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let session_id = SessionId::new("session-main")?;

    let CoreEvent::TabOpened { tab_id, .. } = runtime.execute(CoreCommand::OpenTab {
        session_id: session_id.clone(),
        path: String::new(),
    })?
    else {
        return Err("expected TabOpened".into());
    };

    runtime.execute(CoreCommand::CreateDirectory {
        session_id: session_id.clone(),
        path: String::from("inbox"),
    })?;
    runtime.execute(CoreCommand::CreateDirectory {
        session_id: session_id.clone(),
        path: String::from("archive"),
    })?;
    runtime.execute(CoreCommand::CreateFile {
        session_id: session_id.clone(),
        path: String::from("inbox/draft.txt"),
    })?;
    runtime.execute(CoreCommand::RenameEntry {
        session_id: session_id.clone(),
        from_path: String::from("inbox/draft.txt"),
        to_path: String::from("inbox/note.txt"),
    })?;
    write_file(&runtime, "inbox/note.txt", b"fresh-note")?;
    write_file(&runtime, "archive/note.txt", b"existing-archive-note")?;

    let CoreEvent::DirectoryListed { entries, .. } =
        runtime.execute(CoreCommand::ListDirectory {
            session_id: session_id.clone(),
            tab_id: tab_id.clone(),
            path: String::from("inbox"),
        })?
    else {
        return Err("expected DirectoryListed".into());
    };
    let listed_note = entries.first().ok_or("expected note entry")?;
    assert_eq!(listed_note.name, "note.txt");
    assert_eq!(listed_note.kind, StorageEntryKind::File);

    runtime.execute(CoreCommand::SetClipboard {
        session_id: session_id.clone(),
        mode: ClipboardMode::Cut,
        paths: vec![String::from("inbox/note.txt")],
    })?;
    let CoreEvent::ConflictRequired { conflict_id, .. } =
        runtime.execute(CoreCommand::PasteClipboard {
            session_id: session_id.clone(),
            destination_dir: String::from("archive"),
            conflict_resolution: None,
        })?
    else {
        return Err("expected ConflictRequired on PasteClipboard".into());
    };
    assert!(matches!(
        runtime.execute(CoreCommand::ResolveConflict {
            session_id: session_id.clone(),
            conflict_id,
            resolution: ConflictResolution {
                policy: ConflictPolicy::Overwrite,
                apply_to_all: false,
            },
        })?,
        CoreEvent::TransferCompleted { .. }
    ));
    assert!(!temp.path().join("inbox/note.txt").exists());
    assert_eq!(read_file(&runtime, "archive/note.txt")?, b"fresh-note");
    assert!(runtime.sessions().clipboard(&session_id)?.is_none());

    let cleared = runtime.execute(CoreCommand::ClearClipboard {
        session_id: session_id.clone(),
    })?;
    assert!(matches!(
        cleared,
        CoreEvent::ClipboardUpdated {
            clipboard: None,
            ..
        }
    ));

    let closed = runtime.execute(CoreCommand::CloseTab {
        session_id: session_id.clone(),
        tab_id: tab_id.clone(),
    })?;
    assert_eq!(closed, CoreEvent::TabClosed { session_id, tab_id });
    Ok(())
}

#[test]
fn transport_settings_update_and_reset_execute_in_runtime() -> TestResult {
    let temp = TempTestDir::create("transport-settings")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let session_id = SessionId::new("transport-session")?;

    let custom_transport = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("127.0.0.1"),
        port: 9091,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    runtime.execute(CoreCommand::UpdatePcAccessTransport {
        session_id: session_id.clone(),
        settings: custom_transport.clone(),
    })?;
    assert_eq!(*runtime.transport_settings(), custom_transport);
    runtime.execute(CoreCommand::ResetPcAccessTransport { session_id })?;
    assert_eq!(
        *runtime.transport_settings(),
        PcAccessTransportSettings::secure_default()
    );
    Ok(())
}

#[test]
fn batch_trash_restore_permanent_delete_and_empty_trash_handle_conflicts() -> TestResult {
    let temp = TempTestDir::create("trash-lifecycle")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let session_id = SessionId::new("trash-session")?;

    runtime.execute(CoreCommand::CreateDirectory {
        session_id: session_id.clone(),
        path: String::from("archive"),
    })?;
    write_file(&runtime, "archive/a.txt", b"a-v1")?;
    write_file(&runtime, "archive/b.txt", b"b-v1")?;

    let CoreEvent::TrashItemsMoved { items: trashed, .. } =
        runtime.execute(CoreCommand::MoveToTrash {
            session_id: session_id.clone(),
            paths: vec![String::from("archive/a.txt"), String::from("archive/b.txt")],
        })?
    else {
        return Err("expected TrashItemsMoved".into());
    };
    assert_eq!(trashed.len(), 2);
    let item_ids: Vec<_> = trashed.iter().map(|item| item.id.clone()).collect();

    write_file(&runtime, "archive/a.txt", b"a-v2")?;
    write_file(&runtime, "archive/b.txt", b"b-v2")?;

    let CoreEvent::ConflictRequired {
        conflict_id,
        prompt,
        remaining_items,
        ..
    } = runtime.execute(CoreCommand::RestoreFromTrash {
        session_id: session_id.clone(),
        item_ids,
        conflict_resolution: None,
    })?
    else {
        return Err("expected ConflictRequired on batch restore".into());
    };
    assert_eq!(prompt.operation, ConflictOperation::Restore);
    assert_eq!(remaining_items, 2);

    let CoreEvent::TrashRestored {
        entries,
        applied_to_all_policy,
        ..
    } = runtime.execute(CoreCommand::ResolveConflict {
        session_id: session_id.clone(),
        conflict_id,
        resolution: ConflictResolution {
            policy: ConflictPolicy::Rename,
            apply_to_all: true,
        },
    })?
    else {
        return Err("expected TrashRestored".into());
    };
    assert_eq!(applied_to_all_policy, Some(ConflictPolicy::Rename));
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|entry| matches!(
        entry,
        RestoreEntryOutcome::Restored {
            applied_policy: Some(ConflictPolicy::Rename),
            ..
        }
    )));
    assert_eq!(read_file(&runtime, "archive/a (1).txt")?, b"a-v1");
    assert_eq!(read_file(&runtime, "archive/b (1).txt")?, b"b-v1");

    let CoreEvent::TrashItemsMoved {
        items: to_purge, ..
    } = runtime.execute(CoreCommand::MoveToTrash {
        session_id: session_id.clone(),
        paths: vec![
            String::from("archive/a (1).txt"),
            String::from("archive/b (1).txt"),
        ],
    })?
    else {
        return Err("expected TrashItemsMoved before purge".into());
    };
    let first_id = to_purge
        .first()
        .ok_or("expected first purge item")?
        .id
        .clone();
    assert_eq!(
        runtime.execute(CoreCommand::DeleteTrashItemPermanently {
            session_id: session_id.clone(),
            item_id: first_id.clone(),
        })?,
        CoreEvent::TrashItemDeletedPermanently {
            session_id: session_id.clone(),
            item_id: first_id,
        }
    );
    assert_eq!(
        runtime.execute(CoreCommand::EmptyTrash {
            session_id: session_id.clone(),
        })?,
        CoreEvent::TrashEmptied {
            session_id,
            removed_count: 1,
        }
    );
    Ok(())
}
