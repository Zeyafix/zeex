use zeex_core::{
    ClientKind, ConflictOperation, ConflictPolicy, ConflictResolution, CoreCommand, CoreEvent,
    CoreRuntime, FsChangeKind, SessionEvent, SessionId, TransferEntryOutcome, TrashReason,
    ZeexError,
};

use crate::support::{TempTestDir, TestResult, read_file, setup_src_dst, write_file};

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

    runtime.sessions_mut().navigate_to(&observer, "dst")?;
    runtime
        .sessions_mut()
        .select_only(&observer, "dst/report.txt")?;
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
    let snapshot = runtime.sessions().session_snapshot(&observer)?;
    assert_eq!(
        snapshot.tabs.first().ok_or("tab")?.selection.selected_paths,
        Vec::<String>::new()
    );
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
    let owner = SessionId::new("pc-client-1")?;
    let other = SessionId::new("pc-client-2")?;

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
    let owner = SessionId::new("pc-client-1")?;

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
