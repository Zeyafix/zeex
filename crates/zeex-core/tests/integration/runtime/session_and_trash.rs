use std::fs;

use zeex_core::fs::{INTERNAL_TEMP_DIR_NAME, StorageRoot};
use zeex_core::session::{ClientKind, FsChangeKind, SessionEvent, SessionManager};
use zeex_core::{
    ClipboardMode, ConflictOperation, ConflictPolicy, ConflictResolution, CoreCommand, CoreEvent,
    CoreRuntime, MountedVolumeSpec, PcAccessTransportSettings, RestoreEntryOutcome, SessionAction,
    SessionId, StorageEntryKind, TransportSecurityMode, VolumeId, ZeexError,
};

use super::support::{TempTestDir, TestResult, read_file, write_file};

#[test]
fn clipboard_paste_and_tab_commands_execute_against_storage() -> TestResult {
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

fn assert_active_selection_empty(snapshot: &zeex_core::SessionSnapshot) -> TestResult {
    let tab = snapshot.active_tab().ok_or("missing active tab")?;
    assert_eq!(tab.selection.selected_paths, Vec::<String>::new());
    assert_eq!(
        snapshot.context_actions.selection_actions,
        Vec::<zeex_core::SelectionContextAction>::new()
    );
    Ok(())
}

fn setup_two_volume_rename_manager(
    temp: &TempTestDir,
) -> Result<(SessionManager, SessionId, SessionId), Box<dyn std::error::Error>> {
    let primary_dir = temp.path().join("primary");
    let sd_dir = temp.path().join("sd");
    fs::create_dir_all(primary_dir.join("work/nested"))?;
    fs::create_dir_all(sd_dir.join("work"))?;
    fs::write(primary_dir.join("work/a.txt"), b"alpha")?;
    fs::write(primary_dir.join("work/keep.txt"), b"keep")?;
    fs::write(primary_dir.join("work/nested/child.txt"), b"child")?;
    fs::write(sd_dir.join("work/a.txt"), b"sd-alpha")?;

    let mut manager = SessionManager::new(StorageRoot::new(&primary_dir)?);
    manager.sync_volumes(vec![
        MountedVolumeSpec {
            volume_id: VolumeId::primary(),
            label: String::from("Internal"),
            root_path: primary_dir,
            is_primary: true,
            removable: false,
            capacity: None,
        },
        MountedVolumeSpec {
            volume_id: VolumeId::new("sd-card")?,
            label: String::from("SD Card"),
            root_path: sd_dir,
            is_primary: false,
            removable: true,
            capacity: None,
        },
    ])?;

    let actor = SessionId::new("actor")?;
    let peer = SessionId::new("peer")?;
    let _ = manager.create_session(actor.clone(), ClientKind::Android)?;
    let _ = manager.create_session(peer.clone(), ClientKind::PcNative)?;
    Ok((manager, actor, peer))
}

#[test]
fn rename_clears_selection_for_files_case_only_and_preserves_session_isolation() -> TestResult {
    let temp = TempTestDir::create("rename-selection-clear")?;
    let (mut manager, actor, peer) = setup_two_volume_rename_manager(&temp)?;

    let _ = manager.navigate_to(&actor, "work")?;
    let _ = manager.select_only(&actor, "work/a.txt")?;

    let peer_same_vol_tab = manager.open_tab(&peer, "work")?;
    let _ = manager.select_many(&peer, ["work/a.txt", "work/keep.txt"])?;
    let peer_sd_tab = manager.open_tab(&peer, "")?;
    let _ = manager.switch_volume(&peer, &VolumeId::new("sd-card")?)?;
    let _ = manager.navigate_to(&peer, "work")?;
    let _ = manager.select_only(&peer, "work/a.txt")?;

    let renamed = manager.rename_selected_in_active_tab(&actor, "b.txt")?;
    assert_eq!(renamed.relative_path, "work/b.txt");
    assert_active_selection_empty(&manager.session_snapshot(&actor)?)?;

    let peer_snap = manager.session_snapshot(&peer)?;
    let same_vol_state = peer_snap
        .tabs
        .iter()
        .find(|tab| tab.tab_id == peer_same_vol_tab.tab_id)
        .ok_or("missing peer same-volume tab")?;
    assert_eq!(
        same_vol_state.selection.selected_paths,
        vec!["work/keep.txt"]
    );
    let sd_state = peer_snap
        .tabs
        .iter()
        .find(|tab| tab.tab_id == peer_sd_tab.tab_id)
        .ok_or("missing peer sd tab")?;
    assert_eq!(sd_state.selection.selected_paths, vec!["work/a.txt"]);

    let _ = manager.select_only(&actor, "work/b.txt")?;
    let case_renamed = manager.rename_selected_in_active_tab(&actor, "B.txt")?;
    assert_eq!(case_renamed.relative_path, "work/B.txt");
    assert_active_selection_empty(&manager.session_snapshot(&actor)?)?;

    let _ = manager.select_only(&actor, "work/B.txt")?;
    let restored_name = manager.rename_selected_in_active_tab(&actor, "a.txt")?;
    assert_eq!(restored_name.relative_path, "work/a.txt");
    assert_active_selection_empty(&manager.session_snapshot(&actor)?)?;
    Ok(())
}

#[test]
fn folder_rename_clears_selection_and_heals_nested_peer_tab() -> TestResult {
    let temp = TempTestDir::create("rename-folder-heal")?;
    let (mut manager, actor, peer) = setup_two_volume_rename_manager(&temp)?;

    let peer_nested_tab = manager.open_tab(&peer, "work/nested")?;
    let _ = manager.drain_events(&peer)?;
    let _ = manager.navigate_to(&actor, "work")?;
    let _ = manager.select_only(&actor, "work/nested")?;

    let renamed_dir = manager.rename_selected_in_active_tab(&actor, "moved")?;
    assert_eq!(renamed_dir.relative_path, "work/moved");
    assert_active_selection_empty(&manager.session_snapshot(&actor)?)?;

    let peer_after_dir = manager.session_snapshot(&peer)?;
    let healed_tab = peer_after_dir
        .tabs
        .iter()
        .find(|tab| tab.tab_id == peer_nested_tab.tab_id)
        .ok_or("missing peer nested tab")?;
    assert_eq!(healed_tab.current_path, "work");
    let peer_events = manager.drain_events(&peer)?;
    assert!(peer_events.iter().any(|event| matches!(
        event,
        SessionEvent::FsChanged(change) if change.kind == FsChangeKind::Renamed
    )));
    assert!(peer_events.iter().any(|event| matches!(
        event,
        SessionEvent::TabPathHealed {
            tab_id,
            previous_path,
            current_path,
            ..
        } if tab_id == &peer_nested_tab.tab_id
            && previous_path == "work/nested"
            && current_path == "work"
    )));
    Ok(())
}

#[test]
fn failed_rename_commands_preserve_existing_selection() -> TestResult {
    let temp = TempTestDir::create("rename-command-failures")?;
    fs::create_dir_all(temp.path().join("docs"))?;
    fs::write(temp.path().join("docs/alpha.txt"), b"alpha")?;
    fs::write(temp.path().join("docs/taken.txt"), b"taken")?;
    fs::create_dir_all(temp.path().join(INTERNAL_TEMP_DIR_NAME))?;
    fs::write(
        temp.path().join(INTERNAL_TEMP_DIR_NAME).join("locked.txt"),
        b"locked",
    )?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let session_id = SessionId::new("rename-fail-session")?;
    let _ = runtime.execute(CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::NavigateTo {
            path: String::from("docs"),
        },
    })?;
    let _ = runtime.execute(CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::SelectOnly {
            path: String::from("docs/alpha.txt"),
        },
    })?;

    for (from_path, to_path, expected) in [
        ("docs/alpha.txt", "docs/taken.txt", "already_exists"),
        ("docs/alpha.txt", "docs/alpha.txt", "already_exists"),
        ("docs/alpha.txt", "docs/../escape.txt", "invalid_path"),
        ("docs/missing.txt", "docs/new.txt", "not_found"),
    ] {
        let err = runtime
            .execute(CoreCommand::RenameEntry {
                session_id: session_id.clone(),
                from_path: String::from(from_path),
                to_path: String::from(to_path),
            })
            .err()
            .ok_or("expected rename failure")?;
        assert!(matches!(
            (expected, err),
            ("already_exists", ZeexError::AlreadyExists { .. })
                | ("invalid_path", ZeexError::InvalidPath { .. })
                | ("not_found", ZeexError::NotFound { .. })
        ));
    }
    assert_eq!(
        runtime
            .sessions()
            .session_snapshot(&session_id)?
            .active_tab()
            .ok_or("missing docs tab")?
            .selection
            .selected_paths,
        vec![String::from("docs/alpha.txt")]
    );

    let _ = runtime.execute(CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::NavigateTo {
            path: String::from(INTERNAL_TEMP_DIR_NAME),
        },
    })?;
    let _ = runtime.execute(CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::SelectOnly {
            path: format!("{INTERNAL_TEMP_DIR_NAME}/locked.txt"),
        },
    })?;
    assert!(matches!(
        runtime.execute(CoreCommand::RenameEntry {
            session_id: session_id.clone(),
            from_path: format!("{INTERNAL_TEMP_DIR_NAME}/locked.txt"),
            to_path: format!("{INTERNAL_TEMP_DIR_NAME}/unlocked.txt"),
        }),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    assert_eq!(
        runtime
            .sessions()
            .session_snapshot(&session_id)?
            .active_tab()
            .ok_or("missing temp tab")?
            .selection
            .selected_paths,
        vec![format!("{INTERNAL_TEMP_DIR_NAME}/locked.txt")]
    );
    Ok(())
}

#[test]
fn rename_command_clears_selection_and_is_reversible() -> TestResult {
    let temp = TempTestDir::create("rename-command-reversible")?;
    fs::create_dir_all(temp.path().join("docs"))?;
    fs::write(temp.path().join("docs/alpha.txt"), b"alpha")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let session_id = SessionId::new("rename-cmd-session")?;
    let _ = runtime.execute(CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::NavigateTo {
            path: String::from("docs"),
        },
    })?;
    let _ = runtime.execute(CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::SelectOnly {
            path: String::from("docs/alpha.txt"),
        },
    })?;
    runtime.execute(CoreCommand::RenameEntry {
        session_id: session_id.clone(),
        from_path: String::from("docs/alpha.txt"),
        to_path: String::from("docs/renamed.txt"),
    })?;
    assert_active_selection_empty(&runtime.sessions().session_snapshot(&session_id)?)?;

    let _ = runtime.execute(CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::SelectOnly {
            path: String::from("docs/renamed.txt"),
        },
    })?;
    runtime.execute(CoreCommand::RenameEntry {
        session_id: session_id.clone(),
        from_path: String::from("docs/renamed.txt"),
        to_path: String::from("docs/alpha.txt"),
    })?;
    assert_active_selection_empty(&runtime.sessions().session_snapshot(&session_id)?)?;
    Ok(())
}
