use std::fs;
use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::storage::{
    ScopedBeforeTrashLockHookGuard, TRASH_ITEMS_SUBDIR, TRASH_META_SUBDIR, TrashDirectories,
};
use super::tests::{TestResult, TrashUnitTempDir, count_entries_in_dir};
use crate::contracts::ZeexError;
use crate::fs::confined::ScopedDirSyncFaultGuard;
use crate::fs::path::StorageRoot;
use crate::fs::{INTERNAL_TEMP_DIR_NAME, INTERNAL_TRASH_DIR_NAME};
use crate::trash::types::{RestoreOutcome, TrashReason};

#[test]
fn metadata_dir_sync_failure_prevents_payload_move_and_cleans_up_unmoved_metadata() -> TestResult {
    let temp = TrashUnitTempDir::create("meta-sync-failure")?;
    let root = StorageRoot::new(temp.path())?;

    let precious = root.resolve_non_root("precious.txt")?;
    root.atomic_write_bytes(&precious, b"must-stay-intact")?;

    let sync_fault = ScopedDirSyncFaultGuard::install(|reported_path| {
        if reported_path.starts_with("trash-") {
            Some(io::Error::other("simulated metadata dir sync failure"))
        } else {
            None
        }
    });

    let move_result = root.move_to_trash("precious.txt", TrashReason::Deleted);
    drop(sync_fault);

    assert!(matches!(move_result, Err(ZeexError::Internal { .. })));
    assert_eq!(fs::read(precious.resolved_path())?, b"must-stay-intact");
    assert_eq!(
        count_entries_in_dir(&root.internal_trash_dir().join(TRASH_ITEMS_SUBDIR))?,
        0
    );
    assert_eq!(
        count_entries_in_dir(&root.internal_trash_dir().join(TRASH_META_SUBDIR))?,
        0
    );
    assert_eq!(root.list_trash()?, Vec::new());
    Ok(())
}

#[test]
fn fallback_destination_dir_sync_failure_prevents_trash_source_deletion_and_cleans_up() -> TestResult
{
    use crate::fs::operations::ScopedForceCrossDeviceMoveGuard;

    let temp = TrashUnitTempDir::create("trash-fallback-dest-sync-failure")?;
    let root = StorageRoot::new(temp.path())?;

    root.create_directory("folder_sync")?;
    root.create_directory("folder_sync/nested")?;
    let doc = root.resolve_non_root("folder_sync/nested/doc.txt")?;
    root.atomic_write_bytes(&doc, b"intact-doc")?;

    let items_dir_abs = root.internal_trash_dir().join(TRASH_ITEMS_SUBDIR);
    let force_exdev = ScopedForceCrossDeviceMoveGuard::enable();
    let sync_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
        if reported_path.starts_with("trash-") && items_dir_abs.join(reported_path).exists() {
            Some(io::Error::other("simulated trash items dir sync failure"))
        } else {
            None
        }
    });

    let move_result = root.move_to_trash("folder_sync", TrashReason::Deleted);
    drop(sync_fault);
    drop(force_exdev);

    assert!(matches!(move_result, Err(ZeexError::Internal { .. })));
    assert_eq!(fs::read(doc.resolved_path())?, b"intact-doc");
    assert_eq!(
        count_entries_in_dir(&root.internal_trash_dir().join(TRASH_ITEMS_SUBDIR))?,
        0
    );
    assert_eq!(
        count_entries_in_dir(&root.internal_trash_dir().join(TRASH_META_SUBDIR))?,
        0
    );
    assert_eq!(root.list_trash()?, Vec::new());
    Ok(())
}

