use std::fs;

use zeex_core::ZeexError;
use zeex_core::fs::{
    INTERNAL_TEMP_DIR_NAME, INTERNAL_TRASH_DIR_NAME, PathProtection, StorageRoot,
    validate_entry_name,
};

use crate::support::{TempTestDir, TestResult};

fn assert_internal_paths_are_read_only(root: &StorageRoot) -> TestResult {
    for protected in [
        INTERNAL_TEMP_DIR_NAME,
        ".zeex-temp/injected.tmp",
        ".ZEEX-TEMP/injected.tmp",
        INTERNAL_TRASH_DIR_NAME,
        ".zeex-trash/injected.tmp",
    ] {
        let resolved = root.resolve(protected)?;
        assert!(root.is_path_read_only(resolved.relative_path()));
        assert_eq!(
            root.path_protection(resolved.relative_path()),
            PathProtection::InternalReadOnly
        );
        assert!(matches!(
            root.create_file(protected),
            Err(ZeexError::ReadOnlyPath { .. })
        ));
        assert!(matches!(
            root.create_directory(protected),
            Err(ZeexError::ReadOnlyPath { .. })
        ));
        assert!(matches!(
            root.atomic_write_bytes(&resolved, b"blocked"),
            Err(ZeexError::ReadOnlyPath { .. })
        ));
    }
    Ok(())
}

#[test]
fn rejects_path_traversal_and_absolute_escape_attempts() -> TestResult {
    let temp = TempTestDir::create("path-traversal")?;
    let missing_root = temp.path().join("does-not-exist");
    assert!(matches!(
        StorageRoot::new(&missing_root),
        Err(ZeexError::NotFound { .. })
    ));

    let file_as_root = temp.path().join("not-a-dir.txt");
    fs::write(&file_as_root, b"plain-file")?;
    assert!(matches!(
        StorageRoot::new(&file_as_root),
        Err(ZeexError::InvalidPath { .. })
    ));

    let storage_dir = temp.path().join("storage");
    fs::create_dir(&storage_dir)?;
    let root = StorageRoot::new(&storage_dir)?;

    let invalid_paths = [
        "   ",
        "/",
        "/etc/passwd",
        "\\",
        "\\Windows\\System32",
        "\\\\server\\share\\file.txt",
        "C:secret.txt",
        "C:/Windows/win.ini",
        "C:\\Windows\\win.ini",
        "..",
        "../outside.txt",
        "sub/../../outside.txt",
        "sub/../sibling.txt",
        ".",
        "./file.txt",
        "sub/./file.txt",
        "sub\\file.txt",
        "a//b",
        "a/",
        "a/   /b",
        "bad\0name.txt",
        "bad\nname.txt",
        "bad\rname.txt",
        "bad\x1fname.txt",
        "file:stream",
        "star*.txt",
        "question?.txt",
        "pipe|name.txt",
        "angle<name>.txt",
        "quote\"name.txt",
        "trailing.",
        "trailing ",
        "CON",
        "nul.txt",
        "COM1",
        "lpt9.log",
    ];

    for candidate in invalid_paths {
        assert!(
            matches!(root.resolve(candidate), Err(ZeexError::InvalidPath { .. })),
            "expected InvalidPath for candidate {candidate:?}"
        );
    }
    assert_internal_paths_are_read_only(&root)?;

    assert!(matches!(
        validate_entry_name("a/b"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        validate_entry_name("a\\b"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        validate_entry_name(".."),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        validate_entry_name("."),
        Err(ZeexError::InvalidPath { .. })
    ));
    validate_entry_name("notes-2026.txt")?;
    validate_entry_name("документ (1).txt")?;

    let valid = root.resolve("folder/notes.txt")?;
    assert_eq!(valid.relative_path(), "folder/notes.txt");
    assert_eq!(valid.file_name(), Some("notes.txt"));
    assert_eq!(valid.parent_relative_path(), Some("folder"));
    assert!(!valid.is_root());
    assert!(valid.resolved_path().starts_with(root.root_path()));

    root.create_file("regular.txt")?;
    assert!(matches!(
        root.resolve("regular.txt/child.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));

    Ok(())
}

#[test]
fn rejects_copying_or_moving_directory_into_itself_or_descendant() -> TestResult {
    let temp = TempTestDir::create("self-containment")?;
    let root = StorageRoot::new(temp.path())?;

    root.create_directory("alpha")?;
    root.create_directory("alpha/beta")?;
    let file_path = root.resolve_non_root("alpha/beta/note.txt")?;
    root.atomic_write_bytes(&file_path, b"hello")?;

    assert!(matches!(
        root.copy_entry("alpha", "alpha"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.copy_entry("alpha", "alpha/copy"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.copy_entry("alpha", "alpha/beta/copy"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.move_entry("alpha", "alpha"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.move_entry("alpha", "alpha/moved"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.move_entry("alpha", "alpha/beta/moved"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.rename_entry("alpha", "alpha/renamed"),
        Err(ZeexError::InvalidPath { .. })
    ));

    let sibling_report = root.copy_entry("alpha", "alpha_backup")?;
    assert_eq!(sibling_report.files_copied, 1);
    assert_eq!(sibling_report.directories_created, 2);
    assert_eq!(sibling_report.bytes_copied, 5);
    Ok(())
}

#[test]
fn rejects_renaming_or_moving_storage_root_itself() -> TestResult {
    let temp = TempTestDir::create("protect-root")?;
    let primary_dir = temp.path().join("primary");
    let secondary_dir = temp.path().join("secondary");
    fs::create_dir(&primary_dir)?;
    fs::create_dir(&secondary_dir)?;

    let root = StorageRoot::new(&primary_dir)?;
    let other_root = StorageRoot::new(&secondary_dir)?;
    root.create_file("sample.txt")?;

    assert!(matches!(
        root.resolve_non_root(""),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.create_file(""),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.create_directory(""),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.rename_entry("", "renamed"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.rename_entry("sample.txt", ""),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.move_entry("", "moved"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.move_entry("sample.txt", ""),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.copy_entry("", "copied"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.copy_entry("sample.txt", ""),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.atomic_write_bytes(&root.root_validated_path(), b"forbidden"),
        Err(ZeexError::InvalidPath { .. })
    ));

    let foreign_path = other_root.resolve_non_root("sample.txt")?;
    assert!(matches!(
        root.atomic_write_bytes(&foreign_path, b"cross-root"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!foreign_path.resolved_path().exists());
    Ok(())
}
