use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use zeex_core::{
    ClipboardMode, ConflictOperation, ConflictPolicy, ConflictResolution, CoreCommand, CoreEvent,
    CoreRuntime, INTERNAL_TEMP_DIR_NAME, MountedVolumeSpec, STAGING_COORD_LOCK_FILE_NAME,
    SessionAction, SessionId, TRANSFER_COPY_BUFFER_BYTES, TRASH_LOCK_FILE_NAME, TransferSource,
    TransferStatus, VolumeId, ZeexError,
};

use super::support::{TempTestDir, TestResult};

fn two_volume_runtime(
    label: &str,
) -> Result<
    (
        TempTestDir,
        std::path::PathBuf,
        std::path::PathBuf,
        CoreRuntime,
    ),
    Box<dyn std::error::Error>,
> {
    let temp = TempTestDir::create(label)?;
    let primary = temp.path().join("primary");
    let sd = temp.path().join("sd");
    fs::create_dir_all(&primary)?;
    fs::create_dir_all(&sd)?;
    let specs = vec![
        MountedVolumeSpec::primary(&primary),
        MountedVolumeSpec {
            volume_id: VolumeId::new("sd-card")?,
            label: String::from("SD Card"),
            root_path: sd.clone(),
            is_primary: false,
            removable: true,
            capacity: None,
        },
    ];
    let runtime = CoreRuntime::open_volumes(specs)?;
    Ok((temp, primary, sd, runtime))
}

fn switch_volume(runtime: &mut CoreRuntime, session_id: &SessionId, volume: &str) -> TestResult {
    let _ = runtime.execute(CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::SwitchVolume {
            volume_id: VolumeId::new(volume)?,
        },
    })?;
    Ok(())
}