#[test]
fn concurrent_reader_during_restore_before_dir_sync_cannot_delete_metadata_prematurely()
-> TestResult {
    use std::sync::Barrier;
    use std::sync::atomic::AtomicBool;
    use std::thread;
    use std::time::Duration;

    let temp = TrashUnitTempDir::create("restore-before-sync-interleave")?;
    let restorer_root = StorageRoot::new(temp.path())?;
    let reader_root = StorageRoot::new(temp.path())?;

    restorer_root.create_directory("docs")?;
    let target = restorer_root.resolve_non_root("docs/restore_sync.txt")?;
    restorer_root.atomic_write_bytes(&target, b"restore-sync-data")?;
    let item = restorer_root.move_to_trash("docs/restore_sync.txt", TrashReason::Deleted)?;

    let meta_path = restorer_root
        .internal_trash_dir()
        .join(TRASH_META_SUBDIR)
        .join(TrashDirectories::meta_file_name(&item.id));
    let payload_path = restorer_root
        .internal_trash_dir()
        .join(TRASH_ITEMS_SUBDIR)
        .join(item.id.as_str());
    let restored_path = target.resolved_path().to_path_buf();

    let restore_before_sync = Arc::new(Barrier::new(2));
    let reader_at_lock = Arc::new(Barrier::new(2));
    let reader_finished = Arc::new(AtomicBool::new(false));

    let hook_before_sync = Arc::clone(&restore_before_sync);
    let hook_reader_at_lock = Arc::clone(&reader_at_lock);
    let hook_reader_finished = Arc::clone(&reader_finished);
    let hook_meta_path = meta_path.clone();
    let hook_payload_path = payload_path.clone();
    let hook_restored_path = restored_path.clone();
    let restore_item_id = item.id.clone();

    let restore_handle = thread::spawn(move || -> Result<RestoreOutcome, ZeexError> {
        let mut paused = false;
        let _sync_guard = ScopedDirSyncFaultGuard::install(move |reported_path| {
            if !paused && reported_path == "docs/restore_sync.txt" {
                paused = true;
                assert!(!hook_payload_path.exists());
                assert!(hook_meta_path.is_file());
                assert!(hook_restored_path.is_file());
                let _ = hook_before_sync.wait();
                let _ = hook_reader_at_lock.wait();
                thread::sleep(Duration::from_millis(40));
                assert!(!hook_reader_finished.load(Ordering::SeqCst));
                assert!(hook_meta_path.is_file());
            }
            None
        });
        restorer_root.restore_from_trash(&restore_item_id, None)
    });

    let _ = restore_before_sync.wait();
    let mut reader_hook_fired = false;
    let main_reader_at_lock = Arc::clone(&reader_at_lock);
    let main_meta_path = meta_path.clone();
    let main_payload_path = payload_path.clone();
    let _lock_hook = ScopedBeforeTrashLockHookGuard::install(move || {
        if !reader_hook_fired {
            reader_hook_fired = true;
            assert!(!main_payload_path.exists());
            assert!(main_meta_path.is_file());
            let _ = main_reader_at_lock.wait();
        }
    });
    let listed = reader_root.list_trash()?;
    reader_finished.store(true, Ordering::SeqCst);

    let outcome = restore_handle
        .join()
        .map_err(|_| "restore thread panicked during sync interleaving")??;
    assert!(matches!(outcome, RestoreOutcome::Restored { .. }));
    assert_eq!(listed, Vec::new());
    assert!(!meta_path.exists());
    assert_eq!(fs::read(&restored_path)?, b"restore-sync-data");
    Ok(())
}

