#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder, SamplingFactor};
use png::{BitDepth, ColorType as PngColorType, Compression, Encoder as PngEncoder};
use zeex_core::{
    ClientKind, ClipboardMode, ConflictOperation, ConflictPolicy, ConflictResolution, CoreCommand,
    CoreEvent, CoreRuntime, ExifOrientation, FsChangeKind, INTERNAL_TEMP_DIR_NAME, ImageFormat,
    ImagePreview, JpegRotationMode, LOCAL_RUNTIME_STATE_FILE_NAME, PcAccessTransportSettings,
    PreviewRequest, RestoreEntryOutcome, RotationDirection, SessionEvent, SessionId,
    StorageEntryKind, TransferEntryOutcome, TransportSecurityMode, TrashReason, ZeexError,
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
    assert!(
        entries
            .iter()
            .all(|entry| entry.name != INTERNAL_TEMP_DIR_NAME)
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

fn encode_test_jpeg_quadrants(width: u16, height: u16) -> Result<Vec<u8>, Box<dyn Error>> {
    let w = usize::from(width);
    let h = usize::from(height);
    let mut pixels = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        for col in 0..w {
            let color = match (row < h / 2, col < w / 2) {
                (true, true) => [220_u8, 30, 30],
                (true, false) => [30_u8, 220, 30],
                (false, true) => [30_u8, 30, 220],
                (false, false) => [230_u8, 220, 40],
            };
            pixels.extend_from_slice(&color);
        }
    }
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new(&mut out, 88);
    encoder.set_sampling_factor(SamplingFactor::F_1_1);
    encoder.encode(&pixels, width, height, JpegColorType::Rgb)?;
    Ok(out)
}

fn encode_test_png_rgba(width: u32, height: u32, seed: u8) -> Result<Vec<u8>, Box<dyn Error>> {
    let w = usize::try_from(width)?;
    let h = usize::try_from(height)?;
    let mut pixels = Vec::with_capacity(w * h * 4);
    for row in 0..h {
        for col in 0..w {
            let red = u8::try_from((col * 9 + row * 5 + usize::from(seed)) % 256)?;
            let green = u8::try_from((row * 13 + col * 3 + 29) % 256)?;
            let blue = u8::try_from((col * 4 + row * 7 + 71) % 256)?;
            let alpha = u8::try_from(180 + ((col + row) % 75))?;
            pixels.extend_from_slice(&[red, green, blue, alpha]);
        }
    }
    let mut out = Vec::new();
    {
        let mut encoder = PngEncoder::new(&mut out, width, height);
        encoder.set_color(PngColorType::Rgba);
        encoder.set_depth(BitDepth::Eight);
        encoder.set_compression(Compression::Fast);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&pixels)?;
    }
    Ok(out)
}

fn assert_observer_received_modified(
    runtime: &mut CoreRuntime,
    observer: &SessionId,
    origin: &SessionId,
    expected_path: &str,
    expected_parent: &str,
) -> TestResult {
    let observer_events = runtime.sessions_mut().drain_events(observer)?;
    assert!(observer_events.iter().any(|event| matches!(
        event,
        SessionEvent::FsChanged(change)
            if change.kind == FsChangeKind::Modified
                && change.origin_session_id == *origin
                && change.affected_paths == vec![expected_path.to_owned()]
                && change.parent_directories == vec![expected_parent.to_owned()]
    )));
    Ok(())
}

fn verify_reverse_jpeg_and_png_rotations(
    runtime: &mut CoreRuntime,
    pc_session: &SessionId,
    android_observer: &SessionId,
    initial_preview: &ImagePreview,
) -> TestResult {
    let CoreEvent::ImageRotated {
        report: back_report,
        ..
    } = runtime.execute(CoreCommand::RotateImage {
        session_id: pc_session.clone(),
        path: String::from("album/photo.jpg"),
        direction: RotationDirection::Left90,
    })?
    else {
        return Err("expected reverse ImageRotated event".into());
    };
    assert_eq!((back_report.width, back_report.height), (64, 32));
    let CoreEvent::ImagePreviewLoaded {
        preview: restored_preview,
        ..
    } = runtime.execute(CoreCommand::LoadImagePreview {
        session_id: android_observer.clone(),
        path: String::from("album/photo.jpg"),
        request: PreviewRequest::new(32, 32),
    })?
    else {
        return Err("expected restored ImagePreviewLoaded event".into());
    };
    assert_eq!(restored_preview.rgba_bytes, initial_preview.rgba_bytes);

    for _ in 0..4 {
        let _ = runtime.execute(CoreCommand::RotateImage {
            session_id: pc_session.clone(),
            path: String::from("album/sprite.png"),
            direction: RotationDirection::Left90,
        })?;
    }
    let png_observer_events = runtime.sessions_mut().drain_events(android_observer)?;
    let png_mod_count = png_observer_events
        .iter()
        .filter(|event| {
            matches!(
                event,
                SessionEvent::FsChanged(change)
                    if change.kind == FsChangeKind::Modified
                        && change.affected_paths == vec![String::from("album/sprite.png")]
            )
        })
        .count();
    assert_eq!(png_mod_count, 4);
    assert_eq!(
        runtime
            .image_engine()
            .decode_preview(
                runtime.root(),
                "album/sprite.png",
                PreviewRequest::new(36, 20),
            )?
            .width,
        36
    );
    Ok(())
}

