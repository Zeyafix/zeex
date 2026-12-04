#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::{
    ClientKind, ClipboardMode, ConflictOperation, ConflictPolicy, ConflictResolution, CoreCommand,
    CoreEvent, CoreRuntime, FsChangeKind, PcAccessTransportSettings, RestoreEntryOutcome,
    SessionEvent, SessionId, StorageEntryKind, TransferEntryOutcome, TransportSecurityMode,
    TrashReason, ZeexError,
};

type TestResult = Result<(), Box<dyn Error>>;
static RUNTIME_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn create(label: &str) -> Result<Self, Box<dyn Error>> {
        let root = repo_root()?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let seq = RUNTIME_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = root.join("temp").join(format!(
            "zeex-runtime-{label}-{}-{nanos}-{seq}",
            process::id()
        ));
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
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("failed to resolve workspace root")?;
    Ok(root.to_path_buf())
}

fn write_file(runtime: &CoreRuntime, relative: &str, content: &[u8]) -> TestResult {
    let target = runtime.root().resolve_non_root(relative)?;
    runtime.root().atomic_write_bytes(&target, content)?;
    Ok(())
}

fn read_file(runtime: &CoreRuntime, relative: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let target = runtime.root().resolve_non_root(relative)?;
    Ok(fs::read(target.resolved_path())?)
}

fn setup_src_dst(runtime: &mut CoreRuntime, session_id: &SessionId) -> TestResult {
    for dir in ["src", "dst"] {
        runtime.execute(CoreCommand::CreateDirectory {
            session_id: session_id.clone(),
            path: String::from(dir),
        })?;
    }
    Ok(())
}

#[test]
fn copy_overwrite_moves_replaced_entry_to_trash_and_restores_reversibly() -> TestResult {
    let temp = TempTestDir::create("copy-overwrite")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let actor = SessionId::new("agent-1")?;
    let observer = SessionId::new("android-observer")?;
    let _ = runtime
        .sessions_mut()
        .create_session(observer.clone(), ClientKind::Android)?;

    setup_src_dst(&mut runtime, &actor)?;
    write_file(&runtime, "src/report.txt", b"new-report-v2")?;
    write_file(&runtime, "dst/report.txt", b"old-report-v1")?;

    let overwrite_event = runtime.execute(CoreCommand::CopyEntries {
        session_id: actor.clone(),
        sources: vec![String::from("src/report.txt")],
        destination_dir: String::from("dst"),
        conflict_resolution: Some(ConflictResolution {
            policy: ConflictPolicy::Overwrite,
            apply_to_all: false,
        }),
    })?;
    let CoreEvent::TransferCompleted {
        operation, entries, ..
    } = overwrite_event
    else {
        return Err("expected TransferCompleted after explicit Overwrite copy".into());
    };
    assert_eq!(operation, ConflictOperation::Copy);
    let Some(TransferEntryOutcome::Copied {
        applied_policy: Some(ConflictPolicy::Overwrite),
        overwritten_trash_item_id: Some(replaced_id),
        ..
    }) = entries.first()
    else {
        return Err("expected Copied entry outcome with overwritten trash id".into());
    };
    assert_eq!(read_file(&runtime, "dst/report.txt")?, b"new-report-v2");

    let CoreEvent::TrashListed { items, .. } = runtime.execute(CoreCommand::ListTrash {
        session_id: actor.clone(),
    })?
    else {
        return Err("expected TrashListed event".into());
    };
    let trashed = items.first().ok_or("expected trashed item")?;
    assert_eq!(trashed.id, *replaced_id);
    assert_eq!(trashed.reason, TrashReason::OverwrittenByCopy);
    assert_eq!(trashed.original_relative_path, "dst/report.txt");

    let restored = runtime.execute(CoreCommand::RestoreFromTrash {
        session_id: actor,
        item_ids: vec![replaced_id.clone()],
        conflict_resolution: Some(ConflictResolution {
            policy: ConflictPolicy::Overwrite,
            apply_to_all: false,
        }),
    })?;
    assert!(matches!(restored, CoreEvent::TrashRestored { .. }));
    assert_eq!(read_file(&runtime, "dst/report.txt")?, b"old-report-v1");

    let observer_events = runtime.sessions_mut().drain_events(&observer)?;
    assert!(observer_events.iter().any(|event| matches!(
        event,
        SessionEvent::FsChanged(change) if change.kind == FsChangeKind::Copied
    )));
    assert!(observer_events.iter().any(|event| matches!(
        event,
        SessionEvent::FsChanged(change) if change.kind == FsChangeKind::RestoredFromTrash
    )));
    Ok(())
}