#[test]
fn concurrent_reader_during_permanent_delete_before_dir_sync_cannot_delete_metadata_prematurely()
-> TestResult {
    use std::sync::Barrier;
    use std::sync::atomic::AtomicBool;
    use std::thread;
    use std::time::Duration;

    let temp = TrashUnitTempDir::create("perm-delete-before-sync-interleave")?;
    let deleter_root = StorageRoot::new(temp.path())?;
    let reader_root = StorageRoot::new(temp.path())?;

    let target = deleter_root.resolve_non_root("perm_sync.txt")?;
    deleter_root.atomic_write_bytes(&target, b"perm-sync-data")?;
    let item = deleter_root.move_to_trash("perm_sync.txt", TrashReason::Deleted)?;

    let meta_path = deleter_root
        .internal_trash_dir()
        .join(TRASH_META_SUBDIR)
        .join(TrashDirectories::meta_file_name(&item.id));
    let payload_path = deleter_root
        .internal_trash_dir()
        .join(TRASH_ITEMS_SUBDIR)
        .join(item.id.as_str());

    let delete_before_sync = Arc::new(Barrier::new(2));
    let reader_at_lock = Arc::new(Barrier::new(2));
    let reader_finished = Arc::new(AtomicBool::new(false));

    let hook_before_sync = Arc::clone(&delete_before_sync);
    let hook_reader_at_lock = Arc::clone(&reader_at_lock);
    let hook_reader_finished = Arc::clone(&reader_finished);
    let hook_meta_path = meta_path.clone();
    let hook_payload_path = payload_path.clone();
    let expected_id = item.id.as_str().to_owned();
    let delete_item_id = item.id.clone();

    let delete_handle = thread::spawn(move || -> Result<(), ZeexError> {
        let mut paused = false;
        let _sync_guard = ScopedDirSyncFaultGuard::install(move |reported_path| {
            if !paused && reported_path == expected_id {
                paused = true;
                assert!(!hook_payload_path.exists());
                assert!(hook_meta_path.is_file());
                let _ = hook_before_sync.wait();
                let _ = hook_reader_at_lock.wait();
                thread::sleep(Duration::from_millis(40));
                assert!(!hook_reader_finished.load(Ordering::SeqCst));
                assert!(hook_meta_path.is_file());
            }
            None
        });
        deleter_root.delete_trash_item_permanently(&delete_item_id)
    });

    let _ = delete_before_sync.wait();
    let mut reader_hook_fired = false;
    let main_reader_at_lock = Arc::clone(&reader_at_lock);
    let main_meta_path = meta_path.clone();
    let main_payload_path = payload_path.clone();
    let _lock_hook = ScopedBeforeTrashLockHookGuard::install(move || {
        if !reader_hook_fired {
            reader_hook_fired = true;
            assert!(!main_payload_path.exists());
            assert!(main_meta_path.is_file());
            let _ = main_reader_at_lock.wait();
        }
    });
    let listed = reader_root.list_trash()?;
    reader_finished.store(true, Ordering::SeqCst);

    delete_handle
        .join()
        .map_err(|_| "delete thread panicked during sync interleaving")??;
    assert_eq!(listed, Vec::new());
    assert!(!meta_path.exists());
    assert!(!payload_path.exists());
    Ok(())
}

#[test]
fn failed_dir_sync_during_restore_preserves_metadata_and_reconciliation_enforces_durability_barrier()
-> TestResult {
    let temp = TrashUnitTempDir::create("restore-sync-failure-reconcile-barrier")?;
    let root = StorageRoot::new(temp.path())?;

    root.create_directory("nested")?;
    let file_a = root.resolve_non_root("nested/recover_parent.txt")?;
    root.atomic_write_bytes(&file_a, b"parent-sync-data")?;
    let item_a = root.move_to_trash("nested/recover_parent.txt", TrashReason::Deleted)?;
    let meta_a = root
        .internal_trash_dir()
        .join(TRASH_META_SUBDIR)
        .join(TrashDirectories::meta_file_name(&item_a.id));

    let parent_sync_fault = ScopedDirSyncFaultGuard::install(|reported_path| {
        if reported_path == "nested/recover_parent.txt" {
            Some(io::Error::other("simulated parent dir sync failure"))
        } else {
            None
        }
    });
    assert!(matches!(
        root.restore_from_trash(&item_a.id, None),
        Err(ZeexError::Internal { .. })
    ));
    assert!(meta_a.is_file());
    assert_eq!(fs::read(file_a.resolved_path())?, b"parent-sync-data");

    assert!(matches!(root.list_trash(), Err(ZeexError::Internal { .. })));
    assert!(meta_a.is_file());
    drop(parent_sync_fault);

    let id_a = item_a.id.as_str().to_owned();
    let items_sync_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
        if reported_path == id_a {
            Some(io::Error::other("simulated items dir sync failure"))
        } else {
            None
        }
    });
    assert!(matches!(
        root.get_trash_item(&item_a.id),
        Err(ZeexError::Internal { .. })
    ));
    assert!(meta_a.is_file());
    drop(items_sync_fault);

    assert_eq!(root.list_trash()?, Vec::new());
    assert!(!meta_a.exists());

    let file_b = root.resolve_non_root("nested/recover_items.txt")?;
    root.atomic_write_bytes(&file_b, b"items-sync-data")?;
    let item_b = root.move_to_trash("nested/recover_items.txt", TrashReason::Deleted)?;
    let meta_b = root
        .internal_trash_dir()
        .join(TRASH_META_SUBDIR)
        .join(TrashDirectories::meta_file_name(&item_b.id));
    let id_b = item_b.id.as_str().to_owned();
    let restore_items_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
        if reported_path == id_b {
            Some(io::Error::other("simulated restore items dir sync failure"))
        } else {
            None
        }
    });
    assert!(matches!(
        root.restore_from_trash(&item_b.id, None),
        Err(ZeexError::Internal { .. })
    ));
    assert!(meta_b.is_file());
    assert_eq!(fs::read(file_b.resolved_path())?, b"items-sync-data");
    assert!(matches!(root.list_trash(), Err(ZeexError::Internal { .. })));
    assert!(meta_b.is_file());
    drop(restore_items_fault);

    assert_eq!(root.list_trash()?, Vec::new());
    assert!(!meta_b.exists());
    Ok(())
}