fn verify_initial_jpeg_inspect_and_cached_preview(
    runtime: &mut CoreRuntime,
    pc_session: &SessionId,
    android_observer: &SessionId,
) -> Result<ImagePreview, Box<dyn Error>> {
    let CoreEvent::ImageInspected { metadata, .. } =
        runtime.execute(CoreCommand::InspectImage {
            session_id: pc_session.clone(),
            path: String::from("album/photo.jpg"),
        })?
    else {
        return Err("expected ImageInspected event".into());
    };
    assert_eq!(metadata.format, ImageFormat::Jpeg);
    assert_eq!((metadata.display_width, metadata.display_height), (64, 32));
    assert_eq!(metadata.orientation, ExifOrientation::Normal);

    let CoreEvent::ImagePreviewLoaded {
        relative_path,
        preview: initial_preview,
        cache_hit: first_hit,
        ..
    } = runtime.execute(CoreCommand::LoadImagePreview {
        session_id: pc_session.clone(),
        path: String::from("album/photo.jpg"),
        request: PreviewRequest::new(32, 32),
    })?
    else {
        return Err("expected ImagePreviewLoaded event".into());
    };
    assert_eq!(relative_path, "album/photo.jpg");
    assert!(!first_hit);
    assert_eq!((initial_preview.width, initial_preview.height), (32, 16));
    assert_eq!(initial_preview.rgba_bytes.len(), 32 * 16 * 4);

    let decoded_preview: ImagePreview =
        serde_json::from_str(&serde_json::to_string(&initial_preview)?)?;
    assert_eq!(decoded_preview, initial_preview);

    let CoreEvent::ImagePreviewLoaded {
        preview: cached_preview,
        cache_hit: second_hit,
        ..
    } = runtime.execute(CoreCommand::LoadImagePreview {
        session_id: android_observer.clone(),
        path: String::from("album/photo.jpg"),
        request: PreviewRequest::new(32, 32),
    })?
    else {
        return Err("expected cached ImagePreviewLoaded event".into());
    };
    assert!(second_hit);
    assert_eq!(cached_preview, initial_preview);
    Ok(initial_preview)
}

#[test]
fn image_commands_downsample_cache_rotate_broadcast_modified_and_preserve_reversibility()
-> TestResult {
    let temp = TempTestDir::create("image-runtime-broadcast")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let pc_session = SessionId::new("pc-editor")?;
    let android_observer = SessionId::new("android-observer")?;
    let _ = runtime
        .sessions_mut()
        .create_session(android_observer.clone(), ClientKind::Android)?;

    runtime.execute(CoreCommand::CreateDirectory {
        session_id: pc_session.clone(),
        path: String::from("album"),
    })?;
    write_file(
        &runtime,
        "album/photo.jpg",
        &encode_test_jpeg_quadrants(64, 32)?,
    )?;
    write_file(
        &runtime,
        "album/sprite.png",
        &encode_test_png_rgba(36, 20, 11)?,
    )?;
    let _ = runtime.sessions_mut().drain_events(&android_observer)?;

    let initial_preview = verify_initial_jpeg_inspect_and_cached_preview(
        &mut runtime,
        &pc_session,
        &android_observer,
    )?;

    let CoreEvent::ImageRotated { report, .. } = runtime.execute(CoreCommand::RotateImage {
        session_id: pc_session.clone(),
        path: String::from("album/photo.jpg"),
        direction: RotationDirection::Right90,
    })?
    else {
        return Err("expected ImageRotated event".into());
    };
    assert_eq!(report.format, ImageFormat::Jpeg);
    assert_eq!(
        report.jpeg_rotation_mode,
        Some(JpegRotationMode::LosslessDct)
    );
    assert_eq!((report.width, report.height), (32, 64));
    assert_eq!(report.invalidated_cache_entries, 1);
    assert_ne!(report.revision, initial_preview.revision);

    assert_observer_received_modified(
        &mut runtime,
        &android_observer,
        &pc_session,
        "album/photo.jpg",
        "album",
    )?;

    let CoreEvent::ImagePreviewLoaded {
        preview: rotated_preview,
        cache_hit: after_rotate_hit,
        ..
    } = runtime.execute(CoreCommand::LoadImagePreview {
        session_id: android_observer.clone(),
        path: String::from("album/photo.jpg"),
        request: PreviewRequest::new(32, 32),
    })?
    else {
        return Err("expected post-rotation ImagePreviewLoaded event".into());
    };
    assert!(!after_rotate_hit);
    assert_eq!((rotated_preview.width, rotated_preview.height), (16, 32));
    assert_eq!(rotated_preview.revision, report.revision);
    assert_ne!(rotated_preview.rgba_bytes, initial_preview.rgba_bytes);

    verify_reverse_jpeg_and_png_rotations(
        &mut runtime,
        &pc_session,
        &android_observer,
        &initial_preview,
    )
}

