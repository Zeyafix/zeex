use std::fs;
use std::time::{Duration, Instant};

use zeex_core::{
    ClipboardMode, ConflictOperation, ConflictPolicy, ConflictResolution, CoreCommand, CoreEvent,
    INTERNAL_TEMP_DIR_NAME, STAGING_COORD_LOCK_FILE_NAME, SessionAction, TRASH_LOCK_FILE_NAME,
    TransferSource,
};

use super::support::{TempTestDir, TestResult, setup_live_server};

fn verify_transfer_storage_after_finish(
    storage_dir: &std::path::Path,
    cancelled: bool,
    final_event: &CoreEvent,
) -> TestResult {
    if cancelled {
        let CoreEvent::TransferCancelled { operation, .. } = final_event else {
            return Err(format!("expected TransferCancelled, got {final_event:?}").into());
        };
        assert_eq!(*operation, ConflictOperation::Copy);
        assert!(!storage_dir.join("dst/first.txt").exists());
        assert!(!storage_dir.join("dst/huge.bin").exists());
        assert_eq!(
            fs::read(storage_dir.join("dst/second.txt"))?,
            b"second-original"
        );
    } else {
        assert!(matches!(final_event, CoreEvent::TransferCompleted { .. }));
    }

    let temp_dir = storage_dir.join(INTERNAL_TEMP_DIR_NAME);
    if temp_dir.exists() {
        for entry in fs::read_dir(temp_dir)? {
            let entry = entry?;
            let name = entry.file_name();
            assert!(
                name == STAGING_COORD_LOCK_FILE_NAME || name == TRASH_LOCK_FILE_NAME,
                "unexpected leftover temp entry: {}",
                name.to_string_lossy()
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn start_transfer_supports_concurrent_browsing_progress_polling_and_cancel_rollback()
-> TestResult {
    let temp = TempTestDir::create("transfer-progress-cancel")?;
    let state_dir = temp.path().join("state");
    let storage_dir = temp.path().join("storage");
    fs::create_dir_all(&state_dir)?;
    fs::create_dir_all(storage_dir.join("src"))?;
    fs::create_dir_all(storage_dir.join("dst"))?;
    fs::write(storage_dir.join("src/first.txt"), b"first-copy")?;
    fs::write(storage_dir.join("src/second.txt"), b"second-new")?;
    fs::write(
        storage_dir.join("src/huge.bin"),
        vec![0x4B_u8; 64 * 1024 * 1024],
    )?;
    fs::write(storage_dir.join("dst/second.txt"), b"second-original")?;

    let (server, client) = setup_live_server(&state_dir, &storage_dir).await?;
    let session_id = client.session_id.clone();

    let CoreEvent::SessionState { snapshot } = client
        .execute(&CoreCommand::Session {
            session_id: session_id.clone(),
            action: SessionAction::GetSnapshot,
        })
        .await?
    else {
        return Err("expected SessionState".into());
    };
    let tab_id = snapshot.active_tab_id;

    let _ = client
        .execute(&CoreCommand::SetClipboard {
            session_id: session_id.clone(),
            mode: ClipboardMode::Copy,
            paths: vec![
                String::from("src/first.txt"),
                String::from("src/second.txt"),
                String::from("src/huge.bin"),
            ],
        })
        .await?;

    let CoreEvent::TransferStarted { progress, .. } = client
        .execute(&CoreCommand::StartTransfer {
            session_id: session_id.clone(),
            source: TransferSource::Clipboard,
            destination_dir: String::from("dst"),
            conflict_resolution: Some(ConflictResolution {
                policy: ConflictPolicy::Overwrite,
                apply_to_all: true,
            }),
        })
        .await?
    else {
        return Err("expected TransferStarted".into());
    };
    let transfer_id = progress.transfer_id;

    let CoreEvent::DirectoryListed { entries, .. } = client
        .execute(&CoreCommand::ListDirectory {
            session_id: session_id.clone(),
            tab_id,
            path: String::from("src"),
        })
        .await?
    else {
        return Err("expected DirectoryListed concurrently with active transfer".into());
    };
    assert_eq!(entries.len(), 3);

    let CoreEvent::TransferCancelRequested { cancelled, .. } = client
        .execute(&CoreCommand::CancelTransfer {
            session_id: session_id.clone(),
            transfer_id: Some(transfer_id.clone()),
        })
        .await?
    else {
        return Err("expected TransferCancelRequested".into());
    };

    let deadline = Instant::now() + Duration::from_secs(10);
    let final_event = loop {
        let CoreEvent::TransferProgressReported {
            progress: Some(current),
            result,
            ..
        } = client
            .execute(&CoreCommand::GetTransferProgress {
                session_id: session_id.clone(),
                transfer_id: Some(transfer_id.clone()),
            })
            .await?
        else {
            return Err("expected TransferProgressReported".into());
        };
        if current.status.is_terminal()
            && let Some(boxed) = result
        {
            break *boxed;
        }
        assert!(
            Instant::now() < deadline,
            "transfer did not reach terminal state"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    verify_transfer_storage_after_finish(&storage_dir, cancelled, &final_event)?;
    let _ = server.disable().await;
    Ok(())
}