#[test]
fn failed_items_dir_sync_during_permanent_delete_enforces_barrier_on_reconciliation() -> TestResult
{
    let temp = TrashUnitTempDir::create("perm-delete-reconcile-barrier")?;
    let root = StorageRoot::new(temp.path())?;

    root.create_directory("sub")?;
    let target = root.resolve_non_root("sub/perm_barrier.txt")?;
    root.atomic_write_bytes(&target, b"perm-barrier-data")?;
    let item = root.move_to_trash("sub/perm_barrier.txt", TrashReason::Deleted)?;
    let meta_path = root
        .internal_trash_dir()
        .join(TRASH_META_SUBDIR)
        .join(TrashDirectories::meta_file_name(&item.id));
    let payload_path = root
        .internal_trash_dir()
        .join(TRASH_ITEMS_SUBDIR)
        .join(item.id.as_str());

    let expected_id = item.id.as_str().to_owned();
    let sync_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
        if reported_path == expected_id {
            Some(io::Error::other("simulated items dir sync failure"))
        } else {
            None
        }
    });
    assert!(matches!(
        root.delete_trash_item_permanently(&item.id),
        Err(ZeexError::Internal { .. })
    ));
    assert!(!payload_path.exists());
    assert!(meta_path.is_file());

    assert!(matches!(root.list_trash(), Err(ZeexError::Internal { .. })));
    assert!(meta_path.is_file());
    assert!(matches!(
        root.get_trash_item(&item.id),
        Err(ZeexError::Internal { .. })
    ));
    assert!(meta_path.is_file());
    assert!(matches!(
        root.delete_trash_item_permanently(&item.id),
        Err(ZeexError::Internal { .. })
    ));
    assert!(meta_path.is_file());
    drop(sync_fault);

    root.delete_trash_item_permanently(&item.id)?;
    assert!(!meta_path.exists());
    assert_eq!(root.list_trash()?, Vec::new());
    Ok(())
}

