use std::fs::{self, File};

use zeex_core::fs::{INTERNAL_TEMP_DIR_NAME, INTERNAL_TRASH_DIR_NAME, PathProtection, StorageRoot};
use zeex_core::{StorageEntryKind, TrashReason, ZeexError};

use crate::support::{TempTestDir, TestResult};

#[test]
fn lists_large_directory_with_ten_thousand_entries_deterministically() -> TestResult {
    let temp = TempTestDir::create("ten-thousand-entries")?;
    let root = StorageRoot::new(temp.path())?;

    let probe = root.resolve_non_root("probe.txt")?;
    root.atomic_write_bytes(&probe, b"ensure-temp-dir-exists")?;
    assert!(root.internal_temp_dir().is_dir());

    let root_entries = root.list_directory("")?;
    let temp_entry = root_entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(INTERNAL_TEMP_DIR_NAME))
        .ok_or("expected .zeex-temp to be visible in root listing")?;
    assert!(temp_entry.hidden);
    assert!(temp_entry.readonly);
    assert_eq!(temp_entry.protection, PathProtection::InternalReadOnly);

    root.create_directory("bulk")?;
    let bulk_abs = root.resolve("bulk")?.resolved_path().to_path_buf();

    for dir_name in ["Zeta", "alpha", "Beta", "delta"] {
        fs::create_dir(bulk_abs.join(dir_name))?;
    }

    let file_count: usize = 10_000;
    for index in 0..file_count {
        let file = File::create(bulk_abs.join(format!("item-{index:05}.txt")))?;
        drop(file);
    }

    let entries = root.list_directory("bulk")?;
    assert_eq!(entries.len(), file_count + 4);

    let first_four_names: Vec<&str> = entries
        .iter()
        .take(4)
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(first_four_names, vec!["alpha", "Beta", "delta", "Zeta"]);
    for dir_entry in entries.iter().take(4) {
        assert_eq!(dir_entry.kind, StorageEntryKind::Directory);
        assert_eq!(dir_entry.size_bytes, 0);
    }

    let first_file = entries.get(4).ok_or("missing first file entry")?;
    assert_eq!(first_file.name, "item-00000.txt");
    assert_eq!(first_file.relative_path, "bulk/item-00000.txt");
    assert_eq!(first_file.kind, StorageEntryKind::File);

    let last_file = entries.last().ok_or("missing last file entry")?;
    assert_eq!(last_file.name, "item-09999.txt");
    assert_eq!(last_file.relative_path, "bulk/item-09999.txt");
    assert_eq!(last_file.kind, StorageEntryKind::File);

    let second_pass = root.list_directory("bulk")?;
    assert_eq!(entries, second_pass);

    #[cfg(unix)]
    {
        root.create_directory("tiebreak")?;
        root.create_file("tiebreak/alpha.txt")?;
        root.create_file("tiebreak/Alpha.txt")?;
        let tiebreak_entries = root.list_directory("tiebreak")?;
        let names: Vec<&str> = tiebreak_entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["Alpha.txt", "alpha.txt"]);
    }

    Ok(())
}

