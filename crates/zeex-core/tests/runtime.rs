#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder, SamplingFactor};
use png::{BitDepth, ColorType as PngColorType, Compression, Encoder as PngEncoder};
use zeex_core::{
    ClientKind, ClipboardMode, ConflictActualState, ConflictOperation, ConflictPolicy,
    ConflictResolution, CoreCommand, CoreEvent, CoreRuntime, DEFAULT_MAX_EDITABLE_TEXT_BYTES,
    ExifOrientation, FsChangeKind, INTERNAL_TEMP_DIR_NAME, ImageFormat, ImagePreview,
    JpegRotationMode, LOCAL_RUNTIME_STATE_FILE_NAME, LineEndingStyle,
    MAX_EDITABLE_TEXT_BYTES_LIMIT, MAX_OPEN_TEXT_MEMORY_BYTES, MAX_RUNTIME_STATE_BYTES,
    MAX_TEXT_WINDOW_BYTES, OpenedTextDocument, PcAccessTransportSettings, PreviewRequest,
    RestoreEntryOutcome, RotationDirection, SessionEvent, SessionId, StorageEntryKind,
    TextDocumentSaveMode, TransferEntryOutcome, TransportSecurityMode, TrashReason, UTF8_BOM,
    ZeexError,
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
    if cfg!(target_os = "android") {
        return Ok(PathBuf::from("."));
    }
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
    assert!(matches!(
        runtime.execute(CoreCommand::OpenTextDocument {
            session_id: session.clone(),
            path: String::from("note.md"),
            max_editable_bytes: None,
            window_bytes: None,
        }),
        Err(ZeexError::UnsupportedTextExtension { .. })
    ));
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

fn range_command(
    session: &SessionId,
    tab: &zeex_core::TabId,
    path: &str,
    offset: u32,
    limit: u32,
    revision: Option<&str>,
) -> CoreCommand {
    CoreCommand::ListDirectoryRange {
        session_id: session.clone(),
        tab_id: tab.clone(),
        path: path.into(),
        range: zeex_core::DirectoryRange {
            offset,
            limit,
            revision: revision.map(String::from),
        },
    }
}

fn read_page(
    runtime: &mut CoreRuntime,
    command: CoreCommand,
) -> Result<zeex_core::DirectoryPage, Box<dyn Error>> {
    let CoreEvent::DirectoryRangeListed { page, .. } = runtime.execute(command)? else {
        return Err("missing directory page".into());
    };
    Ok(page)
}

#[test]
fn pages_match_full_listing_including_directories_unicode_and_selection_across_ranges() -> TestResult
{
    let temp = TempTestDir::create("pages")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let id = SessionId::new("phone")?;
    let tab = runtime
        .sessions_mut()
        .create_session(id.clone(), ClientKind::Android)?
        .active_tab_id;
    let first = || range_command(&id, &tab, "", 0, 23, None);
    let empty = read_page(&mut runtime, first())?;
    assert_eq!((empty.total, empty.next_offset), (0, None));
    for i in 0..513 {
        fs::write(temp.path().join(format!("a-{i}.txt")), b"abc")?;
    }
    for name in ["Zoo", "äpfel", "Äther", "файлы", "東京", &"x".repeat(148)] {
        fs::create_dir(temp.path().join(name))?;
    }
    let full = runtime.root().list_directory("")?;
    let mut page = read_page(&mut runtime, first())?;
    assert_eq!(page.total as usize, full.len());
    let rev = page.revision.clone();
    let range = |offset| range_command(&id, &tab, "", offset, 23, Some(&rev));
    let mut rows = Vec::new();
    loop {
        assert_eq!(page.revision, rev);
        assert_eq!(page.offset as usize, rows.len());
        rows.extend(page.entries);
        let Some(offset) = page.next_offset else {
            break;
        };
        page = read_page(&mut runtime, range(offset))?;
    }
    assert_eq!(rows, full);
    for offset in [500, 0, 100, 23] {
        let page = read_page(&mut runtime, range(offset))?;
        assert_eq!(
            page.entries,
            full.iter()
                .skip(offset as usize)
                .take(23)
                .cloned()
                .collect::<Vec<_>>()
        );
    }
    let paths = ["a-1.txt", "a-90.txt"];
    runtime.sessions_mut().select_many(&id, paths)?;
    runtime.execute(CoreCommand::CreateFile {
        session_id: id.clone(),
        path: "a-0-new.txt".into(),
    })?;
    assert!(matches!(
        runtime.execute(range(0)),
        Err(ZeexError::StaleDirectory { .. })
    ));
    read_page(&mut runtime, first())?;
    let snapshot = runtime.sessions().session_snapshot(&id)?;
    assert_eq!(
        snapshot.tabs.first().ok_or("tab")?.selection.selected_paths,
        paths
    );
    assert_eq!(
        runtime.sessions_mut().select_all(&id)?.selected_paths.len(),
        full.len() + 1
    );
    assert_eq!(
        runtime.sessions_mut().clear_selection(&id)?.selected_paths,
        Vec::<String>::new()
    );
    Ok(())
}

#[test]
fn ranges_reject_invalid_limits_foreign_tabs_and_obsolete_navigation() -> TestResult {
    let temp = TempTestDir::create("ranges")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    runtime.root().create_directory("nested")?;
    let id = SessionId::new("reader")?;
    let tab = runtime.register_pc_session(id.clone())?.active_tab_id;
    let other = SessionId::new("observer")?;
    runtime.register_pc_session(other.clone())?;
    for (offset, limit) in [(0, 0), (0, zeex_core::MAX_DIRECTORY_ROWS + 1), (1, 1)] {
        assert!(matches!(
            runtime.execute(range_command(&id, &tab, "", offset, limit, None)),
            Err(ZeexError::InvalidDirectoryRange { .. })
        ));
    }
    assert!(
        runtime
            .execute(range_command(&id, &tab, "../", 0, 1, None))
            .is_err()
    );
    assert!(
        runtime
            .execute(range_command(&other, &tab, "", 0, 1, None))
            .is_err()
    );
    let page = read_page(&mut runtime, range_command(&id, &tab, "", 0, 1, None))?;
    let rev = Some(page.revision.as_str());
    assert!(matches!(
        runtime.execute(range_command(&id, &tab, "", u32::MAX, 1, rev)),
        Err(ZeexError::InvalidDirectoryRange { .. })
    ));
    let second = runtime.sessions_mut().open_tab(&id, "")?.tab_id;
    assert!(matches!(
        runtime.execute(range_command(&id, &second, "", 0, 1, rev)),
        Err(ZeexError::StaleDirectory { .. })
    ));
    let repeat = || range_command(&id, &tab, "", 0, 1, rev);
    assert_eq!(read_page(&mut runtime, repeat())?, page);
    runtime.sessions_mut().switch_tab(&id, &tab)?;
    runtime.sessions_mut().navigate_to(&id, "nested")?;
    runtime.sessions_mut().navigate_up(&id)?;
    assert!(matches!(
        runtime.execute(repeat()),
        Err(ZeexError::StaleDirectory { .. })
    ));
    runtime.sessions_mut().close_tab(&id, &tab)?;
    assert!(matches!(
        runtime.execute(repeat()),
        Err(ZeexError::NotFound { .. })
    ));
    Ok(())
}

#[test]
fn remote_rename_trash_and_restore_expire_pages_without_retargeting_selection() -> TestResult {
    let temp = TempTestDir::create("stale")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    runtime.root().create_directory("work")?;
    runtime.root().create_file("work/before")?;
    let reader = SessionId::new("reader")?;
    let tab = runtime.register_pc_session(reader.clone())?.active_tab_id;
    runtime.sessions_mut().navigate_to(&reader, "work")?;
    let actor = SessionId::new("actor")?;
    runtime.register_pc_session(actor.clone())?;
    runtime.sessions_mut().select_only(&reader, "work/before")?;
    let first = || range_command(&reader, &tab, "work", 0, 1, None);
    let stale = |runtime: &mut CoreRuntime, rev: &str| {
        assert!(matches!(
            runtime.execute(range_command(&reader, &tab, "work", 0, 1, Some(rev))),
            Err(ZeexError::StaleDirectory { .. })
        ));
    };
    let page = read_page(&mut runtime, first())?;
    runtime.execute(CoreCommand::RenameEntry {
        session_id: actor.clone(),
        from_path: "work/before".into(),
        to_path: "work/after".into(),
    })?;
    stale(&mut runtime, &page.revision);
    assert_eq!(
        runtime
            .sessions()
            .session_snapshot(&reader)?
            .tabs
            .first()
            .ok_or("tab")?
            .selection
            .selected_paths,
        ["work/after"]
    );
    let page = read_page(&mut runtime, first())?;
    let CoreEvent::TrashItemsMoved { items, .. } = runtime.execute(CoreCommand::MoveToTrash {
        session_id: actor.clone(),
        paths: vec!["work/after".into()],
    })?
    else {
        return Err("trash".into());
    };
    stale(&mut runtime, &page.revision);
    let page = read_page(&mut runtime, first())?;
    assert_eq!(page.total, 0);
    runtime.execute(CoreCommand::RestoreFromTrash {
        session_id: actor,
        item_ids: items.into_iter().map(|item| item.id).collect(),
        conflict_resolution: None,
    })?;
    stale(&mut runtime, &page.revision);
    assert_eq!(read_page(&mut runtime, first())?.total, 1);
    assert_eq!(
        runtime
            .sessions()
            .session_snapshot(&reader)?
            .tabs
            .first()
            .ok_or("tab")?
            .selection
            .selected_paths,
        Vec::<String>::new()
    );
    Ok(())
}

#[test]
fn evicted_pages_require_refresh_and_recent_tabs_keep_their_index() -> TestResult {
    let temp = TempTestDir::create("eviction")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let id = SessionId::new("reader")?;
    let first = runtime.register_pc_session(id.clone())?.active_tab_id;
    let mut tabs = Vec::new();
    for _ in 0..8 {
        let tab = runtime.sessions_mut().open_tab(&id, "")?.tab_id;
        let page = read_page(&mut runtime, range_command(&id, &tab, "", 0, 1, None))?;
        tabs.push(range_command(&id, &tab, "", 0, 1, Some(&page.revision)));
    }
    let recent = tabs.first().ok_or("first tab")?.clone();
    read_page(&mut runtime, recent.clone())?;
    read_page(&mut runtime, range_command(&id, &first, "", 0, 1, None))?;
    let expired = tabs.get(1).ok_or("second tab")?.clone();
    assert!(matches!(
        runtime.execute(expired),
        Err(ZeexError::StaleDirectory { .. })
    ));
    read_page(&mut runtime, recent)?;
    assert_eq!(
        runtime.sessions().directory_listing_stats().indexes_built,
        9
    );
    Ok(())
}

#[test]
fn cancelled_directory_scan_stops_between_entries_and_can_be_retried() -> TestResult {
    let temp = TempTestDir::create("interrupted-scan")?;
    for i in 0..128 {
        fs::write(temp.path().join(format!("file-{i}")), b"")?;
    }
    let mut runtime = CoreRuntime::open(temp.path())?;
    let id = SessionId::new("reader")?;
    let tab = runtime.register_pc_session(id.clone())?.active_tab_id;
    let read = runtime.sessions_mut().begin_directory_read(
        id.clone(),
        tab.clone(),
        String::new(),
        zeex_core::DirectoryRange {
            offset: 0,
            limit: 1,
            revision: None,
        },
    )?;
    let checks = std::cell::Cell::new(0);
    let result = read.run(|| {
        checks.set(checks.get() + 1);
        checks.get() == 8
    });
    assert!(matches!(result, Err(ZeexError::StaleDirectory { .. })));
    assert_eq!(checks.get(), 8);
    assert_eq!(
        runtime.sessions().directory_listing_stats().indexes_built,
        0
    );
    let page = read_page(&mut runtime, range_command(&id, &tab, "", 0, 1, None))?;
    assert_eq!(page.total, 128);
    assert_eq!(
        runtime.sessions().directory_listing_stats().indexes_built,
        1
    );
    Ok(())
}

#[test]
fn obsolete_reads_cannot_publish_after_navigation_mutation_close_or_disconnect() -> TestResult {
    let temp = TempTestDir::create("late-directory")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    runtime.root().create_directory("sub")?;
    let id = SessionId::new("reader")?;
    let tab = runtime.register_pc_session(id.clone())?.active_tab_id;
    let begin = |runtime: &mut CoreRuntime| {
        runtime.sessions_mut().begin_directory_read(
            id.clone(),
            tab.clone(),
            String::new(),
            zeex_core::DirectoryRange {
                offset: 0,
                limit: 1,
                revision: None,
            },
        )
    };
    let reject = |runtime: &mut CoreRuntime, result| {
        assert!(matches!(
            runtime.sessions_mut().finish_directory_read(result),
            Err(ZeexError::StaleDirectory { .. })
        ));
    };

    let superseded = begin(&mut runtime)?;
    let navigating = begin(&mut runtime)?;
    assert!(matches!(
        superseded.run(|| false),
        Err(ZeexError::StaleDirectory { .. })
    ));
    let result = navigating.run(|| false)?;
    runtime.sessions_mut().navigate_to(&id, "sub")?;
    runtime.sessions_mut().navigate_up(&id)?;
    reject(&mut runtime, result);

    let result = begin(&mut runtime)?.run(|| false)?;
    runtime.execute(CoreCommand::CreateFile {
        session_id: SessionId::new("writer")?,
        path: "file".into(),
    })?;
    reject(&mut runtime, result);
    let result = begin(&mut runtime)?.run(|| false)?;
    let second = runtime.sessions_mut().open_tab(&id, "")?.tab_id;
    runtime.sessions_mut().close_tab(&id, &tab)?;
    reject(&mut runtime, result);

    let result = runtime
        .sessions_mut()
        .begin_directory_read(
            id.clone(),
            second,
            String::new(),
            zeex_core::DirectoryRange {
                offset: 0,
                limit: 1,
                revision: None,
            },
        )?
        .run(|| false)?;
    runtime.close_session(&id)?;
    runtime.register_pc_session(id)?;
    reject(&mut runtime, result);
    assert_eq!(
        runtime
            .sessions()
            .directory_listing_stats()
            .rows_materialized,
        0
    );
    Ok(())
}

#[test]
fn paged_listing_matches_full_listing_across_multiple_buffers_unicode_hidden_and_symlinks()
-> TestResult {
    let temp = TempTestDir::create("multi-buffer-pages")?;
    fs::create_dir(temp.path().join(INTERNAL_TEMP_DIR_NAME))?;
    fs::create_dir(temp.path().join(zeex_core::INTERNAL_TRASH_DIR_NAME))?;
    fs::create_dir(temp.path().join("nested"))?;
    fs::create_dir(temp.path().join("nested").join(INTERNAL_TEMP_DIR_NAME))?;
    fs::create_dir(
        temp.path()
            .join("nested")
            .join(zeex_core::INTERNAL_TRASH_DIR_NAME),
    )?;

    let prefixes = [
        "alpha",
        "Report_Mix",
        "Фото",
        "Документ",
        "東京_file",
        "Äpfel",
        "äpfel",
        "straße",
    ];
    for i in 0..1_200 {
        let prefix = prefixes.get(i % prefixes.len()).ok_or("missing prefix")?;
        if i % 25 == 0 {
            fs::create_dir(temp.path().join(format!("{prefix}_{i:04}_dir")))?;
        } else {
            fs::write(temp.path().join(format!("{prefix}_{i:04}.txt")), b"z")?;
        }
    }
    fs::write(temp.path().join("shared-prefix-0123456789-A.txt"), b"a")?;
    fs::write(temp.path().join("shared-prefix-0123456789-a.txt"), b"b")?;

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(temp.path().join("nested"), temp.path().join("link-to-dir"))?;
    }

    let mut runtime = CoreRuntime::open(temp.path())?;
    let id = SessionId::new("traversal")?;
    let tab = runtime.register_pc_session(id.clone())?.active_tab_id;

    for target_dir in ["", "nested"] {
        if !target_dir.is_empty() {
            runtime.sessions_mut().navigate_to(&id, target_dir)?;
        }
        let full = runtime.root().list_directory(target_dir)?;
        let mut page = read_page(
            &mut runtime,
            range_command(&id, &tab, target_dir, 0, 128, None),
        )?;
        assert_eq!(page.total as usize, full.len());
        let rev = page.revision.clone();
        let mut collected = Vec::with_capacity(full.len());
        loop {
            assert_eq!(page.revision, rev);
            assert_eq!(page.offset as usize, collected.len());
            collected.extend(page.entries);
            let Some(next) = page.next_offset else {
                break;
            };
            page = read_page(
                &mut runtime,
                range_command(&id, &tab, target_dir, next, 128, Some(&rev)),
            )?;
        }
        assert_eq!(collected, full);
    }

    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let bad_dir = TempTestDir::create("non-utf8-page")?;
        let bad_name = OsStr::from_bytes(&[b'b', b'a', b'd', 0xFF]);
        fs::write(bad_dir.path().join(bad_name), b"x")?;
        let mut bad_runtime = CoreRuntime::open(bad_dir.path())?;
        let bad_session = SessionId::new("bad-utf8")?;
        let bad_tab = bad_runtime
            .register_pc_session(bad_session.clone())?
            .active_tab_id;
        assert!(matches!(
            bad_runtime.execute(range_command(&bad_session, &bad_tab, "", 0, 16, None)),
            Err(ZeexError::InvalidPath { .. })
        ));
    }

    Ok(())
}
