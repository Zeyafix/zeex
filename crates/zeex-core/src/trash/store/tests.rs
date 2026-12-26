use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::storage::{
    ScopedBeforeTrashLockHookGuard, TRASH_ITEMS_SUBDIR, TRASH_META_SUBDIR, TrashDirectories,
};
use crate::contracts::{ConflictPolicy, ConflictResolution, ZeexError};
use crate::fs::path::StorageRoot;
use crate::trash::types::{RestoreOutcome, TrashItemId, TrashItemMetadata, TrashReason};

pub(super) type TestResult = Result<(), Box<dyn Error>>;
static TRASH_UNIT_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) struct TrashUnitTempDir {
    path: PathBuf,
}

impl TrashUnitTempDir {
    pub(super) fn create(label: &str) -> Result<Self, Box<dyn Error>> {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir
            .parent()
            .and_then(Path::parent)
            .ok_or("failed to resolve workspace root")?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let seq = TRASH_UNIT_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = repo_root.join("temp").join(format!(
            "zeex-trash-unit-{label}-{}-{nanos}-{seq}",
            process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TrashUnitTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub(super) fn count_entries_in_dir(dir: &Path) -> Result<usize, Box<dyn Error>> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut count = 0_usize;
    for entry in fs::read_dir(dir)? {
        let _ = entry?;
        count = count.saturating_add(1);
    }
    Ok(count)
}

#[test]
fn write_ahead_trash_transaction_persists_metadata_before_payload_move_and_cleans_up_on_failure()
-> TestResult {
    let temp = TrashUnitTempDir::create("write-ahead-tx")?;
    let root = StorageRoot::new(temp.path())?;

    let alpha = root.resolve_non_root("alpha.txt")?;
    root.atomic_write_bytes(&alpha, b"write-ahead-payload")?;

    let prepared = root.prepare_trash_metadata(&alpha, TrashReason::Deleted)?;
    let item_id = prepared.metadata.id.clone();
    let meta_path = root
        .internal_trash_dir()
        .join(TRASH_META_SUBDIR)
        .join(TrashDirectories::meta_file_name(&item_id));
    let payload_path = root
        .internal_trash_dir()
        .join(TRASH_ITEMS_SUBDIR)
        .join(item_id.as_str());

    assert!(meta_path.is_file());
    assert!(!payload_path.exists());
    assert_eq!(fs::read(alpha.resolved_path())?, b"write-ahead-payload");
    let parsed_meta: TrashItemMetadata = serde_json::from_slice(&fs::read(&meta_path)?)?;
    assert_eq!(parsed_meta, prepared.metadata);

    let committed = root.commit_trash_move(prepared)?;
    assert_eq!(committed.id, item_id);
    assert!(meta_path.is_file());
    assert!(payload_path.is_file());
    assert!(!alpha.resolved_path().exists());
    assert_eq!(root.list_trash()?, vec![committed]);

    let vanish = root.resolve_non_root("vanish.txt")?;
    root.atomic_write_bytes(&vanish, b"gone-before-move")?;
    let prepared_vanish = root.prepare_trash_metadata(&vanish, TrashReason::Deleted)?;
    let vanish_id = prepared_vanish.metadata.id.clone();
    let vanish_meta_path = root
        .internal_trash_dir()
        .join(TRASH_META_SUBDIR)
        .join(TrashDirectories::meta_file_name(&vanish_id));
    assert!(vanish_meta_path.is_file());

    fs::remove_file(vanish.resolved_path())?;
    let commit_result = root.commit_trash_move(prepared_vanish);
    assert!(matches!(commit_result, Err(ZeexError::NotFound { .. })));
    assert!(!vanish_meta_path.exists());
    assert!(
        !root
            .internal_trash_dir()
            .join(TRASH_ITEMS_SUBDIR)
            .join(vanish_id.as_str())
            .exists()
    );
    Ok(())
}

#[test]
fn partial_source_removal_failure_in_fallback_trash_move_preserves_published_trash_item()
-> TestResult {
    use crate::fs::confined::ScopedRemoveEntryFaultGuard;
    use crate::fs::operations::ScopedForceCrossDeviceMoveGuard;

    let temp = TrashUnitTempDir::create("trash-fallback-partial-cleanup")?;
    let root = StorageRoot::new(temp.path())?;

    root.create_directory("tree_trash")?;
    root.create_directory("tree_trash/part_a")?;
    root.create_directory("tree_trash/part_b")?;
    let alpha = root.resolve_non_root("tree_trash/part_a/alpha.txt")?;
    let beta = root.resolve_non_root("tree_trash/part_b/beta.txt")?;
    root.atomic_write_bytes(&alpha, b"alpha-data")?;
    root.atomic_write_bytes(&beta, b"beta-data")?;

    let force_exdev = ScopedForceCrossDeviceMoveGuard::enable();
    let mut removed_files = 0_usize;
    let remove_fault = ScopedRemoveEntryFaultGuard::install(move |entry_name| {
        if entry_name == "alpha.txt" || entry_name == "beta.txt" {
            if removed_files >= 1 {
                return Some(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "simulated mid-cleanup permission denied",
                ));
            }
            removed_files = removed_files.saturating_add(1);
        }
        None
    });

    let move_result = root.move_to_trash("tree_trash", TrashReason::Deleted);
    drop(remove_fault);
    drop(force_exdev);

    assert!(move_result.is_err());
    assert!(temp.path().join("tree_trash").is_dir());
    let remaining_source_files =
        usize::from(alpha.resolved_path().exists()) + usize::from(beta.resolved_path().exists());
    assert_eq!(remaining_source_files, 1);

    let listed = root.list_trash()?;
    assert_eq!(listed.len(), 1);
    let published = listed
        .first()
        .ok_or("expected preserved published trash item")?
        .clone();
    assert_eq!(root.get_trash_item(&published.id)?, published);

    let payload_dir = root
        .internal_trash_dir()
        .join(TRASH_ITEMS_SUBDIR)
        .join(published.id.as_str());
    assert_eq!(
        fs::read(payload_dir.join("part_a").join("alpha.txt"))?,
        b"alpha-data"
    );
    assert_eq!(
        fs::read(payload_dir.join("part_b").join("beta.txt"))?,
        b"beta-data"
    );

    let restored = root.restore_from_trash(
        &published.id,
        Some(ConflictResolution {
            policy: ConflictPolicy::Rename,
            apply_to_all: false,
        }),
    )?;
    let RestoreOutcome::Restored {
        restored_relative_path,
        ..
    } = restored
    else {
        return Err("expected preserved trash directory to restore cleanly".into());
    };
    assert_eq!(restored_relative_path, "tree_trash (1)");
    assert_eq!(
        fs::read(
            root.resolve_non_root("tree_trash (1)/part_a/alpha.txt")?
                .resolved_path()
        )?,
        b"alpha-data"
    );
    assert_eq!(
        fs::read(
            root.resolve_non_root("tree_trash (1)/part_b/beta.txt")?
                .resolved_path()
        )?,
        b"beta-data"
    );
    Ok(())
}

fn run_commit_interleaving<T, F>(
    temp_path: &Path,
    file_name: &str,
    contents: &[u8],
    reader_op: F,
) -> Result<(TrashItemMetadata, T), Box<dyn Error>>
where
    T: Send + 'static,
    F: FnOnce(&StorageRoot, &TrashItemId) -> Result<T, ZeexError> + Send + 'static,
{
    use std::sync::Barrier;
    use std::sync::atomic::AtomicBool;
    use std::thread;
    use std::time::Duration;

    let writer_root = StorageRoot::new(temp_path)?;
    let reader_root = StorageRoot::new(temp_path)?;

    let file_path = writer_root.resolve_non_root(file_name)?;
    writer_root.atomic_write_bytes(&file_path, contents)?;

    let prepared = writer_root.prepare_trash_metadata(&file_path, TrashReason::Deleted)?;
    let item_id = prepared.metadata.id.clone();
    let meta_path = writer_root
        .internal_trash_dir()
        .join(TRASH_META_SUBDIR)
        .join(TrashDirectories::meta_file_name(&item_id));
    let payload_path = writer_root
        .internal_trash_dir()
        .join(TRASH_ITEMS_SUBDIR)
        .join(item_id.as_str());
    assert!(meta_path.is_file());
    assert!(!payload_path.exists());

    let reader_at_lock = Arc::new(Barrier::new(2));
    let reader_finished = Arc::new(AtomicBool::new(false));

    let hook_meta_path = meta_path.clone();
    let hook_payload_path = payload_path.clone();
    let hook_at_lock = Arc::clone(&reader_at_lock);
    let thread_finished = Arc::clone(&reader_finished);
    let reader_item_id = item_id.clone();

    let reader_handle = thread::spawn(move || -> Result<T, ZeexError> {
        let mut fired = false;
        let _guard = ScopedBeforeTrashLockHookGuard::install(move || {
            if !fired {
                fired = true;
                assert!(hook_meta_path.is_file());
                assert!(!hook_payload_path.exists());
                let _ = hook_at_lock.wait();
            }
        });
        let result = reader_op(&reader_root, &reader_item_id);
        thread_finished.store(true, Ordering::SeqCst);
        result
    });

    let _ = reader_at_lock.wait();
    thread::sleep(Duration::from_millis(40));
    assert!(!reader_finished.load(Ordering::SeqCst));
    assert!(meta_path.is_file());
    assert!(!payload_path.exists());

    let committed = writer_root.commit_trash_move(prepared)?;
    let reader_output = reader_handle
        .join()
        .map_err(|_| "reader thread panicked during commit interleaving")??;
    Ok((committed, reader_output))
}

#[test]
fn concurrent_trash_operations_interleaved_with_commit_never_delete_valid_metadata() -> TestResult {
    let list_temp = TrashUnitTempDir::create("interleave-list")?;
    let (list_committed, listed) =
        run_commit_interleaving(list_temp.path(), "list.txt", b"list-payload", |root, _| {
            root.list_trash()
        })?;
    assert_eq!(listed, vec![list_committed.clone()]);
    let list_verify_root = StorageRoot::new(list_temp.path())?;
    assert!(matches!(
        list_verify_root.restore_from_trash(&list_committed.id, None)?,
        RestoreOutcome::Restored { .. }
    ));
    assert_eq!(
        fs::read(list_temp.path().join("list.txt"))?,
        b"list-payload"
    );

    let get_temp = TrashUnitTempDir::create("interleave-get")?;
    let (get_committed, fetched) =
        run_commit_interleaving(get_temp.path(), "get.txt", b"get-payload", |root, id| {
            root.get_trash_item(id)
        })?;
    assert_eq!(fetched, get_committed);
    let get_verify_root = StorageRoot::new(get_temp.path())?;
    assert!(matches!(
        get_verify_root.restore_from_trash(&get_committed.id, None)?,
        RestoreOutcome::Restored { .. }
    ));
    assert_eq!(fs::read(get_temp.path().join("get.txt"))?, b"get-payload");

    let restore_temp = TrashUnitTempDir::create("interleave-restore")?;
    let (restore_committed, restore_outcome) = run_commit_interleaving(
        restore_temp.path(),
        "restore.txt",
        b"restore-payload",
        |root, id| root.restore_from_trash(id, None),
    )?;
    assert!(matches!(
        restore_outcome,
        RestoreOutcome::Restored { ref item, .. } if item.id == restore_committed.id
    ));
    assert_eq!(
        fs::read(restore_temp.path().join("restore.txt"))?,
        b"restore-payload"
    );
    let restore_verify_root = StorageRoot::new(restore_temp.path())?;
    assert_eq!(restore_verify_root.list_trash()?, Vec::new());

    let perm_temp = TrashUnitTempDir::create("interleave-perm-delete")?;
    let (perm_committed, ()) =
        run_commit_interleaving(perm_temp.path(), "perm.txt", b"perm-payload", |root, id| {
            root.delete_trash_item_permanently(id)
        })?;
    let perm_root = StorageRoot::new(perm_temp.path())?;
    assert_eq!(
        count_entries_in_dir(&perm_root.internal_trash_dir().join(TRASH_ITEMS_SUBDIR))?,
        0
    );
    assert_eq!(
        count_entries_in_dir(&perm_root.internal_trash_dir().join(TRASH_META_SUBDIR))?,
        0
    );
    assert!(matches!(
        perm_root.get_trash_item(&perm_committed.id),
        Err(ZeexError::NotFound { .. })
    ));

    let empty_temp = TrashUnitTempDir::create("interleave-empty")?;
    let (_empty_committed, emptied_count) = run_commit_interleaving(
        empty_temp.path(),
        "empty.txt",
        b"empty-payload",
        |root, _| root.empty_trash(),
    )?;
    assert_eq!(emptied_count, 1);
    let empty_root = StorageRoot::new(empty_temp.path())?;
    assert_eq!(
        count_entries_in_dir(&empty_root.internal_trash_dir().join(TRASH_ITEMS_SUBDIR))?,
        0
    );
    assert_eq!(
        count_entries_in_dir(&empty_root.internal_trash_dir().join(TRASH_META_SUBDIR))?,
        0
    );
    Ok(())
}

#[test]
fn empty_trash_leftover_sweep_preserves_concurrently_committed_item() -> TestResult {
    use crate::fs::confined::ScopedDirSyncFaultGuard;
    use std::sync::Barrier;
    use std::sync::atomic::AtomicBool;
    use std::thread;
    use std::time::Duration;

    let temp = TrashUnitTempDir::create("empty-trash-sweep-race")?;
    let writer_root = StorageRoot::new(temp.path())?;
    let emptier_root = StorageRoot::new(temp.path())?;

    let old_file = writer_root.resolve_non_root("old.txt")?;
    writer_root.atomic_write_bytes(&old_file, b"old-bytes")?;
    let old_item = writer_root.move_to_trash("old.txt", TrashReason::Deleted)?;

    let fresh_file = writer_root.resolve_non_root("fresh.txt")?;
    writer_root.atomic_write_bytes(&fresh_file, b"fresh-payload")?;

    let emptier_in_delete = Arc::new(Barrier::new(2));
    let writer_at_lock = Arc::new(Barrier::new(2));
    let writer_finished = Arc::new(AtomicBool::new(false));

    let old_id = old_item.id.as_str().to_owned();
    let emp_reached = Arc::clone(&emptier_in_delete);
    let emp_wait_writer = Arc::clone(&writer_at_lock);
    let emp_writer_finished = Arc::clone(&writer_finished);
    let emptier_handle = thread::spawn(move || -> Result<u64, ZeexError> {
        let mut paused = false;
        let _guard = ScopedDirSyncFaultGuard::install(move |reported_path| {
            if !paused && reported_path == old_id {
                paused = true;
                let _ = emp_reached.wait();
                let _ = emp_wait_writer.wait();
                thread::sleep(Duration::from_millis(40));
                assert!(!emp_writer_finished.load(Ordering::SeqCst));
            }
            None
        });
        emptier_root.empty_trash()
    });

    let _ = emptier_in_delete.wait();
    let mut hook_fired = false;
    let main_at_lock = Arc::clone(&writer_at_lock);
    let _lock_hook = ScopedBeforeTrashLockHookGuard::install(move || {
        if !hook_fired {
            hook_fired = true;
            let _ = main_at_lock.wait();
        }
    });
    let fresh_item = writer_root.move_to_trash("fresh.txt", TrashReason::Deleted)?;
    writer_finished.store(true, Ordering::SeqCst);

    let emptied = emptier_handle
        .join()
        .map_err(|_| "emptier thread panicked during sweep race")??;
    assert_eq!(emptied, 1);
    assert_eq!(writer_root.list_trash()?, vec![fresh_item.clone()]);
    assert!(matches!(
        writer_root.restore_from_trash(&fresh_item.id, None)?,
        RestoreOutcome::Restored { .. }
    ));
    assert_eq!(fs::read(fresh_file.resolved_path())?, b"fresh-payload");
    Ok(())
}

const ENV_TRASH_CHILD_ROOT: &str = "ZEEX_TEST_CROSS_PROC_TRASH_ROOT";
const ENV_TRASH_CHILD_ITEM_ID: &str = "ZEEX_TEST_CROSS_PROC_TRASH_ITEM_ID";
const ENV_TRASH_CHILD_READY: &str = "ZEEX_TEST_CROSS_PROC_TRASH_READY";

#[test]
fn cross_process_trash_lock_child_helper() -> TestResult {
    let Some(root_raw) = std::env::var_os(ENV_TRASH_CHILD_ROOT) else {
        return Ok(());
    };
    let raw_item_id =
        std::env::var(ENV_TRASH_CHILD_ITEM_ID).map_err(|_| "missing trash child item id")?;
    let ready_path = PathBuf::from(
        std::env::var_os(ENV_TRASH_CHILD_READY).ok_or("missing trash child ready path")?,
    );

    let item_id = TrashItemId::new(raw_item_id)?;
    let root = StorageRoot::new(PathBuf::from(root_raw))?;
    let meta_path = root
        .internal_trash_dir()
        .join(TRASH_META_SUBDIR)
        .join(TrashDirectories::meta_file_name(&item_id));
    let payload_path = root
        .internal_trash_dir()
        .join(TRASH_ITEMS_SUBDIR)
        .join(item_id.as_str());
    assert!(meta_path.is_file());
    assert!(!payload_path.exists());

    let ready_tmp = ready_path.with_extension("tmp");
    fs::write(&ready_tmp, b"ready")?;
    fs::rename(&ready_tmp, &ready_path)?;

    let listed = root.list_trash()?;
    let fetched = root.get_trash_item(&item_id)?;
    assert_eq!(listed.len(), 1);
    let first = listed.first().ok_or("expected committed item in list")?;
    assert_eq!(first.id, item_id);
    assert_eq!(fetched.id, item_id);
    Ok(())
}

#[test]
fn cross_process_trash_lock_prevents_orphan_deletion_during_in_flight_move() -> TestResult {
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    let temp = TrashUnitTempDir::create("cross-proc-trash-lock")?;
    let storage_dir = temp.path().join("storage");
    fs::create_dir_all(&storage_dir)?;
    let ready_file = temp.path().join("trash-child-ready.txt");

    let root = StorageRoot::new(&storage_dir)?;
    let target = root.resolve_non_root("cross_proc.txt")?;
    root.atomic_write_bytes(&target, b"cross-process-trash-bytes")?;

    let prepared = root.prepare_trash_metadata(&target, TrashReason::Deleted)?;
    let item_id = prepared.metadata.id.clone();
    let meta_path = root
        .internal_trash_dir()
        .join(TRASH_META_SUBDIR)
        .join(TrashDirectories::meta_file_name(&item_id));
    let payload_path = root
        .internal_trash_dir()
        .join(TRASH_ITEMS_SUBDIR)
        .join(item_id.as_str());
    assert!(meta_path.is_file());
    assert!(!payload_path.exists());

    let current_exe = std::env::current_exe()?;
    let mut child = Command::new(current_exe)
        .arg("--exact")
        .arg("trash::store::tests::cross_process_trash_lock_child_helper")
        .arg("--nocapture")
        .env(ENV_TRASH_CHILD_ROOT, &storage_dir)
        .env(ENV_TRASH_CHILD_ITEM_ID, item_id.as_str())
        .env(ENV_TRASH_CHILD_READY, &ready_file)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let deadline = Instant::now() + Duration::from_secs(15);
    while !ready_file.is_file() {
        if let Some(status) = child.try_wait()? {
            let output = child.wait_with_output()?;
            return Err(format!(
                "trash child exited early with {status}: stdout={}, stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return Err("timed out waiting for trash child readiness".into());
        }
        thread::sleep(Duration::from_millis(10));
    }

    thread::sleep(Duration::from_millis(200));
    assert!(child.try_wait()?.is_none());
    assert!(meta_path.is_file());
    assert!(!payload_path.exists());

    let committed = root.commit_trash_move(prepared)?;
    assert_eq!(committed.id, item_id);

    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(format!(
            "trash child failed with {}: stdout={}, stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }

    assert!(matches!(
        root.restore_from_trash(&committed.id, None)?,
        RestoreOutcome::Restored { .. }
    ));
    assert_eq!(
        fs::read(target.resolved_path())?,
        b"cross-process-trash-bytes"
    );
    Ok(())
}

#[test]
fn move_many_to_trash_rolls_back_earlier_entries_when_mid_batch_move_fails() -> TestResult {
    use crate::fs::confined::ScopedDirSyncFaultGuard;

    let temp = TrashUnitTempDir::create("batch-rollback-mid-failure")?;
    let root = StorageRoot::new(temp.path())?;

    let alpha = root.resolve_non_root("a.txt")?;
    let beta = root.resolve_non_root("b.txt")?;
    let gamma = root.resolve_non_root("c.txt")?;
    root.atomic_write_bytes(&alpha, b"alpha-bytes")?;
    root.atomic_write_bytes(&beta, b"beta-bytes")?;
    root.atomic_write_bytes(&gamma, b"gamma-bytes")?;

    let mut first_trash_id: Option<String> = None;
    let sync_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
        if reported_path.starts_with("trash-") {
            if let Some(first_id) = first_trash_id.as_deref() {
                if reported_path != first_id {
                    return Some(io::Error::other("simulated second item trash sync failure"));
                }
            } else {
                first_trash_id = Some(reported_path.to_owned());
            }
        }
        None
    });

    let result = root.move_many_to_trash(&["a.txt", "b.txt", "c.txt"], TrashReason::Deleted);
    drop(sync_fault);

    assert!(matches!(result, Err(ZeexError::Internal { .. })));
    assert_eq!(fs::read(alpha.resolved_path())?, b"alpha-bytes");
    assert_eq!(fs::read(beta.resolved_path())?, b"beta-bytes");
    assert_eq!(fs::read(gamma.resolved_path())?, b"gamma-bytes");
    assert_eq!(root.list_trash()?, Vec::new());
    Ok(())
}

#[test]
fn restore_overwrite_rolls_back_replaced_entry_when_restore_publish_fails() -> TestResult {
    use crate::fs::confined::ScopedDirSyncFaultGuard;

    let temp = TrashUnitTempDir::create("restore-overwrite-rollback")?;
    let root = StorageRoot::new(temp.path())?;

    root.create_directory("nested")?;
    let target = root.resolve_non_root("nested/doc.txt")?;
    root.atomic_write_bytes(&target, b"version-one")?;
    let v1_item = root.move_to_trash("nested/doc.txt", TrashReason::Deleted)?;
    root.atomic_write_bytes(&target, b"version-two")?;

    let sync_fault = ScopedDirSyncFaultGuard::install(|reported_path| {
        if reported_path == "nested" {
            Some(io::Error::other(
                "simulated ancestor dir sync failure before restore move",
            ))
        } else {
            None
        }
    });

    let restore_result = root.restore_from_trash(
        &v1_item.id,
        Some(ConflictResolution {
            policy: ConflictPolicy::Overwrite,
            apply_to_all: false,
        }),
    );
    drop(sync_fault);

    assert!(matches!(restore_result, Err(ZeexError::Internal { .. })));
    assert_eq!(fs::read(target.resolved_path())?, b"version-two");
    assert_eq!(root.list_trash()?, vec![v1_item.clone()]);

    let retry = root.restore_from_trash(
        &v1_item.id,
        Some(ConflictResolution {
            policy: ConflictPolicy::Overwrite,
            apply_to_all: false,
        }),
    )?;
    assert!(matches!(retry, RestoreOutcome::Restored { .. }));
    assert_eq!(fs::read(target.resolved_path())?, b"version-one");
    Ok(())
}

#[test]
fn move_validated_to_trash_locked_distinguishes_source_intact_from_destination_published()
-> TestResult {
    use crate::fs::confined::{ScopedDirSyncFaultGuard, ScopedRemoveEntryFaultGuard};
    use crate::fs::operations::ScopedForceCrossDeviceMoveGuard;

    let temp = TrashUnitTempDir::create("locked-move-error-distinction")?;
    let root = StorageRoot::new(temp.path())?;

    let intact = root.resolve_non_root("intact.txt")?;
    root.atomic_write_bytes(&intact, b"intact-bytes")?;
    root.create_directory("published_dir")?;
    let published_file = root.resolve_non_root("published_dir/item.txt")?;
    root.atomic_write_bytes(&published_file, b"published-bytes")?;
    let published_dir = root.resolve_non_root("published_dir")?;

    let force_exdev = ScopedForceCrossDeviceMoveGuard::enable();
    {
        let lock = root.acquire_trash_lock()?;
        let mut trash_sync_calls = 0_usize;
        let sync_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
            if reported_path.starts_with("trash-") {
                trash_sync_calls = trash_sync_calls.saturating_add(1);
                if trash_sync_calls == 2 {
                    return Some(io::Error::other(
                        "simulated destination items dir sync failure",
                    ));
                }
            }
            None
        });
        let intact_err =
            root.move_validated_to_trash_locked(&lock, &intact, TrashReason::OverwrittenByRestore);
        drop(sync_fault);
        assert!(matches!(intact_err, Err(ZeexError::Internal { .. })));
    }
    assert_eq!(fs::read(intact.resolved_path())?, b"intact-bytes");
    assert_eq!(
        count_entries_in_dir(&root.internal_trash_dir().join(TRASH_ITEMS_SUBDIR))?,
        0
    );
    assert_eq!(
        count_entries_in_dir(&root.internal_trash_dir().join(TRASH_META_SUBDIR))?,
        0
    );
    assert_eq!(root.list_trash()?, Vec::new());

    {
        let lock = root.acquire_trash_lock()?;
        let remove_fault = ScopedRemoveEntryFaultGuard::install(|entry_name| {
            if entry_name == "item.txt" {
                Some(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "simulated source removal failure after publish",
                ))
            } else {
                None
            }
        });
        let published_err = root.move_validated_to_trash_locked(
            &lock,
            &published_dir,
            TrashReason::OverwrittenByRestore,
        );
        drop(remove_fault);
        assert!(published_err.is_err());
    }
    drop(force_exdev);

    assert_eq!(
        fs::read(published_file.resolved_path())?,
        b"published-bytes"
    );
    let listed = root.list_trash()?;
    assert_eq!(listed.len(), 1);
    let preserved = listed
        .first()
        .ok_or("expected preserved published trash item")?
        .clone();
    let restored = root.restore_from_trash(
        &preserved.id,
        Some(ConflictResolution {
            policy: ConflictPolicy::Rename,
            apply_to_all: false,
        }),
    )?;
    assert!(matches!(
        restored,
        RestoreOutcome::Restored {
            ref restored_relative_path,
            ..
        } if restored_relative_path == "published_dir (1)"
    ));
    assert_eq!(
        fs::read(temp.path().join("published_dir (1)/item.txt"))?,
        b"published-bytes"
    );
    Ok(())
}