#[test]
fn copy_skip_and_move_rename_honor_explicit_policies() -> TestResult {
    let temp = TempTestDir::create("skip-rename")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let actor = SessionId::new("agent-2")?;

    setup_src_dst(&mut runtime, &actor)?;
    write_file(&runtime, "src/report.txt", b"new-report-v2")?;
    write_file(&runtime, "dst/report.txt", b"old-report-v1")?;

    let CoreEvent::TransferCompleted {
        entries: skip_entries,
        ..
    } = runtime.execute(CoreCommand::CopyEntries {
        session_id: actor.clone(),
        sources: vec![String::from("src/report.txt")],
        destination_dir: String::from("dst"),
        conflict_resolution: Some(ConflictResolution {
            policy: ConflictPolicy::Skip,
            apply_to_all: false,
        }),
    })?
    else {
        return Err("expected TransferCompleted for Skip".into());
    };
    assert!(matches!(
        skip_entries.first(),
        Some(TransferEntryOutcome::Skipped { .. })
    ));
    assert_eq!(read_file(&runtime, "dst/report.txt")?, b"old-report-v1");

    let CoreEvent::TransferCompleted {
        operation: move_op,
        entries: move_entries,
        ..
    } = runtime.execute(CoreCommand::MoveEntries {
        session_id: actor,
        sources: vec![String::from("src/report.txt")],
        destination_dir: String::from("dst"),
        conflict_resolution: Some(ConflictResolution {
            policy: ConflictPolicy::Rename,
            apply_to_all: false,
        }),
    })?
    else {
        return Err("expected TransferCompleted for Rename move".into());
    };
    assert_eq!(move_op, ConflictOperation::Move);
    let Some(TransferEntryOutcome::Moved { report, .. }) = move_entries.first() else {
        return Err("expected Moved outcome".into());
    };
    assert_eq!(report.destination_relative_path, "dst/report (1).txt");
    assert_eq!(read_file(&runtime, "dst/report (1).txt")?, b"new-report-v2");
    assert!(!temp.path().join("src/report.txt").exists());
    Ok(())
}