fn assert_service_dir_sync_retry_barrier(
    label: &str,
    fault_reported_path: &'static str,
    precreate_temp_dir: bool,
) -> TestResult {
    use std::sync::atomic::AtomicUsize;

    let temp = TrashUnitTempDir::create(label)?;
    let root = StorageRoot::new(temp.path())?;
    root.create_directory("docs")?;
    let precious = root.resolve_non_root("docs/precious.txt")?;
    if precreate_temp_dir {
        root.atomic_write_bytes(&precious, b"must-survive-retry")?;
        assert!(root.internal_temp_dir().is_dir());
    } else {
        fs::write(precious.resolved_path(), b"must-survive-retry")?;
        assert!(!root.internal_temp_dir().exists());
    }

    let attempts = Arc::new(AtomicUsize::new(0));
    let hook_attempts = Arc::clone(&attempts);
    let sync_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
        if reported_path == fault_reported_path {
            hook_attempts.fetch_add(1, Ordering::SeqCst);
            Some(io::Error::other(
                "simulated service dir parent sync failure",
            ))
        } else {
            None
        }
    });

    assert!(matches!(
        root.move_to_trash("docs/precious.txt", TrashReason::Deleted),
        Err(ZeexError::Internal { .. })
    ));
    assert_eq!(fs::read(precious.resolved_path())?, b"must-survive-retry");
    assert!(temp.path().join(fault_reported_path).is_dir());
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    assert!(matches!(
        root.move_to_trash("docs/precious.txt", TrashReason::Deleted),
        Err(ZeexError::Internal { .. })
    ));
    assert_eq!(fs::read(precious.resolved_path())?, b"must-survive-retry");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);

    let reopened_root = StorageRoot::new(temp.path())?;
    assert!(matches!(
        reopened_root.move_to_trash("docs/precious.txt", TrashReason::Deleted),
        Err(ZeexError::Internal { .. })
    ));
    assert_eq!(fs::read(precious.resolved_path())?, b"must-survive-retry");
    assert_eq!(attempts.load(Ordering::SeqCst), 3);

    drop(sync_fault);
    assert_eq!(reopened_root.list_trash()?, Vec::new());

    let trashed = reopened_root.move_to_trash("docs/precious.txt", TrashReason::Deleted)?;
    assert!(!precious.resolved_path().exists());
    assert_eq!(reopened_root.list_trash()?, vec![trashed.clone()]);
    let restored = reopened_root.restore_from_trash(&trashed.id, None)?;
    assert!(matches!(restored, RestoreOutcome::Restored { .. }));
    assert_eq!(fs::read(precious.resolved_path())?, b"must-survive-retry");
    assert_eq!(reopened_root.list_trash()?, Vec::new());
    Ok(())
}

#[test]
fn trash_service_dir_sync_failures_block_retries_and_restarts_until_barrier_succeeds() -> TestResult
{
    assert_service_dir_sync_retry_barrier("retry-trash-root", INTERNAL_TRASH_DIR_NAME, true)?;
    assert_service_dir_sync_retry_barrier("retry-trash-items", ".zeex-trash/items", true)?;
    assert_service_dir_sync_retry_barrier("retry-trash-meta", ".zeex-trash/meta", true)?;
    assert_service_dir_sync_retry_barrier("retry-temp-dir", INTERNAL_TEMP_DIR_NAME, false)?;
    Ok(())
}