fn load_preview_expect_miss(
    runtime: &mut CoreRuntime,
    session_id: &SessionId,
    path: &str,
) -> Result<ImagePreview, Box<dyn Error>> {
    let CoreEvent::ImagePreviewLoaded {
        preview, cache_hit, ..
    } = runtime.execute(CoreCommand::LoadImagePreview {
        session_id: session_id.clone(),
        path: path.to_owned(),
        request: PreviewRequest::new(24, 24),
    })?
    else {
        return Err("expected ImagePreviewLoaded".into());
    };
    assert!(!cache_hit);
    Ok(preview)
}

#[test]
fn fs_mutations_through_core_runtime_invalidate_cached_image_previews() -> TestResult {
    let temp = TempTestDir::create("image-cache-fs-invalidation")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let actor = SessionId::new("actor")?;

    for dir in ["src", "dst", "folder"] {
        runtime.execute(CoreCommand::CreateDirectory {
            session_id: actor.clone(),
            path: String::from(dir),
        })?;
    }
    let png_v1 = encode_test_png_rgba(24, 16, 10)?;
    let png_v2 = encode_test_png_rgba(24, 16, 120)?;
    write_file(&runtime, "src/item.png", &png_v2)?;
    write_file(&runtime, "dst/item.png", &png_v1)?;
    write_file(&runtime, "folder/nested.png", &png_v1)?;

    let before_overwrite = load_preview_expect_miss(&mut runtime, &actor, "dst/item.png")?;
    let _ = load_preview_expect_miss(&mut runtime, &actor, "folder/nested.png")?;
    assert_eq!(runtime.image_engine().cache_stats()?.entries, 2);

    let CoreEvent::TransferCompleted { entries, .. } =
        runtime.execute(CoreCommand::CopyEntries {
            session_id: actor.clone(),
            sources: vec![String::from("src/item.png")],
            destination_dir: String::from("dst"),
            conflict_resolution: Some(ConflictResolution {
                policy: ConflictPolicy::Overwrite,
                apply_to_all: false,
            }),
        })?
    else {
        return Err("expected TransferCompleted overwrite".into());
    };
    let Some(TransferEntryOutcome::Copied {
        overwritten_trash_item_id: Some(replaced_id),
        ..
    }) = entries.first()
    else {
        return Err("expected overwritten trash id".into());
    };
    assert_eq!(runtime.image_engine().cache_stats()?.entries, 1);

    let after_overwrite = load_preview_expect_miss(&mut runtime, &actor, "dst/item.png")?;
    assert_ne!(after_overwrite.rgba_bytes, before_overwrite.rgba_bytes);

    let _ = runtime.execute(CoreCommand::RenameEntry {
        session_id: actor.clone(),
        from_path: String::from("folder"),
        to_path: String::from("renamed"),
    })?;
    assert_eq!(runtime.image_engine().cache_stats()?.entries, 1);

    let _ = runtime.execute(CoreCommand::RestoreFromTrash {
        session_id: actor.clone(),
        item_ids: vec![replaced_id.clone()],
        conflict_resolution: Some(ConflictResolution {
            policy: ConflictPolicy::Overwrite,
            apply_to_all: false,
        }),
    })?;
    assert_eq!(runtime.image_engine().cache_stats()?.entries, 0);

    let after_restore = load_preview_expect_miss(&mut runtime, &actor, "dst/item.png")?;
    assert_eq!(after_restore.rgba_bytes, before_overwrite.rgba_bytes);

    let _ = runtime.execute(CoreCommand::MoveToTrash {
        session_id: actor,
        paths: vec![String::from("dst/item.png")],
    })?;
    assert_eq!(runtime.image_engine().cache_stats()?.entries, 0);
    Ok(())
}