#[test]
fn interactive_conflict_pause_enforces_session_ownership_and_step_resume() -> TestResult {
    let temp = TempTestDir::create("interactive-step")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let owner = SessionId::new("pc-tab-1")?;
    let other = SessionId::new("pc-tab-2")?;

    setup_src_dst(&mut runtime, &owner)?;
    write_file(&runtime, "src/clean.txt", b"clean")?;
    write_file(&runtime, "src/a.txt", b"src-a")?;
    write_file(&runtime, "src/b.txt", b"src-b")?;
    write_file(&runtime, "dst/a.txt", b"dst-a")?;
    write_file(&runtime, "dst/b.txt", b"dst-b")?;

    let CoreEvent::ConflictRequired {
        conflict_id: first_id,
        prompt: first_prompt,
        completed_count,
        remaining_items,
        ..
    } = runtime.execute(CoreCommand::CopyEntries {
        session_id: owner.clone(),
        sources: vec![
            String::from("src/clean.txt"),
            String::from("src/a.txt"),
            String::from("src/b.txt"),
        ],
        destination_dir: String::from("dst"),
        conflict_resolution: None,
    })?
    else {
        return Err("expected first ConflictRequired".into());
    };
    assert_eq!(completed_count, 1);
    assert_eq!(remaining_items, 2);
    assert_eq!(first_prompt.destination_relative_path, "dst/a.txt");
    assert_eq!(first_prompt.suggested_rename_relative_path, "dst/a (1).txt");

    let unauthorized = runtime.execute(CoreCommand::ResolveConflict {
        session_id: other,
        conflict_id: first_id.clone(),
        resolution: ConflictResolution {
            policy: ConflictPolicy::Skip,
            apply_to_all: false,
        },
    });
    assert!(matches!(
        unauthorized,
        Err(ZeexError::PermissionDenied { .. })
    ));

    let CoreEvent::ConflictRequired {
        conflict_id: second_id,
        prompt: second_prompt,
        completed_count: second_completed,
        remaining_items: second_remaining,
        ..
    } = runtime.execute(CoreCommand::ResolveConflict {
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
    assert_ne!(first_id, second_id);
    assert_eq!(second_completed, 2);
    assert_eq!(second_remaining, 1);
    assert_eq!(second_prompt.destination_relative_path, "dst/b.txt");

    let CoreEvent::TransferCompleted { entries, .. } =
        runtime.execute(CoreCommand::ResolveConflict {
            session_id: owner,
            conflict_id: second_id,
            resolution: ConflictResolution {
                policy: ConflictPolicy::Rename,
                apply_to_all: false,
            },
        })?
    else {
        return Err("expected TransferCompleted after second resolution".into());
    };
    assert_eq!(entries.len(), 3);
    assert_eq!(runtime.pending_conflict_count(), 0);
    assert_eq!(read_file(&runtime, "dst/clean.txt")?, b"clean");
    assert_eq!(read_file(&runtime, "dst/a.txt")?, b"dst-a");
    assert_eq!(read_file(&runtime, "dst/b (1).txt")?, b"src-b");
    Ok(())
}

#[test]
fn interactive_conflict_supports_cancel_and_apply_to_all_overwrite() -> TestResult {
    let temp = TempTestDir::create("interactive-cancel-all")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let owner = SessionId::new("pc-tab-1")?;

    setup_src_dst(&mut runtime, &owner)?;
    write_file(&runtime, "src/a.txt", b"src-a")?;
    write_file(&runtime, "src/b.txt", b"src-b")?;
    write_file(&runtime, "dst/a.txt", b"dst-a")?;
    write_file(&runtime, "dst/b.txt", b"dst-b")?;

    let CoreEvent::ConflictRequired {
        conflict_id: cancel_id,
        ..
    } = runtime.execute(CoreCommand::CopyEntries {
        session_id: owner.clone(),
        sources: vec![String::from("src/a.txt"), String::from("src/b.txt")],
        destination_dir: String::from("dst"),
        conflict_resolution: None,
    })?
    else {
        return Err("expected ConflictRequired before cancel".into());
    };
    let cancelled = runtime.execute(CoreCommand::CancelConflict {
        session_id: owner.clone(),
        conflict_id: cancel_id.clone(),
    })?;
    assert_eq!(
        cancelled,
        CoreEvent::ConflictCancelled {
            session_id: owner.clone(),
            conflict_id: cancel_id,
            operation: ConflictOperation::Copy,
            completed_count: 0,
            cancelled_items: 2,
        }
    );
    assert_eq!(runtime.pending_conflict_count(), 0);
    assert_eq!(read_file(&runtime, "dst/a.txt")?, b"dst-a");

    let CoreEvent::ConflictRequired {
        conflict_id: apply_all_id,
        ..
    } = runtime.execute(CoreCommand::CopyEntries {
        session_id: owner.clone(),
        sources: vec![String::from("src/a.txt"), String::from("src/b.txt")],
        destination_dir: String::from("dst"),
        conflict_resolution: None,
    })?
    else {
        return Err("expected ConflictRequired before apply_to_all".into());
    };
    let CoreEvent::TransferCompleted {
        applied_to_all_policy,
        entries,
        ..
    } = runtime.execute(CoreCommand::ResolveConflict {
        session_id: owner,
        conflict_id: apply_all_id,
        resolution: ConflictResolution {
            policy: ConflictPolicy::Overwrite,
            apply_to_all: true,
        },
    })?
    else {
        return Err("expected TransferCompleted after apply_to_all".into());
    };
    assert_eq!(applied_to_all_policy, Some(ConflictPolicy::Overwrite));
    assert_eq!(entries.len(), 2);
    assert_eq!(read_file(&runtime, "dst/a.txt")?, b"src-a");
    assert_eq!(read_file(&runtime, "dst/b.txt")?, b"src-b");
    assert_eq!(runtime.root().list_trash()?.len(), 2);
    Ok(())
}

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