fn leftover_temp_entries(root: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let temp_dir = root.join(INTERNAL_TEMP_DIR_NAME);
    if !temp_dir.exists() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(&temp_dir)? {
        let entry = entry?;
        if entry.file_name() == STAGING_COORD_LOCK_FILE_NAME
            || entry.file_name() == TRASH_LOCK_FILE_NAME
        {
            continue;
        }
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    Ok(names)
}

#[test]
fn start_transfer_and_get_progress_complete_cross_volume_copy_and_isolate_sessions() -> TestResult {
    let (_temp, primary, sd, mut runtime) = two_volume_runtime("xvol-progress-ok")?;
    let owner = SessionId::new("owner")?;
    let intruder = SessionId::new("intruder")?;
    let payload = vec![0x5A_u8; TRANSFER_COPY_BUFFER_BYTES * 3 + 511];
    fs::write(primary.join("movie.bin"), &payload)?;
    fs::create_dir_all(primary.join("photos/sub"))?;
    fs::write(primary.join("photos/sub/a.txt"), b"hello-a")?;
    fs::write(primary.join("photos/b.txt"), b"hello-b")?;

    let _ = runtime.execute(CoreCommand::SetClipboard {
        session_id: owner.clone(),
        mode: ClipboardMode::Copy,
        paths: vec![String::from("movie.bin"), String::from("photos")],
    })?;
    switch_volume(&mut runtime, &owner, "sd-card")?;

    let CoreEvent::TransferStarted { progress, .. } =
        runtime.execute(CoreCommand::StartTransfer {
            session_id: owner.clone(),
            source: TransferSource::Clipboard,
            destination_dir: String::new(),
            conflict_resolution: None,
        })?
    else {
        return Err("expected TransferStarted".into());
    };
    let transfer_id = progress.transfer_id.clone();

    let CoreEvent::TransferProgressReported {
        progress: Some(final_progress),
        result: Some(boxed_result),
        ..
    } = runtime.execute(CoreCommand::GetTransferProgress {
        session_id: owner.clone(),
        transfer_id: Some(transfer_id.clone()),
    })?
    else {
        return Err("expected TransferProgressReported with terminal result".into());
    };

    assert_eq!(final_progress.status, TransferStatus::Completed);
    assert_eq!(
        final_progress.bytes_copied,
        u64::try_from(payload.len() + b"hello-a".len() + b"hello-b".len())?
    );
    assert_eq!(final_progress.bytes_copied, final_progress.total_bytes);
    assert_eq!(final_progress.completed_entries, 3);
    assert_eq!(final_progress.total_entries, 3);
    assert!(matches!(*boxed_result, CoreEvent::TransferCompleted { .. }));
    assert_eq!(fs::read(sd.join("movie.bin"))?, payload);
    assert_eq!(fs::read(sd.join("photos/sub/a.txt"))?, b"hello-a");
    assert_eq!(fs::read(sd.join("photos/b.txt"))?, b"hello-b");
    assert_eq!(leftover_temp_entries(&sd)?, Vec::<String>::new());

    let denied_query = runtime.execute(CoreCommand::GetTransferProgress {
        session_id: intruder.clone(),
        transfer_id: Some(transfer_id.clone()),
    });
    assert!(matches!(
        denied_query,
        Err(ZeexError::PermissionDenied { .. })
    ));

    let denied_cancel = runtime.execute(CoreCommand::CancelTransfer {
        session_id: intruder,
        transfer_id: Some(transfer_id),
    });
    assert!(matches!(
        denied_cancel,
        Err(ZeexError::PermissionDenied { .. })
    ));
    Ok(())
}

#[test]
fn mid_batch_cancel_rolls_back_created_files_restores_overwritten_trash_and_cleans_temp()
-> TestResult {
    let (_temp, primary, sd, mut runtime) = two_volume_runtime("xvol-cancel-rollback")?;
    let owner = SessionId::new("owner")?;

    fs::write(primary.join("01-first.bin"), vec![0x11_u8; 64 * 1024])?;
    fs::write(primary.join("02-overwrite.txt"), b"incoming-new-content")?;
    fs::write(
        primary.join("03-large.bin"),
        vec![0x33_u8; 64 * 1024 * 1024],
    )?;
    fs::write(sd.join("02-overwrite.txt"), b"original-sd-content")?;

    let _ = runtime.execute(CoreCommand::SetClipboard {
        session_id: owner.clone(),
        mode: ClipboardMode::Copy,
        paths: vec![
            String::from("01-first.bin"),
            String::from("02-overwrite.txt"),
            String::from("03-large.bin"),
        ],
    })?;
    switch_volume(&mut runtime, &owner, "sd-card")?;

    let job = runtime.begin_transfer_job(
        owner.clone(),
        TransferSource::Clipboard,
        "",
        Some(ConflictResolution {
            policy: ConflictPolicy::Overwrite,
            apply_to_all: true,
        }),
    )?;
    let handle = job.handle();
    let registry = runtime.active_transfers();
    let transfer_id = handle.transfer_id().to_owned();

    let worker = thread::spawn(move || job.run());

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut cancelled = false;
    while Instant::now() < deadline {
        let (progress, _) = handle.snapshot();
        if progress.status == TransferStatus::Running && progress.completed_entries >= 2 {
            let (resolved_id, did_cancel) = registry.request_cancel(&owner, Some(&transfer_id))?;
            assert_eq!(resolved_id.as_deref(), Some(transfer_id.as_str()));
            cancelled = did_cancel;
            break;
        }
        if progress.status.is_terminal() {
            break;
        }
        thread::yield_now();
    }

    let outcome = worker.join().map_err(|_| "worker panicked")?;
    let event = runtime.finish_transfer_job(outcome)?;

    assert!(cancelled, "expected transfer to cancel after first 2 items");
    let CoreEvent::TransferCancelled {
        operation,
        rolled_back_entries,
        restored_trash_entries,
        ..
    } = event
    else {
        return Err(format!("expected TransferCancelled, got {event:?}").into());
    };
    assert_eq!(operation, ConflictOperation::Copy);
    assert_eq!(rolled_back_entries, 2);
    assert_eq!(restored_trash_entries, 1);

    assert!(!sd.join("01-first.bin").exists());
    assert!(!sd.join("03-large.bin").exists());
    assert_eq!(
        fs::read(sd.join("02-overwrite.txt"))?,
        b"original-sd-content"
    );
    assert_eq!(leftover_temp_entries(&sd)?, Vec::<String>::new());

    let CoreEvent::TrashListed { items, .. } =
        runtime.execute(CoreCommand::ListTrash { session_id: owner })?
    else {
        return Err("expected TrashListed".into());
    };
    assert_eq!(items.len(), 0);
    Ok(())
}

#[test]
fn cancel_after_conflict_resume_rolls_back_prior_and_post_conflict_entries_and_preserves_cut_sources()
-> TestResult {
    let (_temp, primary, sd, mut runtime) = two_volume_runtime("xvol-cut-conflict-cancel")?;
    let owner = SessionId::new("owner")?;

    fs::write(primary.join("a.txt"), b"source-a")?;
    fs::write(primary.join("b.txt"), b"source-b-new")?;
    fs::write(primary.join("c-big.bin"), vec![0x77_u8; 64 * 1024 * 1024])?;
    fs::write(sd.join("b.txt"), b"dest-b-original")?;

    let _ = runtime.execute(CoreCommand::SetClipboard {
        session_id: owner.clone(),
        mode: ClipboardMode::Cut,
        paths: vec![
            String::from("a.txt"),
            String::from("b.txt"),
            String::from("c-big.bin"),
        ],
    })?;
    switch_volume(&mut runtime, &owner, "sd-card")?;

    let first_job =
        runtime.begin_transfer_job(owner.clone(), TransferSource::Clipboard, "", None)?;
    let first_outcome = first_job.run();
    let CoreEvent::ConflictRequired {
        conflict_id,
        completed_count,
        remaining_items,
        ..
    } = runtime.finish_transfer_job(first_outcome)?
    else {
        return Err("expected ConflictRequired on b.txt".into());
    };
    assert_eq!(completed_count, 1);
    assert_eq!(remaining_items, 2);
    assert!(primary.join("a.txt").is_file());
    assert!(sd.join("a.txt").is_file());

    let resume_job = runtime.begin_transfer_job(
        owner.clone(),
        TransferSource::ResumeConflict {
            conflict_id,
            resolution: ConflictResolution {
                policy: ConflictPolicy::Overwrite,
                apply_to_all: false,
            },
        },
        "",
        None,
    )?;
    let handle = resume_job.handle();
    let registry = runtime.active_transfers();
    let transfer_id = handle.transfer_id().to_owned();

    let worker = thread::spawn(move || resume_job.run());
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut cancelled = false;
    while Instant::now() < deadline {
        let (progress, _) = handle.snapshot();
        if progress.status == TransferStatus::Running && progress.completed_entries >= 2 {
            let (_, did_cancel) = registry.request_cancel(&owner, Some(&transfer_id))?;
            cancelled = did_cancel;
            break;
        }
        if progress.status.is_terminal() {
            break;
        }
        thread::yield_now();
    }

    let outcome = worker.join().map_err(|_| "resume worker panicked")?;
    let event = runtime.finish_transfer_job(outcome)?;

    assert!(
        cancelled,
        "expected resumed cut transfer to cancel on c-big.bin"
    );
    let CoreEvent::TransferCancelled {
        operation,
        rolled_back_entries,
        restored_trash_entries,
        ..
    } = event
    else {
        return Err(format!("expected TransferCancelled, got {event:?}").into());
    };
    assert_eq!(operation, ConflictOperation::Move);
    assert_eq!(rolled_back_entries, 2);
    assert_eq!(restored_trash_entries, 1);

    assert_eq!(fs::read(primary.join("a.txt"))?, b"source-a");
    assert_eq!(fs::read(primary.join("b.txt"))?, b"source-b-new");
    assert!(primary.join("c-big.bin").is_file());

    assert!(!sd.join("a.txt").exists());
    assert!(!sd.join("c-big.bin").exists());
    assert_eq!(fs::read(sd.join("b.txt"))?, b"dest-b-original");
    assert_eq!(leftover_temp_entries(&sd)?, Vec::<String>::new());

    let CoreEvent::ClipboardUpdated { clipboard, .. } =
        runtime.execute(CoreCommand::GetClipboard { session_id: owner })?
    else {
        return Err("expected ClipboardUpdated".into());
    };
    let clip = clipboard.ok_or("expected cut clipboard to remain intact after cancel")?;
    assert_eq!(clip.mode, ClipboardMode::Cut);
    assert_eq!(clip.entries.len(), 3);
    Ok(())
}

#[test]
fn same_volume_move_cancel_restores_moved_entries_and_overwritten_trash() -> TestResult {
    let temp = TempTestDir::create("same-vol-move-cancel")?;
    fs::create_dir_all(temp.path().join("src"))?;
    fs::create_dir_all(temp.path().join("dst"))?;
    fs::write(temp.path().join("src/one.txt"), b"one-src")?;
    fs::write(temp.path().join("src/two.txt"), b"two-src")?;
    fs::write(temp.path().join("dst/two.txt"), b"two-dst-old")?;

    let mut runtime = CoreRuntime::open(temp.path())?;
    let owner = SessionId::new("owner")?;

    let first_job = runtime.begin_transfer_job(
        owner.clone(),
        TransferSource::MoveEntries {
            sources: vec![String::from("src/one.txt"), String::from("src/two.txt")],
        },
        "dst",
        None,
    )?;
    let first_outcome = first_job.run();
    let CoreEvent::ConflictRequired { conflict_id, .. } =
        runtime.finish_transfer_job(first_outcome)?
    else {
        return Err("expected ConflictRequired on two.txt".into());
    };
    assert!(!temp.path().join("src/one.txt").exists());
    assert!(temp.path().join("dst/one.txt").is_file());

    let resume_job = runtime.begin_transfer_job(
        owner.clone(),
        TransferSource::ResumeConflict {
            conflict_id,
            resolution: ConflictResolution {
                policy: ConflictPolicy::Overwrite,
                apply_to_all: false,
            },
        },
        "",
        None,
    )?;
    assert!(resume_job.handle().request_cancel());
    let outcome = resume_job.run();
    let CoreEvent::TransferCancelled {
        operation,
        rolled_back_entries,
        restored_trash_entries,
        ..
    } = runtime.finish_transfer_job(outcome)?
    else {
        return Err("expected TransferCancelled".into());
    };
    assert_eq!(operation, ConflictOperation::Move);
    assert_eq!(rolled_back_entries, 1);
    assert_eq!(restored_trash_entries, 0);
    assert_eq!(fs::read(temp.path().join("src/one.txt"))?, b"one-src");
    assert!(!temp.path().join("dst/one.txt").exists());
    assert_eq!(fs::read(temp.path().join("src/two.txt"))?, b"two-src");
    assert_eq!(fs::read(temp.path().join("dst/two.txt"))?, b"two-dst-old");
    Ok(())
}