fn assert_critical_mutations_rejected(root: &StorageRoot) -> TestResult {
    assert!(matches!(
        root.create_file(".zeex-temp/new.txt"),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    assert!(matches!(
        root.create_directory(".zeex-trash/new-dir"),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    assert!(matches!(
        root.rename_entry(".zeex-temp/inspect.txt", ".zeex-temp/other.txt"),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    assert!(matches!(
        root.rename_entry(INTERNAL_TEMP_DIR_NAME, "stolen-temp"),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    assert!(matches!(
        root.move_entry(".zeex-temp/inspect.txt", "moved-out.txt"),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    assert!(matches!(
        root.copy_entry("copied-inspect.txt", ".zeex-temp/copied.txt"),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    assert!(matches!(
        root.move_to_trash(".zeex-temp/inspect.txt", TrashReason::Deleted),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    assert!(matches!(
        root.move_to_trash(INTERNAL_TRASH_DIR_NAME, TrashReason::Deleted),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    assert!(matches!(
        root.rename_entry("os-readonly.txt", "renamed-ro.txt"),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    assert!(matches!(
        root.move_to_trash("os-readonly.txt", TrashReason::Deleted),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    let ro_resolved = root.resolve_non_root("os-readonly.txt")?;
    assert!(matches!(
        root.atomic_write_bytes(&ro_resolved, b"overwrite"),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    Ok(())
}

#[test]
fn lists_all_hidden_entries_and_enforces_read_only_protection_for_critical_paths() -> TestResult {
    let temp = TempTestDir::create("hidden-and-readonly")?;
    let root = StorageRoot::new(temp.path())?;

    root.create_file(".nomedia")?;
    root.create_file(".env")?;
    root.create_directory(".git")?;
    root.create_file(".git/config")?;
    root.create_directory(".hidden-dir")?;
    root.create_file(".hidden-dir/doc.txt")?;
    root.create_file("scratch.txt")?;

    let probe = root.resolve_non_root("scratch.txt")?;
    root.atomic_write_bytes(&probe, b"hello")?;
    let trashed = root.move_to_trash("scratch.txt", TrashReason::Deleted)?;
    assert!(root.internal_temp_dir().is_dir());
    assert!(root.internal_trash_dir().is_dir());

    fs::write(
        root.internal_temp_dir().join("inspect.txt"),
        b"readonly-log",
    )?;

    let ro_abs = temp.path().join("os-readonly.txt");
    fs::write(&ro_abs, b"immutable")?;
    let orig_perms = fs::metadata(&ro_abs)?.permissions();
    let mut ro_perms = orig_perms.clone();
    ro_perms.set_readonly(true);
    fs::set_permissions(&ro_abs, ro_perms)?;

    let entries = root.list_directory("")?;
    let find = |name: &str| entries.iter().find(|entry| entry.name == name);

    let nomedia = find(".nomedia").ok_or("missing .nomedia")?;
    assert!(nomedia.hidden && !nomedia.readonly && nomedia.protection == PathProtection::None);
    let git = find(".git").ok_or("missing .git")?;
    assert!(git.hidden && !git.readonly && git.protection == PathProtection::None);
    let env_file = find(".env").ok_or("missing .env")?;
    assert!(env_file.hidden && !env_file.readonly);
    let temp_dir = find(INTERNAL_TEMP_DIR_NAME).ok_or("missing .zeex-temp")?;
    assert!(
        temp_dir.hidden
            && temp_dir.readonly
            && temp_dir.protection == PathProtection::InternalReadOnly
    );
    let trash_dir = find(INTERNAL_TRASH_DIR_NAME).ok_or("missing .zeex-trash")?;
    assert!(
        trash_dir.hidden
            && trash_dir.readonly
            && trash_dir.protection == PathProtection::InternalReadOnly
    );
    let os_ro = find("os-readonly.txt").ok_or("missing os-readonly.txt")?;
    assert!(!os_ro.hidden && os_ro.readonly && os_ro.protection == PathProtection::SystemReadOnly);

    root.rename_entry(".env", ".env.local")?;
    root.copy_entry(".nomedia", ".hidden-dir/.nomedia")?;
    root.move_entry(".env.local", ".hidden-dir/.env.local")?;
    let moved_hidden = root.move_to_trash(".hidden-dir/.env.local", TrashReason::Deleted)?;
    assert_eq!(moved_hidden.original_name, ".env.local");

    let temp_children = root.list_directory(INTERNAL_TEMP_DIR_NAME)?;
    assert!(temp_children.iter().any(|entry| entry.name == "inspect.txt"
        && entry.readonly
        && entry.protection == PathProtection::InternalReadOnly));
    root.copy_entry(".zeex-temp/inspect.txt", "copied-inspect.txt")?;
    assert_eq!(
        fs::read(temp.path().join("copied-inspect.txt"))?,
        b"readonly-log"
    );
    root.copy_entry(INTERNAL_TEMP_DIR_NAME, "copied-temp-dir")?;
    assert_eq!(
        fs::read(temp.path().join("copied-temp-dir/inspect.txt"))?,
        b"readonly-log"
    );
    root.copy_entry("os-readonly.txt", "copied-os-ro.txt")?;
    assert_eq!(
        fs::read(temp.path().join("copied-os-ro.txt"))?,
        b"immutable"
    );

    let result = assert_critical_mutations_rejected(&root);
    fs::set_permissions(&ro_abs, orig_perms)?;
    result?;
    assert_eq!(root.get_trash_item(&trashed.id)?, trashed);
    Ok(())
}