#[test]
fn restore_parent_dir_sync_failure_blocks_retries_and_restarts_until_barrier_succeeds() -> TestResult
{
    use std::sync::atomic::AtomicUsize;

    let temp = TrashUnitTempDir::create("retry-restore-parent-sync")?;
    let root = StorageRoot::new(temp.path())?;

    root.create_directory("restored_parent")?;
    root.create_directory("restored_parent/nested")?;
    let doc = root.resolve_non_root("restored_parent/nested/doc.txt")?;
    root.atomic_write_bytes(&doc, b"restore-parent-barrier")?;
    let item = root.move_to_trash("restored_parent/nested/doc.txt", TrashReason::Deleted)?;

    fs::remove_dir_all(temp.path().join("restored_parent"))?;
    fs::create_dir(temp.path().join("restored_parent"))?;

    let partial_attempts = Arc::new(AtomicUsize::new(0));
    let hook_partial = Arc::clone(&partial_attempts);
    let partial_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
        if reported_path == "restored_parent" {
            hook_partial.fetch_add(1, Ordering::SeqCst);
            Some(io::Error::other("simulated restore parent sync failure"))
        } else {
            None
        }
    });

    assert!(matches!(
        root.restore_from_trash(&item.id, None),
        Err(ZeexError::Internal { .. })
    ));
    assert!(!temp.path().join("restored_parent/nested").exists());
    assert_eq!(partial_attempts.load(Ordering::SeqCst), 1);

    assert!(matches!(
        root.restore_from_trash(&item.id, None),
        Err(ZeexError::Internal { .. })
    ));
    assert_eq!(partial_attempts.load(Ordering::SeqCst), 2);

    let reopened_root = StorageRoot::new(temp.path())?;
    assert!(matches!(
        reopened_root.restore_from_trash(&item.id, None),
        Err(ZeexError::Internal { .. })
    ));
    assert_eq!(partial_attempts.load(Ordering::SeqCst), 3);
    drop(partial_fault);
    assert_eq!(reopened_root.list_trash()?, vec![item.clone()]);

    fs::create_dir(temp.path().join("restored_parent/nested"))?;
    let existing_attempts = Arc::new(AtomicUsize::new(0));
    let hook_existing = Arc::clone(&existing_attempts);
    let existing_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
        if reported_path == "restored_parent/nested" {
            hook_existing.fetch_add(1, Ordering::SeqCst);
            Some(io::Error::other("simulated existing ancestor sync failure"))
        } else {
            None
        }
    });

    assert!(matches!(
        reopened_root.restore_from_trash(&item.id, None),
        Err(ZeexError::Internal { .. })
    ));
    assert!(!doc.resolved_path().exists());
    assert_eq!(existing_attempts.load(Ordering::SeqCst), 1);

    let reopened_again = StorageRoot::new(temp.path())?;
    assert!(matches!(
        reopened_again.restore_from_trash(&item.id, None),
        Err(ZeexError::Internal { .. })
    ));
    assert!(!doc.resolved_path().exists());
    assert_eq!(existing_attempts.load(Ordering::SeqCst), 2);
    drop(existing_fault);

    assert!(matches!(
        reopened_again.restore_from_trash(&item.id, None)?,
        RestoreOutcome::Restored { .. }
    ));
    assert_eq!(fs::read(doc.resolved_path())?, b"restore-parent-barrier");
    assert_eq!(reopened_again.list_trash()?, Vec::new());
    Ok(())
}

#[test]
fn empty_trash_batches_durability_barriers_in_items_before_meta_order() -> TestResult {
    use std::sync::Mutex;

    let temp = TrashUnitTempDir::create("empty-trash-batched-barriers")?;
    let root = StorageRoot::new(temp.path())?;

    let mut names = Vec::new();
    for index in 0..12 {
        let name = format!("batch_{index:02}.txt");
        let validated = root.resolve_non_root(&name)?;
        root.atomic_write_bytes(&validated, b"batched-empty-data")?;
        names.push(name);
    }
    root.create_directory("nested_dir")?;
    root.create_directory("nested_dir/level_1")?;
    root.create_directory("nested_dir/level_1/level_2")?;
    let deep_file = root.resolve_non_root("nested_dir/level_1/level_2/deep.txt")?;
    root.atomic_write_bytes(&deep_file, b"deep-payload")?;
    names.push(String::from("nested_dir"));

    let path_refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let trashed = root.move_many_to_trash(&path_refs, TrashReason::Deleted)?;
    assert_eq!(trashed.len(), 13);

    let sync_log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let hook_log = Arc::clone(&sync_log);
    let sync_guard = ScopedDirSyncFaultGuard::install(move |reported_path| {
        if let Ok(mut guard) = hook_log.lock() {
            guard.push(reported_path.to_owned());
        }
        None
    });

    let report = root.empty_trash_with_report()?;
    drop(sync_guard);

    assert_eq!(report.removed_count, 13);
    assert_eq!(report.invalidated_paths.len(), 13);
    assert_eq!(root.list_trash()?, Vec::new());
    assert_eq!(
        count_entries_in_dir(&root.internal_trash_dir().join(TRASH_ITEMS_SUBDIR))?,
        0
    );
    assert_eq!(
        count_entries_in_dir(&root.internal_trash_dir().join(TRASH_META_SUBDIR))?,
        0
    );

    let recorded = sync_log
        .lock()
        .map_err(|_| "sync log lock poisoned")?
        .clone();
    assert_eq!(
        recorded,
        vec![
            String::from(INTERNAL_TEMP_DIR_NAME),
            String::from(super::reconcile::TRASH_EMPTY_ITEMS_SYNC_PATH),
            String::from(super::reconcile::TRASH_EMPTY_META_SYNC_PATH),
        ]
    );
    Ok(())
}

