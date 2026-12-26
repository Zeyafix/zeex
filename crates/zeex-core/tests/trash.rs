#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::fs::{
    INTERNAL_TEMP_DIR_NAME, INTERNAL_TRASH_DIR_NAME, StorageRoot, validate_entry_name,
};
use zeex_core::trash::{
    BatchTransferOutcome, ConflictActionInput, ConflictOperation, RestoreOutcome,
    SingleTransferOutcome, TRASH_LOCK_FILE_NAME, TransferEntryOutcome, TransferItem, TrashItemId,
    TrashItemMetadata, TrashReason, generate_non_conflicting_name,
};
use zeex_core::{ConflictPolicy, ConflictResolution, StorageEntryKind, ZeexError};

type TestResult = Result<(), Box<dyn Error>>;
static TEST_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn create(name: &str) -> Result<Self, Box<dyn Error>> {
        let root = repo_root()?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let sequence = TEST_DIR_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = root.join("temp").join(format!(
            "zeex-trash-{name}-{}-{nanos}-{sequence}",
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

fn write_storage_file(root: &StorageRoot, relative_path: &str, bytes: &[u8]) -> TestResult {
    let target = root.resolve_non_root(relative_path)?;
    root.atomic_write_bytes(&target, bytes)?;
    Ok(())
}

fn read_storage_file(root: &StorageRoot, relative_path: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let target = root.resolve_non_root(relative_path)?;
    Ok(fs::read(target.resolved_path())?)
}

fn count_entries_in_dir(dir: &Path) -> Result<usize, Box<dyn Error>> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut count = 0;
    for entry in fs::read_dir(dir)? {
        let _ = entry?;
        count += 1;
    }
    Ok(count)
}

fn resolution_once(policy: ConflictPolicy) -> ConflictResolution {
    ConflictResolution {
        policy,
        apply_to_all: false,
    }
}

fn assert_trash_empty(root: &StorageRoot) -> TestResult {
    assert_eq!(root.list_trash()?, Vec::<TrashItemMetadata>::new());
    Ok(())
}

#[test]
fn reserves_internal_trash_directory_from_direct_user_access_and_root_listing() -> TestResult {
    let temp = TempTestDir::create("reserve-trash-dir")?;
    let root = StorageRoot::new(temp.path())?;

    let reserved_candidates = [
        INTERNAL_TRASH_DIR_NAME,
        ".ZEEX-TRASH",
        ".zeex-trash/items",
        ".zeex-trash/meta/item.json",
        ".Zeex-Trash/escaped.txt",
    ];
    for candidate in reserved_candidates {
        let resolved = root.resolve(candidate)?;
        assert!(root.is_path_read_only(resolved.relative_path()));
        assert!(matches!(
            root.create_file(candidate),
            Err(ZeexError::ReadOnlyPath { .. })
        ));
        assert!(matches!(
            root.create_directory(candidate),
            Err(ZeexError::ReadOnlyPath { .. })
        ));
        assert!(matches!(
            root.move_to_trash(candidate, TrashReason::Deleted),
            Err(ZeexError::ReadOnlyPath { .. })
        ));
    }

    for invalid_id in ["", "   ", "../escape", "nested/id", "item.json"] {
        assert!(matches!(
            TrashItemId::new(invalid_id),
            Err(ZeexError::InvalidIdentifier { .. })
        ));
    }

    write_storage_file(&root, "visible.txt", b"hello")?;
    write_storage_file(&root, "removable.txt", b"trash-me")?;
    let trashed = root.move_to_trash("removable.txt", TrashReason::Deleted)?;
    assert!(root.internal_trash_dir().is_dir());

    let root_entries = root.list_directory("")?;
    assert!(root_entries.iter().any(|entry| entry.name == "visible.txt"));
    let trash_entry = root_entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(INTERNAL_TRASH_DIR_NAME))
        .ok_or("expected .zeex-trash to be visible in root listing")?;
    assert!(trash_entry.hidden);
    assert!(trash_entry.readonly);
    assert_eq!(
        trash_entry.protection,
        zeex_core::PathProtection::InternalReadOnly
    );
    let temp_entry = root_entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(INTERNAL_TEMP_DIR_NAME))
        .ok_or("expected .zeex-temp to be visible in root listing")?;
    assert!(temp_entry.hidden);
    assert!(temp_entry.readonly);
    assert_eq!(
        temp_entry.protection,
        zeex_core::PathProtection::InternalReadOnly
    );

    assert!(matches!(
        root.copy_entry_with_conflict("visible.txt", ".zeex-trash/injected.txt", None),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    assert!(matches!(
        root.move_entry_with_conflict("visible.txt", ".zeex-trash/injected.txt", None),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    assert_eq!(root.get_trash_item(&trashed.id)?, trashed);
    Ok(())
}

#[test]
fn delete_moves_file_and_directory_to_trash_and_restores_reversibly() -> TestResult {
    let temp = TempTestDir::create("delete-and-restore")?;
    let root = StorageRoot::new(temp.path())?;
    assert_trash_empty(&root)?;

    root.create_directory("notes")?;
    write_storage_file(&root, "notes/readme.txt", b"important-notes")?;
    root.create_directory("project")?;
    root.create_directory("project/src")?;
    write_storage_file(&root, "project/src/main.rs", b"fn main() {}")?;
    write_storage_file(&root, "project/data.bin", b"0123456789")?;

    let trashed_file = root.move_to_trash("notes/readme.txt", TrashReason::Deleted)?;
    assert_eq!(trashed_file.original_relative_path, "notes/readme.txt");
    assert_eq!(trashed_file.original_name, "readme.txt");
    assert_eq!(trashed_file.kind, StorageEntryKind::File);
    assert_eq!(trashed_file.size_bytes, 15);
    assert_eq!(trashed_file.reason, TrashReason::Deleted);

    let trashed_dir = root.move_to_trash("project", TrashReason::Deleted)?;
    assert_eq!(trashed_dir.original_relative_path, "project");
    assert_eq!(trashed_dir.original_name, "project");
    assert_eq!(trashed_dir.kind, StorageEntryKind::Directory);
    assert_eq!(trashed_dir.size_bytes, 22);
    assert_eq!(trashed_dir.reason, TrashReason::Deleted);

    let items_dir = root.internal_trash_dir().join("items");
    let meta_dir = root.internal_trash_dir().join("meta");
    assert!(items_dir.join(trashed_file.id.as_str()).is_file());
    assert!(items_dir.join(trashed_dir.id.as_str()).is_dir());
    assert!(
        meta_dir
            .join(format!("{}.json", trashed_file.id.as_str()))
            .is_file()
    );
    assert!(
        meta_dir
            .join(format!("{}.json", trashed_dir.id.as_str()))
            .is_file()
    );
    let mut temp_entries = Vec::new();
    for entry in fs::read_dir(root.internal_temp_dir())? {
        let entry = entry?;
        temp_entries.push(entry.file_name().to_string_lossy().into_owned());
    }
    assert_eq!(temp_entries, vec![String::from(TRASH_LOCK_FILE_NAME)]);

    let listed = root.list_trash()?;
    assert_eq!(listed, vec![trashed_dir.clone(), trashed_file.clone()]);

    let restored_file = root.restore_from_trash(&trashed_file.id, None)?;
    assert_eq!(
        restored_file,
        RestoreOutcome::Restored {
            item: trashed_file.clone(),
            restored_relative_path: String::from("notes/readme.txt"),
            applied_policy: None,
            overwritten_trash_item_id: None,
        }
    );
    assert_eq!(
        read_storage_file(&root, "notes/readme.txt")?,
        b"important-notes"
    );

    let restored_dir = root.restore_from_trash(&trashed_dir.id, None)?;
    assert_eq!(
        restored_dir,
        RestoreOutcome::Restored {
            item: trashed_dir.clone(),
            restored_relative_path: String::from("project"),
            applied_policy: None,
            overwritten_trash_item_id: None,
        }
    );
    assert_eq!(
        read_storage_file(&root, "project/src/main.rs")?,
        b"fn main() {}"
    );
    assert_eq!(read_storage_file(&root, "project/data.bin")?, b"0123456789");
    assert_trash_empty(&root)?;
    assert!(matches!(
        root.get_trash_item(&trashed_file.id),
        Err(ZeexError::NotFound { .. })
    ));
    Ok(())
}

#[test]
fn move_many_to_trash_validates_duplicates_root_overlap_and_missing_paths() -> TestResult {
    let temp = TempTestDir::create("batch-trash")?;
    let root = StorageRoot::new(temp.path())?;

    write_storage_file(&root, "batch-a.txt", b"aaa")?;
    write_storage_file(&root, "batch-b.txt", b"bbbb")?;
    root.create_directory("batch-dir")?;
    write_storage_file(&root, "batch-dir/nested.txt", b"ccccc")?;

    assert!(matches!(
        root.move_many_to_trash(&["batch-a.txt", ""], TrashReason::Deleted),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.move_many_to_trash(&["batch-a.txt", "missing.txt"], TrashReason::Deleted),
        Err(ZeexError::NotFound { .. })
    ));
    assert!(matches!(
        root.move_many_to_trash(&["batch-a.txt", "batch-a.txt"], TrashReason::Deleted),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.move_many_to_trash(&["batch-dir", "batch-dir/nested.txt"], TrashReason::Deleted),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert_eq!(read_storage_file(&root, "batch-a.txt")?, b"aaa");
    assert_eq!(read_storage_file(&root, "batch-dir/nested.txt")?, b"ccccc");
    assert_trash_empty(&root)?;

    let batch_trashed = root.move_many_to_trash(
        &["batch-a.txt", "batch-b.txt", "batch-dir"],
        TrashReason::Deleted,
    )?;
    assert_eq!(batch_trashed.len(), 3);

    let listed = root.list_trash()?;
    assert_eq!(listed.len(), 3);
    assert_eq!(listed.first(), batch_trashed.get(2));
    assert_eq!(listed.get(1), batch_trashed.get(1));
    assert_eq!(listed.get(2), batch_trashed.first());
    Ok(())
}

#[test]
fn restore_recreates_deleted_parent_directories_safely() -> TestResult {
    let temp = TempTestDir::create("restore-recreates-parents")?;
    let root = StorageRoot::new(temp.path())?;

    root.create_directory("deep")?;
    root.create_directory("deep/level1")?;
    root.create_directory("deep/level1/level2")?;
    write_storage_file(&root, "deep/level1/level2/secret.txt", b"nested-payload")?;
    write_storage_file(&root, "deep/keep.txt", b"keep-me")?;

    let trashed_secret =
        root.move_to_trash("deep/level1/level2/secret.txt", TrashReason::Deleted)?;
    let trashed_deep = root.move_to_trash("deep", TrashReason::Deleted)?;
    assert!(matches!(
        root.entry_metadata("deep"),
        Err(ZeexError::NotFound { .. })
    ));

    let restored_secret = root.restore_from_trash(&trashed_secret.id, None)?;
    assert_eq!(
        restored_secret,
        RestoreOutcome::Restored {
            item: trashed_secret,
            restored_relative_path: String::from("deep/level1/level2/secret.txt"),
            applied_policy: None,
            overwritten_trash_item_id: None,
        }
    );
    assert_eq!(
        read_storage_file(&root, "deep/level1/level2/secret.txt")?,
        b"nested-payload"
    );

    let conflict_outcome = root.restore_from_trash(&trashed_deep.id, None)?;
    let RestoreOutcome::Conflict { prompt } = conflict_outcome else {
        return Err("expected restore conflict when parent folder was recreated".into());
    };
    assert_eq!(prompt.operation, ConflictOperation::Restore);
    assert_eq!(prompt.source_relative_path, "deep");
    assert_eq!(prompt.destination_relative_path, "deep");
    assert_eq!(prompt.source_kind, StorageEntryKind::Directory);
    assert_eq!(prompt.existing_kind, StorageEntryKind::Directory);
    assert_eq!(prompt.suggested_rename_relative_path, "deep (1)");
    assert_eq!(prompt.trash_item_id, Some(trashed_deep.id.clone()));

    let skipped = root.restore_from_trash(
        &trashed_deep.id,
        Some(resolution_once(ConflictPolicy::Skip)),
    )?;
    assert_eq!(
        skipped,
        RestoreOutcome::Skipped {
            item: trashed_deep.clone(),
            existing_relative_path: String::from("deep"),
        }
    );
    assert_eq!(root.get_trash_item(&trashed_deep.id)?, trashed_deep);

    let renamed = root.restore_from_trash(
        &trashed_deep.id,
        Some(resolution_once(ConflictPolicy::Rename)),
    )?;
    assert_eq!(
        renamed,
        RestoreOutcome::Restored {
            item: trashed_deep,
            restored_relative_path: String::from("deep (1)"),
            applied_policy: Some(ConflictPolicy::Rename),
            overwritten_trash_item_id: None,
        }
    );
    assert_eq!(read_storage_file(&root, "deep (1)/keep.txt")?, b"keep-me");
    assert_eq!(
        read_storage_file(&root, "deep/level1/level2/secret.txt")?,
        b"nested-payload"
    );
    Ok(())
}

#[test]
fn restore_overwrite_is_reversible_and_rejects_file_blocking_parent() -> TestResult {
    let temp = TempTestDir::create("restore-overwrite-reversible")?;
    let root = StorageRoot::new(temp.path())?;

    write_storage_file(&root, "versioned.txt", b"version-one")?;
    let trashed_v1 = root.move_to_trash("versioned.txt", TrashReason::Deleted)?;
    write_storage_file(&root, "versioned.txt", b"version-two")?;

    let overwrite_restore = root.restore_from_trash(
        &trashed_v1.id,
        Some(resolution_once(ConflictPolicy::Overwrite)),
    )?;
    let RestoreOutcome::Restored {
        restored_relative_path,
        applied_policy,
        overwritten_trash_item_id,
        ..
    } = overwrite_restore
    else {
        return Err("expected restored outcome on overwrite".into());
    };
    assert_eq!(restored_relative_path, "versioned.txt");
    assert_eq!(applied_policy, Some(ConflictPolicy::Overwrite));
    let replaced_v2_id =
        overwritten_trash_item_id.ok_or("expected overwritten trash item id on restore")?;
    assert_eq!(
        root.get_trash_item(&replaced_v2_id)?.reason,
        TrashReason::OverwrittenByRestore
    );
    assert_eq!(read_storage_file(&root, "versioned.txt")?, b"version-one");

    let undo_overwrite = root.restore_from_trash(
        &replaced_v2_id,
        Some(resolution_once(ConflictPolicy::Overwrite)),
    )?;
    assert!(matches!(undo_overwrite, RestoreOutcome::Restored { .. }));
    assert_eq!(read_storage_file(&root, "versioned.txt")?, b"version-two");

    root.create_directory("blocked")?;
    write_storage_file(&root, "blocked/child.txt", b"orphaned")?;
    let blocked_child = root.move_to_trash("blocked/child.txt", TrashReason::Deleted)?;
    let _ = root.move_to_trash("blocked", TrashReason::Deleted)?;
    write_storage_file(&root, "blocked", b"now-a-regular-file")?;
    assert!(matches!(
        root.restore_from_trash(&blocked_child.id, None),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert_eq!(root.get_trash_item(&blocked_child.id)?, blocked_child);
    Ok(())
}

#[test]
fn overwrite_policy_moves_replaced_entry_to_trash_before_replacing() -> TestResult {
    let temp = TempTestDir::create("overwrite-policy")?;
    let root = StorageRoot::new(temp.path())?;

    root.create_directory("src")?;
    root.create_directory("dst")?;
    write_storage_file(&root, "src/doc.txt", b"new-copy-content")?;
    write_storage_file(&root, "dst/doc.txt", b"original-content")?;

    let prompt_outcome = root.copy_entry_with_conflict("src/doc.txt", "dst/doc.txt", None)?;
    let SingleTransferOutcome::Conflict { prompt } = prompt_outcome else {
        return Err("expected conflict prompt when resolution is omitted".into());
    };
    assert_eq!(prompt.operation, ConflictOperation::Copy);
    assert_eq!(prompt.source_relative_path, "src/doc.txt");
    assert_eq!(prompt.destination_relative_path, "dst/doc.txt");
    assert_eq!(prompt.source_kind, StorageEntryKind::File);
    assert_eq!(prompt.existing_kind, StorageEntryKind::File);
    assert_eq!(prompt.suggested_rename_relative_path, "dst/doc (1).txt");
    assert_eq!(prompt.trash_item_id, None);
    assert_eq!(
        read_storage_file(&root, "dst/doc.txt")?,
        b"original-content"
    );

    let copy_overwrite = root.copy_entry_with_conflict(
        "src/doc.txt",
        "dst/doc.txt",
        Some(resolution_once(ConflictPolicy::Overwrite)),
    )?;
    let SingleTransferOutcome::Completed {
        entry:
            TransferEntryOutcome::Copied {
                report,
                applied_policy,
                overwritten_trash_item_id,
            },
    } = copy_overwrite
    else {
        return Err("expected Copied outcome on copy overwrite".into());
    };
    assert_eq!(report.destination_relative_path, "dst/doc.txt");
    assert_eq!(applied_policy, Some(ConflictPolicy::Overwrite));
    let copy_replaced_id =
        overwritten_trash_item_id.ok_or("expected overwritten trash item id after copy")?;
    let copy_replaced_meta = root.get_trash_item(&copy_replaced_id)?;
    assert_eq!(copy_replaced_meta.original_relative_path, "dst/doc.txt");
    assert_eq!(copy_replaced_meta.reason, TrashReason::OverwrittenByCopy);
    assert_eq!(
        read_storage_file(&root, "dst/doc.txt")?,
        b"new-copy-content"
    );

    write_storage_file(&root, "src/move-doc.txt", b"moved-version")?;
    let move_overwrite = root.move_entry_with_conflict(
        "src/move-doc.txt",
        "dst/doc.txt",
        Some(resolution_once(ConflictPolicy::Overwrite)),
    )?;
    let SingleTransferOutcome::Completed {
        entry:
            TransferEntryOutcome::Moved {
                report: move_report,
                applied_policy: move_policy,
                overwritten_trash_item_id: move_replaced_id,
            },
    } = move_overwrite
    else {
        return Err("expected Moved outcome on move overwrite".into());
    };
    assert_eq!(move_report.destination_relative_path, "dst/doc.txt");
    assert_eq!(move_policy, Some(ConflictPolicy::Overwrite));
    let move_replaced_id =
        move_replaced_id.ok_or("expected overwritten trash item id after move")?;
    assert_eq!(
        root.get_trash_item(&move_replaced_id)?.reason,
        TrashReason::OverwrittenByMove
    );
    assert_eq!(read_storage_file(&root, "dst/doc.txt")?, b"moved-version");
    assert!(matches!(
        root.entry_metadata("src/move-doc.txt"),
        Err(ZeexError::NotFound { .. })
    ));

    let restored_original = root.restore_from_trash(
        &copy_replaced_id,
        Some(resolution_once(ConflictPolicy::Overwrite)),
    )?;
    assert!(matches!(restored_original, RestoreOutcome::Restored { .. }));
    assert_eq!(
        read_storage_file(&root, "dst/doc.txt")?,
        b"original-content"
    );
    Ok(())
}

#[test]
fn overwrite_handles_cross_kind_replacement_and_blocks_self_overwrite() -> TestResult {
    let temp = TempTestDir::create("overwrite-cross-kind")?;
    let root = StorageRoot::new(temp.path())?;

    root.create_directory("src")?;
    root.create_directory("dst")?;
    root.create_directory("dst/bundle")?;
    write_storage_file(&root, "dst/bundle/inside.txt", b"old-dir-file")?;
    write_storage_file(&root, "src/bundle", b"file-replaces-dir")?;
    write_storage_file(&root, "dst/same.txt", b"stay-intact")?;

    let cross_kind = root.copy_entry_with_conflict(
        "src/bundle",
        "dst/bundle",
        Some(resolution_once(ConflictPolicy::Overwrite)),
    )?;
    let SingleTransferOutcome::Completed {
        entry:
            TransferEntryOutcome::Copied {
                overwritten_trash_item_id: Some(replaced_dir_id),
                ..
            },
    } = cross_kind
    else {
        return Err("expected cross-kind overwrite to record trashed directory".into());
    };
    assert_eq!(
        root.get_trash_item(&replaced_dir_id)?.kind,
        StorageEntryKind::Directory
    );
    assert_eq!(
        read_storage_file(&root, "dst/bundle")?,
        b"file-replaces-dir"
    );

    let _ = root.restore_from_trash(
        &replaced_dir_id,
        Some(resolution_once(ConflictPolicy::Overwrite)),
    )?;
    assert_eq!(
        read_storage_file(&root, "dst/bundle/inside.txt")?,
        b"old-dir-file"
    );

    assert!(matches!(
        root.copy_entry_with_conflict(
            "dst/same.txt",
            "dst/same.txt",
            Some(resolution_once(ConflictPolicy::Overwrite)),
        ),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.move_entry_with_conflict(
            "dst/same.txt",
            "dst/same.txt",
            Some(resolution_once(ConflictPolicy::Overwrite)),
        ),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert_eq!(read_storage_file(&root, "dst/same.txt")?, b"stay-intact");

    assert!(matches!(
        root.copy_entry_with_conflict(
            "dst/bundle",
            "dst/bundle/nested",
            Some(resolution_once(ConflictPolicy::Rename)),
        ),
        Err(ZeexError::InvalidPath { .. })
    ));
    Ok(())
}

#[test]
fn skip_policy_preserves_existing_destination_untouched() -> TestResult {
    let temp = TempTestDir::create("skip-policy")?;
    let root = StorageRoot::new(temp.path())?;

    root.create_directory("src")?;
    root.create_directory("dst")?;
    write_storage_file(&root, "src/file.txt", b"incoming")?;
    write_storage_file(&root, "dst/file.txt", b"existing")?;
    root.create_directory("src/folder")?;
    write_storage_file(&root, "src/folder/a.txt", b"incoming-dir")?;
    root.create_directory("dst/folder")?;
    write_storage_file(&root, "dst/folder/b.txt", b"existing-dir")?;

    let copy_skipped = root.copy_entry_with_conflict(
        "src/file.txt",
        "dst/file.txt",
        Some(resolution_once(ConflictPolicy::Skip)),
    )?;
    assert_eq!(
        copy_skipped,
        SingleTransferOutcome::Completed {
            entry: TransferEntryOutcome::Skipped {
                source_relative_path: String::from("src/file.txt"),
                destination_relative_path: String::from("dst/file.txt"),
            },
        }
    );
    assert_eq!(read_storage_file(&root, "dst/file.txt")?, b"existing");
    assert_eq!(read_storage_file(&root, "src/file.txt")?, b"incoming");

    let move_skipped = root.move_entry_with_conflict(
        "src/folder",
        "dst/folder",
        Some(resolution_once(ConflictPolicy::Skip)),
    )?;
    assert_eq!(
        move_skipped,
        SingleTransferOutcome::Completed {
            entry: TransferEntryOutcome::Skipped {
                source_relative_path: String::from("src/folder"),
                destination_relative_path: String::from("dst/folder"),
            },
        }
    );
    assert_eq!(
        read_storage_file(&root, "dst/folder/b.txt")?,
        b"existing-dir"
    );
    assert!(matches!(
        root.entry_metadata("dst/folder/a.txt"),
        Err(ZeexError::NotFound { .. })
    ));
    assert_eq!(
        read_storage_file(&root, "src/folder/a.txt")?,
        b"incoming-dir"
    );
    assert_trash_empty(&root)?;
    Ok(())
}

fn assert_generated_rename_cases(root: &StorageRoot) -> TestResult {
    write_storage_file(root, "report.txt", b"v0")?;
    assert_eq!(
        generate_non_conflicting_name(root, "", "report.txt", StorageEntryKind::File)?,
        "report (1).txt"
    );
    write_storage_file(root, "report (1).txt", b"v1")?;
    assert_eq!(
        root.generate_non_conflicting_name("", "report.txt", StorageEntryKind::File)?,
        "report (2).txt"
    );

    write_storage_file(root, ".env", b"KEY=0")?;
    assert_eq!(
        generate_non_conflicting_name(root, "", ".env", StorageEntryKind::File)?,
        ".env (1)"
    );
    write_storage_file(root, ".env (1)", b"KEY=1")?;
    assert_eq!(
        generate_non_conflicting_name(root, "", ".env", StorageEntryKind::File)?,
        ".env (2)"
    );

    write_storage_file(root, ".config.json", b"{}")?;
    assert_eq!(
        generate_non_conflicting_name(root, "", ".config.json", StorageEntryKind::File)?,
        ".config (1).json"
    );

    write_storage_file(root, "archive.tar.gz", b"gz0")?;
    assert_eq!(
        generate_non_conflicting_name(root, "", "archive.tar.gz", StorageEntryKind::File)?,
        "archive.tar (1).gz"
    );
    write_storage_file(root, "archive.tar (1).gz", b"gz1")?;
    assert_eq!(
        generate_non_conflicting_name(root, "", "archive.tar.gz", StorageEntryKind::File)?,
        "archive.tar (2).gz"
    );

    write_storage_file(root, "Makefile", b"all:")?;
    assert_eq!(
        generate_non_conflicting_name(root, "", "Makefile", StorageEntryKind::File)?,
        "Makefile (1)"
    );

    root.create_directory("Photos")?;
    assert_eq!(
        generate_non_conflicting_name(root, "", "Photos", StorageEntryKind::Directory)?,
        "Photos (1)"
    );
    root.create_directory("Photos (1)")?;
    assert_eq!(
        generate_non_conflicting_name(root, "", "Photos", StorageEntryKind::Directory)?,
        "Photos (2)"
    );

    root.create_directory("backup.2026")?;
    let backup_renamed =
        generate_non_conflicting_name(root, "", "backup.2026", StorageEntryKind::Directory)?;
    assert_eq!(backup_renamed, "backup.2026 (1)");
    validate_entry_name(&backup_renamed)?;
    Ok(())
}

#[test]
fn rename_policy_generates_deterministic_collision_free_names_for_files_and_dirs() -> TestResult {
    let temp = TempTestDir::create("rename-policy")?;
    let root = StorageRoot::new(temp.path())?;
    assert_generated_rename_cases(&root)?;

    assert!(matches!(
        generate_non_conflicting_name(&root, "", "CON", StorageEntryKind::File),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        generate_non_conflicting_name(&root, "", "../escape.txt", StorageEntryKind::File),
        Err(ZeexError::InvalidPath { .. })
    ));

    let duplicated_file = root.copy_entry_with_conflict(
        "report.txt",
        "report.txt",
        Some(resolution_once(ConflictPolicy::Rename)),
    )?;
    let SingleTransferOutcome::Completed {
        entry:
            TransferEntryOutcome::Copied {
                report,
                applied_policy,
                overwritten_trash_item_id,
            },
    } = duplicated_file
    else {
        return Err("expected Copied outcome on file rename copy".into());
    };
    assert_eq!(report.destination_relative_path, "report (2).txt");
    assert_eq!(applied_policy, Some(ConflictPolicy::Rename));
    assert_eq!(overwritten_trash_item_id, None);
    assert_eq!(read_storage_file(&root, "report (2).txt")?, b"v0");

    write_storage_file(&root, "Photos/img.bin", b"pixels")?;
    let duplicated_dir = root.copy_entry_with_conflict(
        "Photos",
        "Photos",
        Some(resolution_once(ConflictPolicy::Rename)),
    )?;
    let SingleTransferOutcome::Completed {
        entry: TransferEntryOutcome::Copied {
            report: dir_report, ..
        },
    } = duplicated_dir
    else {
        return Err("expected Copied outcome on directory rename copy".into());
    };
    assert_eq!(dir_report.destination_relative_path, "Photos (2)");
    assert_eq!(read_storage_file(&root, "Photos (2)/img.bin")?, b"pixels");

    write_storage_file(&root, "incoming.txt", b"from-move")?;
    let moved_rename = root.move_entry_with_conflict(
        "incoming.txt",
        "report.txt",
        Some(resolution_once(ConflictPolicy::Rename)),
    )?;
    let SingleTransferOutcome::Completed {
        entry:
            TransferEntryOutcome::Moved {
                report: move_report,
                ..
            },
    } = moved_rename
    else {
        return Err("expected Moved outcome on rename move".into());
    };
    assert_eq!(move_report.destination_relative_path, "report (3).txt");
    assert_eq!(read_storage_file(&root, "report (3).txt")?, b"from-move");
    assert!(matches!(
        root.entry_metadata("incoming.txt"),
        Err(ZeexError::NotFound { .. })
    ));
    Ok(())
}

#[test]
fn batch_conflict_resolution_honors_apply_to_all_and_reports_pending_conflict() -> TestResult {
    let temp = TempTestDir::create("batch-conflicts")?;
    let root = StorageRoot::new(temp.path())?;

    root.create_directory("src")?;
    root.create_directory("dst")?;
    write_storage_file(&root, "src/ok1.txt", b"ok1")?;
    write_storage_file(&root, "src/c1.txt", b"new-c1")?;
    write_storage_file(&root, "src/ok2.txt", b"ok2")?;
    write_storage_file(&root, "src/c2.txt", b"new-c2")?;
    write_storage_file(&root, "src/c3.txt", b"new-c3")?;
    write_storage_file(&root, "dst/c1.txt", b"old-c1")?;
    write_storage_file(&root, "dst/c2.txt", b"old-c2")?;
    write_storage_file(&root, "dst/c3.txt", b"old-c3")?;

    let items = vec![
        TransferItem::new("src/ok1.txt", "dst/ok1.txt"),
        TransferItem::new("src/c1.txt", "dst/c1.txt"),
        TransferItem::new("src/ok2.txt", "dst/ok2.txt"),
        TransferItem::new("src/c2.txt", "dst/c2.txt"),
        TransferItem::new("src/c3.txt", "dst/c3.txt"),
    ];

    let step1 = root.copy_entries_with_conflicts(&items, ConflictActionInput::Prompt)?;
    let BatchTransferOutcome::PendingConflict {
        completed: step1_completed,
        conflict: step1_conflict,
        remaining: step1_remaining,
    } = step1
    else {
        return Err("expected pending conflict at c1.txt".into());
    };
    assert_eq!(step1_completed.len(), 1);
    assert_eq!(step1_conflict.destination_relative_path, "dst/c1.txt");
    assert_eq!(
        step1_conflict.suggested_rename_relative_path,
        "dst/c1 (1).txt"
    );
    assert_eq!(step1_remaining.len(), 4);

    let step2 = root.copy_entries_with_conflicts(
        &step1_remaining,
        ConflictActionInput::Single(ConflictResolution {
            policy: ConflictPolicy::Skip,
            apply_to_all: false,
        }),
    )?;
    let BatchTransferOutcome::PendingConflict {
        completed: step2_completed,
        conflict: step2_conflict,
        remaining: step2_remaining,
    } = step2
    else {
        return Err("expected pending conflict at c2.txt after single skip".into());
    };
    assert_eq!(step2_completed.len(), 2);
    assert!(matches!(
        step2_completed.first(),
        Some(TransferEntryOutcome::Skipped { .. })
    ));
    assert_eq!(step2_conflict.destination_relative_path, "dst/c2.txt");
    assert_eq!(step2_remaining.len(), 2);

    let step3 = root.copy_entries_with_conflicts(
        &step2_remaining,
        ConflictActionInput::apply_to_all(ConflictPolicy::Rename),
    )?;
    let BatchTransferOutcome::Completed(step3_report) = step3 else {
        return Err("expected batch completion when apply_to_all is enabled".into());
    };
    assert_eq!(step3_report.entries.len(), 2);
    assert_eq!(
        step3_report.applied_to_all_policy,
        Some(ConflictPolicy::Rename)
    );
    assert_eq!(read_storage_file(&root, "dst/ok1.txt")?, b"ok1");
    assert_eq!(read_storage_file(&root, "dst/c1.txt")?, b"old-c1");
    assert_eq!(read_storage_file(&root, "dst/ok2.txt")?, b"ok2");
    assert_eq!(read_storage_file(&root, "dst/c2.txt")?, b"old-c2");
    assert_eq!(read_storage_file(&root, "dst/c2 (1).txt")?, b"new-c2");
    assert_eq!(read_storage_file(&root, "dst/c3.txt")?, b"old-c3");
    assert_eq!(read_storage_file(&root, "dst/c3 (1).txt")?, b"new-c3");
    Ok(())
}

#[test]
fn per_conflict_move_batch_and_json_roundtrip_preserve_decisions_and_trash_records() -> TestResult {
    let temp = TempTestDir::create("per-conflict-move-batch")?;
    let root = StorageRoot::new(temp.path())?;

    root.create_directory("move_src")?;
    root.create_directory("move_dst")?;
    write_storage_file(&root, "move_src/a.txt", b"move-a")?;
    write_storage_file(&root, "move_src/b.txt", b"move-b")?;
    write_storage_file(&root, "move_src/c.txt", b"move-c")?;
    write_storage_file(&root, "move_src/d.txt", b"move-d")?;
    write_storage_file(&root, "move_dst/a.txt", b"prev-a")?;
    write_storage_file(&root, "move_dst/c.txt", b"prev-c")?;
    write_storage_file(&root, "move_dst/d.txt", b"prev-d")?;

    let move_items = vec![
        TransferItem::new("move_src/a.txt", "move_dst/a.txt"),
        TransferItem::new("move_src/b.txt", "move_dst/b.txt"),
        TransferItem::new("move_src/c.txt", "move_dst/c.txt"),
        TransferItem::new("move_src/d.txt", "move_dst/d.txt"),
    ];
    let per_conflict = ConflictActionInput::PerConflict(vec![
        ConflictResolution {
            policy: ConflictPolicy::Skip,
            apply_to_all: false,
        },
        ConflictResolution {
            policy: ConflictPolicy::Overwrite,
            apply_to_all: true,
        },
    ]);
    let encoded_input = serde_json::to_string(&per_conflict)?;
    let decoded_input: ConflictActionInput = serde_json::from_str(&encoded_input)?;
    assert_eq!(decoded_input, per_conflict);

    let move_batch = root.move_entries_with_conflicts(&move_items, per_conflict)?;
    let encoded_outcome = serde_json::to_string(&move_batch)?;
    let decoded_outcome: BatchTransferOutcome = serde_json::from_str(&encoded_outcome)?;
    assert_eq!(decoded_outcome, move_batch);

    let BatchTransferOutcome::Completed(move_report) = move_batch else {
        return Err("expected move batch completion".into());
    };
    assert_eq!(move_report.entries.len(), 4);
    assert_eq!(
        move_report.applied_to_all_policy,
        Some(ConflictPolicy::Overwrite)
    );
    assert_eq!(read_storage_file(&root, "move_dst/a.txt")?, b"prev-a");
    assert_eq!(read_storage_file(&root, "move_src/a.txt")?, b"move-a");
    assert_eq!(read_storage_file(&root, "move_dst/b.txt")?, b"move-b");
    assert_eq!(read_storage_file(&root, "move_dst/c.txt")?, b"move-c");
    assert_eq!(read_storage_file(&root, "move_dst/d.txt")?, b"move-d");

    let trash_items = root.list_trash()?;
    assert_eq!(trash_items.len(), 2);
    assert!(
        trash_items
            .iter()
            .all(|item| item.reason == TrashReason::OverwrittenByMove)
    );
    let encoded_meta = serde_json::to_string(&trash_items)?;
    let decoded_meta: Vec<TrashItemMetadata> = serde_json::from_str(&encoded_meta)?;
    assert_eq!(decoded_meta, trash_items);
    Ok(())
}

#[test]
fn permanent_delete_and_empty_trash_remove_items_and_metadata_cleanly() -> TestResult {
    let temp = TempTestDir::create("permanent-delete-and-empty")?;
    let root = StorageRoot::new(temp.path())?;

    assert_eq!(root.empty_trash()?, 0);

    write_storage_file(&root, "one.txt", b"first")?;
    write_storage_file(&root, "two.txt", b"second")?;
    root.create_directory("folder")?;
    write_storage_file(&root, "folder/nested.txt", b"third")?;

    let item_one = root.move_to_trash("one.txt", TrashReason::Deleted)?;
    let item_two = root.move_to_trash("two.txt", TrashReason::Deleted)?;
    let item_folder = root.move_to_trash("folder", TrashReason::Deleted)?;
    assert_eq!(root.list_trash()?.len(), 3);

    root.delete_trash_item_permanently(&item_one.id)?;
    assert!(matches!(
        root.get_trash_item(&item_one.id),
        Err(ZeexError::NotFound { .. })
    ));
    assert!(matches!(
        root.delete_trash_item_permanently(&item_one.id),
        Err(ZeexError::NotFound { .. })
    ));
    assert!(matches!(
        root.restore_from_trash(&item_one.id, None),
        Err(ZeexError::NotFound { .. })
    ));

    let items_dir = root.internal_trash_dir().join("items");
    let meta_dir = root.internal_trash_dir().join("meta");
    assert!(!items_dir.join(item_one.id.as_str()).exists());
    assert!(
        !meta_dir
            .join(format!("{}.json", item_one.id.as_str()))
            .exists()
    );

    let remaining = root.list_trash()?;
    assert_eq!(remaining, vec![item_folder, item_two]);

    let emptied_count = root.empty_trash()?;
    assert_eq!(emptied_count, 2);
    assert_trash_empty(&root)?;
    assert_eq!(count_entries_in_dir(&items_dir)?, 0);
    assert_eq!(count_entries_in_dir(&meta_dir)?, 0);
    assert_eq!(root.empty_trash()?, 0);
    Ok(())
}

fn create_escape_dir_link(link_path: &Path, target_dir: &Path) -> Result<(), Box<dyn Error>> {
    #[cfg(windows)]
    {
        let output = process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link_path)
            .arg(target_dir)
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("failed to create NTFS junction: {stderr}").into());
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(target_dir, link_path)?;
        Ok(())
    }
}

struct RemoveEscapeLinkOnDrop(PathBuf);

impl Drop for RemoveEscapeLinkOnDrop {
    fn drop(&mut self) {
        if fs::remove_dir(&self.0).is_err() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

#[test]
fn trash_operations_reject_tampered_trash_directory_links_without_touching_outside() -> TestResult {
    let tampered_trash_temp = TempTestDir::create("trash-dir-link-escape")?;
    let tampered_storage = tampered_trash_temp.path().join("storage");
    let tampered_outside = tampered_trash_temp.path().join("outside");
    fs::create_dir_all(&tampered_storage)?;
    fs::create_dir_all(&tampered_outside)?;
    fs::write(tampered_outside.join("secret.txt"), b"outside-secret")?;

    let trash_link = tampered_storage.join(INTERNAL_TRASH_DIR_NAME);
    create_escape_dir_link(&trash_link, &tampered_outside)?;
    let _trash_link_guard = RemoveEscapeLinkOnDrop(trash_link);

    let tampered_root = StorageRoot::new(&tampered_storage)?;
    write_storage_file(&tampered_root, "victim.txt", b"stay-put")?;
    let probe_id = TrashItemId::new("trash-0000000000000001-00000001-0000000000000001-00000001")?;

    assert!(matches!(
        tampered_root.move_to_trash("victim.txt", TrashReason::Deleted),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        tampered_root.list_trash(),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        tampered_root.get_trash_item(&probe_id),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        tampered_root.restore_from_trash(&probe_id, None),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        tampered_root.delete_trash_item_permanently(&probe_id),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        tampered_root.empty_trash(),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert_eq!(
        read_storage_file(&tampered_root, "victim.txt")?,
        b"stay-put"
    );
    assert_eq!(
        fs::read(tampered_outside.join("secret.txt"))?,
        b"outside-secret"
    );
    Ok(())
}

#[test]
fn trash_operations_reject_symlink_and_junction_targets_parents_and_payloads() -> TestResult {
    let temp = TempTestDir::create("trash-entry-and-parent-escape")?;
    let storage_dir = temp.path().join("storage");
    let outside_dir = temp.path().join("outside");
    fs::create_dir_all(&storage_dir)?;
    fs::create_dir_all(&outside_dir)?;
    fs::write(outside_dir.join("secret.txt"), b"outside-secret")?;

    let root = StorageRoot::new(&storage_dir)?;
    write_storage_file(&root, "inside.txt", b"inside")?;
    root.create_directory("bag")?;
    root.create_directory("safe")?;
    write_storage_file(&root, "safe/note.txt", b"restore-me")?;
    write_storage_file(&root, "tamper.txt", b"tamper-me")?;

    let escape_dir_path = storage_dir.join("escape_dir");
    create_escape_dir_link(&escape_dir_path, &outside_dir)?;
    let _escape_guard = RemoveEscapeLinkOnDrop(escape_dir_path);

    let nested_link_path = storage_dir.join("bag").join("nested_link");
    create_escape_dir_link(&nested_link_path, &outside_dir)?;
    let _nested_guard = RemoveEscapeLinkOnDrop(nested_link_path);

    assert!(matches!(
        root.move_to_trash("escape_dir", TrashReason::Deleted),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.move_to_trash("escape_dir/secret.txt", TrashReason::Deleted),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.move_to_trash("bag", TrashReason::Deleted),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.copy_entry_with_conflict("inside.txt", "escape_dir/copied.txt", None),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.move_entry_with_conflict("inside.txt", "escape_dir/moved.txt", None),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!outside_dir.join("copied.txt").exists());
    assert!(!outside_dir.join("moved.txt").exists());

    let trashed_note = root.move_to_trash("safe/note.txt", TrashReason::Deleted)?;
    let safe_path = storage_dir.join("safe");
    let saved_safe_path = storage_dir.join("saved_safe");
    fs::rename(&safe_path, &saved_safe_path)?;
    create_escape_dir_link(&safe_path, &outside_dir)?;
    let _safe_guard = RemoveEscapeLinkOnDrop(safe_path);

    assert!(matches!(
        root.restore_from_trash(&trashed_note.id, None),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!outside_dir.join("note.txt").exists());
    assert_eq!(root.get_trash_item(&trashed_note.id)?, trashed_note);

    let trashed_tamper = root.move_to_trash("tamper.txt", TrashReason::Deleted)?;
    let tampered_payload = root
        .internal_trash_dir()
        .join("items")
        .join(trashed_tamper.id.as_str());
    fs::remove_file(&tampered_payload)?;
    create_escape_dir_link(&tampered_payload, &outside_dir)?;
    let _payload_guard = RemoveEscapeLinkOnDrop(tampered_payload);

    assert!(matches!(
        root.restore_from_trash(&trashed_tamper.id, None),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.delete_trash_item_permanently(&trashed_tamper.id),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.empty_trash(),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert_eq!(fs::read(outside_dir.join("secret.txt"))?, b"outside-secret");

    Ok(())
}

fn write_orphan_trash_metadata(
    root: &StorageRoot,
    id_str: &str,
    original_relative_path: &str,
    original_name: &str,
    kind: StorageEntryKind,
    size_bytes: u64,
) -> Result<(TrashItemId, PathBuf), Box<dyn Error>> {
    let meta_dir = root.internal_trash_dir().join("meta");
    let items_dir = root.internal_trash_dir().join("items");
    fs::create_dir_all(&meta_dir)?;
    fs::create_dir_all(&items_dir)?;

    let id = TrashItemId::new(id_str)?;
    let metadata = TrashItemMetadata {
        id: id.clone(),
        volume_id: zeex_core::VolumeId::primary(),
        original_relative_path: original_relative_path.to_owned(),
        original_name: original_name.to_owned(),
        kind,
        size_bytes,
        deleted_unix_secs: 1_700_000_000,
        reason: TrashReason::Deleted,
    };
    let meta_path = meta_dir.join(format!("{id_str}.json"));
    fs::write(&meta_path, serde_json::to_vec_pretty(&metadata)?)?;
    Ok((id, meta_path))
}

#[test]
fn pre_move_crash_orphan_metadata_is_reconciled_without_breaking_valid_items_or_original_file()
-> TestResult {
    let temp = TempTestDir::create("trash-pre-move-crash")?;
    let root = StorageRoot::new(temp.path())?;

    write_storage_file(&root, "original.txt", b"untouched-original")?;
    write_storage_file(&root, "valid.txt", b"really-trashed")?;
    let valid_item = root.move_to_trash("valid.txt", TrashReason::Deleted)?;

    let (orphan_list_id, orphan_list_meta) = write_orphan_trash_metadata(
        &root,
        "trash-0000000000000001-00000001-0000000000000001-00000001",
        "original.txt",
        "original.txt",
        StorageEntryKind::File,
        18,
    )?;

    let listed = root.list_trash()?;
    assert_eq!(listed, vec![valid_item.clone()]);
    assert!(!orphan_list_meta.exists());
    assert_eq!(
        read_storage_file(&root, "original.txt")?,
        b"untouched-original"
    );
    assert!(matches!(
        root.get_trash_item(&orphan_list_id),
        Err(ZeexError::NotFound { .. })
    ));

    let (orphan_restore_id, orphan_restore_meta) = write_orphan_trash_metadata(
        &root,
        "trash-0000000000000002-00000002-0000000000000002-00000002",
        "original.txt",
        "original.txt",
        StorageEntryKind::File,
        18,
    )?;
    assert!(matches!(
        root.restore_from_trash(&orphan_restore_id, None),
        Err(ZeexError::NotFound { .. })
    ));
    assert!(!orphan_restore_meta.exists());
    assert_eq!(
        read_storage_file(&root, "original.txt")?,
        b"untouched-original"
    );

    let (orphan_get_id, orphan_get_meta) = write_orphan_trash_metadata(
        &root,
        "trash-0000000000000003-00000003-0000000000000003-00000003",
        "original.txt",
        "original.txt",
        StorageEntryKind::File,
        18,
    )?;
    assert!(matches!(
        root.get_trash_item(&orphan_get_id),
        Err(ZeexError::NotFound { .. })
    ));
    assert!(!orphan_get_meta.exists());
    assert_eq!(
        read_storage_file(&root, "original.txt")?,
        b"untouched-original"
    );

    let restored = root.restore_from_trash(&valid_item.id, None)?;
    assert!(matches!(restored, RestoreOutcome::Restored { .. }));
    assert_eq!(read_storage_file(&root, "valid.txt")?, b"really-trashed");
    assert_trash_empty(&root)?;
    Ok(())
}

#[test]
fn post_move_state_remains_listable_and_restorable_after_reopening_storage_root() -> TestResult {
    let temp = TempTestDir::create("trash-post-move-restart")?;
    let (file_item, dir_item) = {
        let root = StorageRoot::new(temp.path())?;
        write_storage_file(&root, "photo.bin", b"durable-photo-bytes")?;
        root.create_directory("archive")?;
        root.create_directory("archive/sub")?;
        write_storage_file(&root, "archive/sub/report.txt", b"durable-report")?;

        let file_item = root.move_to_trash("photo.bin", TrashReason::Deleted)?;
        let dir_item = root.move_to_trash("archive", TrashReason::Deleted)?;
        (file_item, dir_item)
    };

    let reopened = StorageRoot::new(temp.path())?;
    let listed = reopened.list_trash()?;
    assert_eq!(listed, vec![dir_item.clone(), file_item.clone()]);

    let restored_file = reopened.restore_from_trash(&file_item.id, None)?;
    assert!(matches!(restored_file, RestoreOutcome::Restored { .. }));
    assert_eq!(
        read_storage_file(&reopened, "photo.bin")?,
        b"durable-photo-bytes"
    );

    let restored_dir = reopened.restore_from_trash(&dir_item.id, None)?;
    assert!(matches!(restored_dir, RestoreOutcome::Restored { .. }));
    assert_eq!(
        read_storage_file(&reopened, "archive/sub/report.txt")?,
        b"durable-report"
    );
    assert_trash_empty(&reopened)?;
    Ok(())
}

#[test]
fn interrupted_permanent_delete_and_interrupted_restore_reconcile_cleanly() -> TestResult {
    let temp = TempTestDir::create("trash-interrupted-delete-restore")?;
    let root = StorageRoot::new(temp.path())?;

    write_storage_file(&root, "doomed1.txt", b"d1")?;
    write_storage_file(&root, "doomed2.txt", b"d2")?;
    write_storage_file(&root, "doomed3.txt", b"d3")?;
    write_storage_file(&root, "keeper.txt", b"keep")?;

    let doomed1 = root.move_to_trash("doomed1.txt", TrashReason::Deleted)?;
    let doomed2 = root.move_to_trash("doomed2.txt", TrashReason::Deleted)?;
    let doomed3 = root.move_to_trash("doomed3.txt", TrashReason::Deleted)?;
    let keeper = root.move_to_trash("keeper.txt", TrashReason::Deleted)?;

    let items_dir = root.internal_trash_dir().join("items");
    let meta_dir = root.internal_trash_dir().join("meta");

    fs::remove_file(items_dir.join(doomed1.id.as_str()))?;
    root.delete_trash_item_permanently(&doomed1.id)?;
    assert!(
        !meta_dir
            .join(format!("{}.json", doomed1.id.as_str()))
            .exists()
    );
    assert_eq!(root.get_trash_item(&keeper.id)?, keeper);

    fs::remove_file(items_dir.join(doomed2.id.as_str()))?;
    let listed_after_interrupted_delete = root.list_trash()?;
    assert_eq!(
        listed_after_interrupted_delete,
        vec![keeper.clone(), doomed3.clone()]
    );
    assert!(
        !meta_dir
            .join(format!("{}.json", doomed2.id.as_str()))
            .exists()
    );

    fs::remove_file(items_dir.join(doomed3.id.as_str()))?;
    let emptied = root.empty_trash()?;
    assert_eq!(emptied, 1);
    assert_eq!(count_entries_in_dir(&items_dir)?, 0);
    assert_eq!(count_entries_in_dir(&meta_dir)?, 0);
    assert_trash_empty(&root)?;

    write_storage_file(&root, "recovered.txt", b"restored-content")?;
    let recovered = root.move_to_trash("recovered.txt", TrashReason::Deleted)?;
    fs::rename(
        items_dir.join(recovered.id.as_str()),
        temp.path().join("recovered.txt"),
    )?;
    let recovered_meta = meta_dir.join(format!("{}.json", recovered.id.as_str()));
    assert!(recovered_meta.is_file());

    let reopened = StorageRoot::new(temp.path())?;
    assert_trash_empty(&reopened)?;
    assert!(!recovered_meta.exists());
    assert_eq!(
        read_storage_file(&reopened, "recovered.txt")?,
        b"restored-content"
    );
    Ok(())
}

#[test]
fn concurrent_cross_handle_trash_moves_and_reconciling_reads_preserve_every_item() -> TestResult {
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Barrier};
    use std::thread;

    let temp = TempTestDir::create("concurrent-trash-moves-reads")?;
    let writer_root = StorageRoot::new(temp.path())?;
    let reader_root = StorageRoot::new(temp.path())?;

    let item_count: usize = 24;
    for index in 0..item_count {
        let relative = format!("concurrent-{index:02}.txt");
        let payload = format!("payload-{index:02}");
        write_storage_file(&writer_root, &relative, payload.as_bytes())?;
    }

    let start = Arc::new(Barrier::new(2));
    let done = Arc::new(AtomicBool::new(false));
    let reader_start = Arc::clone(&start);
    let reader_done = Arc::clone(&done);

    let reader_handle = thread::spawn(move || -> Result<(), ZeexError> {
        let _ = reader_start.wait();
        while !reader_done.load(Ordering::Acquire) {
            let listed = reader_root.list_trash()?;
            for item in listed {
                let _ = reader_root.get_trash_item(&item.id)?;
            }
        }
        let _ = reader_root.list_trash()?;
        Ok(())
    });

    let _ = start.wait();
    let mut trashed = Vec::with_capacity(item_count);
    for index in 0..item_count {
        let relative = format!("concurrent-{index:02}.txt");
        trashed.push(writer_root.move_to_trash(&relative, TrashReason::Deleted)?);
    }
    done.store(true, Ordering::Release);

    reader_handle
        .join()
        .map_err(|_| "concurrent trash reader thread panicked")??;

    let listed = writer_root.list_trash()?;
    assert_eq!(listed.len(), item_count);

    for (index, item) in trashed.iter().enumerate() {
        let expected_path = format!("concurrent-{index:02}.txt");
        let expected_payload = format!("payload-{index:02}");
        assert_eq!(writer_root.get_trash_item(&item.id)?, *item);
        let restored = writer_root.restore_from_trash(&item.id, None)?;
        assert!(matches!(restored, RestoreOutcome::Restored { .. }));
        assert_eq!(
            read_storage_file(&writer_root, &expected_path)?,
            expected_payload.as_bytes()
        );
    }
    assert_trash_empty(&writer_root)?;
    Ok(())
}
