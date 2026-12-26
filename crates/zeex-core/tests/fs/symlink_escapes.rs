use std::error::Error;
use std::fs;
use std::io::Read;
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;

use zeex_core::fs::{INTERNAL_TEMP_DIR_NAME, StorageRoot};
use zeex_core::{StorageEntryKind, ZeexError};

#[cfg(windows)]
use crate::support::create_windows_junction;
use crate::support::{RemoveEscapeLinkOnDrop, TempTestDir, TestResult, create_escape_dir_link};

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

#[cfg(unix)]
fn verify_unix_symlink_escapes(
    root: &StorageRoot,
    storage_dir: &Path,
    outside_dir: &Path,
) -> TestResult {
    use std::os::unix::fs::symlink;

    symlink(outside_dir, storage_dir.join("escape_dir"))?;
    symlink(
        outside_dir.join("secret.txt"),
        storage_dir.join("escape_file"),
    )?;
    symlink(
        outside_dir.join("dangling-target.txt"),
        storage_dir.join("dangling_link"),
    )?;
    fs::create_dir(storage_dir.join("bag"))?;
    symlink(
        outside_dir.join("secret.txt"),
        storage_dir.join("bag").join("nested_escape"),
    )?;

    let listing = root.list_directory("")?;
    let escape_entry = listing
        .iter()
        .find(|entry| entry.name == "escape_dir")
        .ok_or("expected escape_dir in directory listing")?;
    assert_eq!(escape_entry.kind, StorageEntryKind::Symlink);

    let escape_file_entry = listing
        .iter()
        .find(|entry| entry.name == "escape_file")
        .ok_or("expected escape_file in directory listing")?;
    assert_eq!(escape_file_entry.kind, StorageEntryKind::Symlink);

    assert!(matches!(
        root.resolve("escape_dir"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.resolve("escape_dir/secret.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.resolve("escape_dir/new-file.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.list_directory("escape_dir"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.create_file("escape_dir/injected.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.create_directory("escape_dir/injected-dir"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.resolve("escape_file"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.resolve("dangling_link"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.create_file("dangling_link"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.copy_entry("escape_file", "copied.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.copy_entry("bag", "bag_copy"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!storage_dir.join("bag_copy").exists());
    assert!(matches!(
        root.move_entry("escape_file", "moved.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.rename_entry("escape_dir", "renamed_escape"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!outside_dir.join("injected.txt").exists());
    assert!(!outside_dir.join("dangling-target.txt").exists());
    Ok(())
}

#[cfg(windows)]
struct RemoveDirOnDrop(PathBuf);

#[cfg(windows)]
impl Drop for RemoveDirOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

#[cfg(windows)]
struct RemoveFileOnDrop(PathBuf);

#[cfg(windows)]
impl Drop for RemoveFileOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(windows)]
fn verify_windows_junction_escapes(
    root: &StorageRoot,
    storage_dir: &Path,
    outside_dir: &Path,
) -> TestResult {
    let junction_path = storage_dir.join("escape_junction");
    create_windows_junction(&junction_path, outside_dir)?;
    let _junction_guard = RemoveDirOnDrop(junction_path);

    fs::create_dir(storage_dir.join("bag"))?;
    let nested_junction = storage_dir.join("bag").join("nested_junction");
    create_windows_junction(&nested_junction, outside_dir)?;
    let _nested_guard = RemoveDirOnDrop(nested_junction);

    assert!(matches!(
        root.resolve("escape_junction"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.resolve("escape_junction/secret.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.resolve("escape_junction/new-file.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.list_directory("escape_junction"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.create_file("escape_junction/injected.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.create_directory("escape_junction/injected-dir"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.copy_entry("escape_junction", "copied_junction"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.copy_entry("bag", "bag_copy"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!storage_dir.join("bag_copy").exists());
    assert!(matches!(
        root.move_entry("escape_junction", "moved_junction"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.rename_entry("escape_junction", "renamed_junction"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!outside_dir.join("injected.txt").exists());
    Ok(())
}

#[cfg(windows)]
fn verify_windows_optional_symlinks(
    root: &StorageRoot,
    storage_dir: &Path,
    outside_dir: &Path,
) -> TestResult {
    use std::os::windows::fs::{symlink_dir, symlink_file};

    let symlink_dir_path = storage_dir.join("escape_symlink_dir");
    if symlink_dir(outside_dir, &symlink_dir_path).is_err() {
        return Ok(());
    }
    let _dir_guard = RemoveDirOnDrop(symlink_dir_path);

    let symlink_file_path = storage_dir.join("escape_symlink_file");
    let _ = symlink_file(outside_dir.join("secret.txt"), &symlink_file_path);
    let _file_guard = RemoveFileOnDrop(symlink_file_path);

    let dangling_path = storage_dir.join("dangling_symlink");
    let _ = symlink_file(outside_dir.join("dangling-target.txt"), &dangling_path);
    let _dangling_guard = RemoveFileOnDrop(dangling_path);

    let listing = root.list_directory("")?;
    let dir_entry = listing
        .iter()
        .find(|entry| entry.name == "escape_symlink_dir")
        .ok_or("expected escape_symlink_dir in listing")?;
    assert_eq!(dir_entry.kind, StorageEntryKind::Symlink);

    assert!(matches!(
        root.resolve("escape_symlink_dir/new.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.resolve("escape_symlink_file"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.resolve("dangling_symlink"),
        Err(ZeexError::InvalidPath { .. })
    ));
    Ok(())
}

#[test]
fn rejects_symlink_escape_outside_storage_root() -> TestResult {
    let temp = TempTestDir::create("symlink-escape")?;
    let storage_dir = temp.path().join("storage");
    let outside_dir = temp.path().join("outside");
    fs::create_dir(&storage_dir)?;
    fs::create_dir(&outside_dir)?;
    fs::write(outside_dir.join("secret.txt"), b"outside-secret")?;

    let root = StorageRoot::new(&storage_dir)?;

    #[cfg(unix)]
    verify_unix_symlink_escapes(&root, &storage_dir, &outside_dir)?;

    #[cfg(windows)]
    {
        verify_windows_junction_escapes(&root, &storage_dir, &outside_dir)?;
        verify_windows_optional_symlinks(&root, &storage_dir, &outside_dir)?;
    }

    assert_eq!(fs::read(outside_dir.join("secret.txt"))?, b"outside-secret");
    Ok(())
}

#[test]
fn rejects_symlink_and_junction_escapes_across_read_list_create_rename_copy_move_and_temp()
-> TestResult {
    let temp = TempTestDir::create("all-ops-escape")?;
    let storage_dir = temp.path().join("storage");
    let safe_dir = storage_dir.join("safe");
    let saved_dir = storage_dir.join("saved");
    let outside_dir = temp.path().join("outside");
    fs::create_dir_all(&safe_dir)?;
    fs::create_dir_all(&outside_dir)?;
    fs::write(outside_dir.join("secret.txt"), b"outside-secret")?;

    let _link_guard = RemoveEscapeLinkOnDrop(safe_dir.clone());
    let root = StorageRoot::new(&storage_dir)?;

    let inside_path = root.resolve_non_root("inside.txt")?;
    root.atomic_write_bytes(&inside_path, b"inside-payload")?;
    let mut opened_inside = root.open_file("inside.txt")?;
    let mut read_back = Vec::new();
    opened_inside.read_to_end(&mut read_back)?;
    assert_eq!(read_back, b"inside-payload");
    drop(opened_inside);

    assert!(matches!(
        root.open_file("safe"),
        Err(ZeexError::InvalidPath { .. })
    ));

    let stale_target = root.resolve_non_root("safe/probe.txt")?;

    fs::rename(&safe_dir, &saved_dir)?;
    create_escape_dir_link(&safe_dir, &outside_dir)?;

    assert!(matches!(
        root.atomic_write_bytes(&stale_target, b"escaped"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!outside_dir.join("probe.txt").exists());

    assert!(matches!(
        root.open_file("safe/secret.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.entry_metadata("safe/secret.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.list_directory("safe"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.create_file("safe/new.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!outside_dir.join("new.txt").exists());

    assert!(matches!(
        root.create_directory("safe/new-dir"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!outside_dir.join("new-dir").exists());

    assert!(matches!(
        root.rename_entry("inside.txt", "safe/renamed.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!outside_dir.join("renamed.txt").exists());
    assert!(matches!(
        root.rename_entry("safe/secret.txt", "stolen.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!storage_dir.join("stolen.txt").exists());

    assert!(matches!(
        root.copy_entry("inside.txt", "safe/copied.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!outside_dir.join("copied.txt").exists());
    assert!(matches!(
        root.copy_entry("safe/secret.txt", "stolen-copy.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!storage_dir.join("stolen-copy.txt").exists());

    assert!(matches!(
        root.move_entry("inside.txt", "safe/moved.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!outside_dir.join("moved.txt").exists());
    assert!(matches!(
        root.move_entry("safe/secret.txt", "stolen-move.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!storage_dir.join("stolen-move.txt").exists());

    assert_eq!(fs::read(outside_dir.join("secret.txt"))?, b"outside-secret");
    assert_eq!(fs::read(storage_dir.join("inside.txt"))?, b"inside-payload");

    let temp_escape_dir = TempTestDir::create("temp-dir-link-escape")?;
    let temp_storage = temp_escape_dir.path().join("storage");
    let temp_outside = temp_escape_dir.path().join("outside");
    fs::create_dir_all(&temp_storage)?;
    fs::create_dir_all(&temp_outside)?;
    let tampered_temp = temp_storage.join(INTERNAL_TEMP_DIR_NAME);
    create_escape_dir_link(&tampered_temp, &temp_outside)?;
    let _temp_link_guard = RemoveEscapeLinkOnDrop(tampered_temp);

    let temp_root = StorageRoot::new(&temp_storage)?;
    let blocked_target = temp_root.resolve_non_root("report.txt")?;
    assert!(matches!(
        temp_root.atomic_write_bytes(&blocked_target, b"blocked"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert_eq!(count_entries_in_dir(&temp_outside)?, 0);
    assert!(!temp_storage.join("report.txt").exists());

    Ok(())
}