#[test]
fn empty_trash_items_sync_failure_preserves_metadata_until_reconciliation() -> TestResult {
    let temp = TrashUnitTempDir::create("empty-trash-items-sync-failure")?;
    let root = StorageRoot::new(temp.path())?;

    for name in ["a.txt", "b.txt", "c.txt"] {
        let validated = root.resolve_non_root(name)?;
        root.atomic_write_bytes(&validated, b"payload")?;
    }
    let trashed = root.move_many_to_trash(&["a.txt", "b.txt", "c.txt"], TrashReason::Deleted)?;
    assert_eq!(trashed.len(), 3);

    let fault = ScopedDirSyncFaultGuard::install(|reported_path| {
        if reported_path == super::reconcile::TRASH_EMPTY_ITEMS_SYNC_PATH {
            Some(io::Error::other("simulated batched items dir sync failure"))
        } else {
            None
        }
    });
    assert!(matches!(
        root.empty_trash_with_report(),
        Err(ZeexError::Internal { .. })
    ));
    drop(fault);

    assert_eq!(
        count_entries_in_dir(&root.internal_trash_dir().join(TRASH_ITEMS_SUBDIR))?,
        0
    );
    assert_eq!(
        count_entries_in_dir(&root.internal_trash_dir().join(TRASH_META_SUBDIR))?,
        3
    );

    assert_eq!(root.list_trash()?, Vec::new());
    assert_eq!(
        count_entries_in_dir(&root.internal_trash_dir().join(TRASH_META_SUBDIR))?,
        0
    );
    Ok(())
}

#[cfg(windows)]
fn create_test_dir_link(link_path: &std::path::Path, target_dir: &std::path::Path) -> TestResult {
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link_path)
        .arg(target_dir)
        .status()?;
    if !status.success() {
        return Err("failed to create test NTFS junction".into());
    }
    Ok(())
}

#[cfg(unix)]
fn create_test_dir_link(link_path: &std::path::Path, target_dir: &std::path::Path) -> TestResult {
    std::os::unix::fs::symlink(target_dir, link_path)?;
    Ok(())
}

#[test]
fn empty_trash_rejects_nested_symlink_inside_trashed_directory_without_touching_outside()
-> TestResult {
    let temp = TrashUnitTempDir::create("empty-trash-nested-link-tamper")?;
    let storage = temp.path().join("storage");
    let outside = temp.path().join("outside");
    fs::create_dir_all(&storage)?;
    fs::create_dir_all(&outside)?;
    fs::write(outside.join("outside_secret.txt"), b"must-not-be-touched")?;

    let root = StorageRoot::new(&storage)?;
    root.create_directory("outer")?;
    root.create_directory("outer/inner")?;
    root.create_directory("outer/inner/deep")?;
    let file = root.resolve_non_root("outer/inner/deep/note.txt")?;
    root.atomic_write_bytes(&file, b"trashed-note")?;
    let trashed = root.move_to_trash("outer", TrashReason::Deleted)?;

    let tampered_link = root
        .internal_trash_dir()
        .join(TRASH_ITEMS_SUBDIR)
        .join(trashed.id.as_str())
        .join("inner")
        .join("deep")
        .join("escape_link");
    create_test_dir_link(&tampered_link, &outside)?;

    let result = root.empty_trash();
    let _ = fs::remove_dir(&tampered_link).or_else(|_| fs::remove_file(&tampered_link));

    assert!(matches!(result, Err(ZeexError::InvalidPath { .. })));
    assert_eq!(
        fs::read(outside.join("outside_secret.txt"))?,
        b"must-not-be-touched"
    );
    assert!(
        root.internal_trash_dir()
            .join(TRASH_META_SUBDIR)
            .join(TrashDirectories::meta_file_name(&trashed.id))
            .is_file()
    );
    Ok(())
}
