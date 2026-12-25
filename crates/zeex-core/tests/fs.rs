#![forbid(unsafe_code)]

use std::error::Error;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::fs::{
    INTERNAL_TEMP_DIR_NAME, INTERNAL_TRASH_DIR_NAME, PathProtection, STAGING_COORD_LOCK_FILE_NAME,
    STREAM_COPY_BUFFER_BYTES, StorageRoot, TEXT_SAVE_LOCK_FILE_NAME, validate_entry_name,
};
use zeex_core::{LOCAL_RUNTIME_STATE_FILE_NAME, StorageEntryKind, TrashReason, ZeexError};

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
            "zeex-fs-{name}-{}-{nanos}-{sequence}",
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

struct BoundedPatternReader {
    remaining: usize,
    offset: usize,
    max_observed_chunk: usize,
}

impl BoundedPatternReader {
    fn new(total_bytes: usize) -> Self {
        Self {
            remaining: total_bytes,
            offset: 0,
            max_observed_chunk: 0,
        }
    }

    fn max_observed_chunk(&self) -> usize {
        self.max_observed_chunk
    }
}

impl Read for BoundedPatternReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.len() > self.max_observed_chunk {
            self.max_observed_chunk = buf.len();
        }
        if self.remaining == 0 {
            return Ok(0);
        }
        let to_write = buf.len().min(self.remaining);
        let Some(slice) = buf.get_mut(..to_write) else {
            return Err(io::Error::other(
                "unexpected slice bounds in pattern reader",
            ));
        };
        for byte in slice {
            let value = u8::try_from(self.offset % 251).unwrap_or(0);
            *byte = value;
            self.offset = self.offset.saturating_add(1);
        }
        self.remaining = self.remaining.saturating_sub(to_write);
        Ok(to_write)
    }
}

struct FailingStreamReader {
    bytes_before_failure: usize,
    failed: bool,
}

impl FailingStreamReader {
    fn new(bytes_before_failure: usize) -> Self {
        Self {
            bytes_before_failure,
            failed: false,
        }
    }
}

impl Read for FailingStreamReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.bytes_before_failure == 0 {
            self.failed = true;
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "simulated stream failure",
            ));
        }
        let to_write = buf.len().min(self.bytes_before_failure);
        let Some(slice) = buf.get_mut(..to_write) else {
            return Err(io::Error::other(
                "unexpected slice bounds in failing reader",
            ));
        };
        slice.fill(b'X');
        self.bytes_before_failure = self.bytes_before_failure.saturating_sub(to_write);
        Ok(to_write)
    }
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

fn count_non_lock_temp_entries(dir: &Path) -> Result<usize, Box<dyn Error>> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut count = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == STAGING_COORD_LOCK_FILE_NAME
            || name == TEXT_SAVE_LOCK_FILE_NAME
            || name == zeex_core::TRASH_LOCK_FILE_NAME
        {
            continue;
        }
        count += 1;
    }
    Ok(count)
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
fn create_windows_junction(link_path: &Path, target_path: &Path) -> Result<(), Box<dyn Error>> {
    let output = process::Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(link_path)
        .arg(target_path)
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("failed to create NTFS junction: {stderr}").into());
    }
    Ok(())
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

#[test]
fn creates_renames_copies_and_moves_files_and_nested_directories_streaming() -> TestResult {
    let temp = TempTestDir::create("streaming-ops")?;
    let root = StorageRoot::new(temp.path())?;

    let created_dir = root.create_directory("workspace")?;
    assert_eq!(created_dir.name, "workspace");
    assert_eq!(created_dir.relative_path, "workspace");
    assert_eq!(created_dir.kind, StorageEntryKind::Directory);

    let created_file = root.create_file("workspace/empty.txt")?;
    assert_eq!(created_file.name, "empty.txt");
    assert_eq!(created_file.relative_path, "workspace/empty.txt");
    assert_eq!(created_file.kind, StorageEntryKind::File);
    assert_eq!(created_file.size_bytes, 0);
    assert!(created_file.modified_unix_secs.is_some());

    let renamed = root.rename_entry("workspace/empty.txt", "workspace/renamed.txt")?;
    assert_eq!(renamed.relative_path, "workspace/renamed.txt");
    assert!(matches!(
        root.entry_metadata("workspace/empty.txt"),
        Err(ZeexError::NotFound { .. })
    ));

    let restored_name = root.rename_entry("workspace/renamed.txt", "workspace/empty.txt")?;
    assert_eq!(restored_name.relative_path, "workspace/empty.txt");

    let case_renamed = root.rename_entry("workspace/empty.txt", "workspace/Empty.txt")?;
    assert_eq!(case_renamed.relative_path, "workspace/Empty.txt");
    let case_restored = root.rename_entry("workspace/Empty.txt", "workspace/empty.txt")?;
    assert_eq!(case_restored.relative_path, "workspace/empty.txt");

    let large_size = STREAM_COPY_BUFFER_BYTES * 9 + 4_321;
    let large_target = root.resolve_non_root("workspace/large.bin")?;
    let mut reader = BoundedPatternReader::new(large_size);
    let written = root.atomic_write_stream(&large_target, &mut reader)?;
    assert_eq!(written, u64::try_from(large_size)?);
    assert!(reader.max_observed_chunk() <= STREAM_COPY_BUFFER_BYTES);
    assert!(reader.max_observed_chunk() > 0);

    let file_copy = root.copy_entry("workspace/large.bin", "workspace/large-copy.bin")?;
    assert_eq!(file_copy.files_copied, 1);
    assert_eq!(file_copy.directories_created, 0);
    assert_eq!(file_copy.bytes_copied, u64::try_from(large_size)?);
    assert_eq!(
        fs::read(root.resolve("workspace/large.bin")?.resolved_path())?,
        fs::read(root.resolve("workspace/large-copy.bin")?.resolved_path())?
    );

    let mut deep_rel = String::from("deep");
    root.create_directory(&deep_rel)?;
    for depth in 0..24 {
        write!(deep_rel, "/lvl-{depth:02}")?;
        root.create_directory(&deep_rel)?;
    }
    let deep_leaf_rel = format!("{deep_rel}/leaf.bin");
    let deep_leaf = root.resolve_non_root(&deep_leaf_rel)?;
    let leaf_bytes = vec![0xAB_u8; STREAM_COPY_BUFFER_BYTES * 2 + 99];
    root.atomic_write_bytes(&deep_leaf, &leaf_bytes)?;

    let dir_copy = root.copy_entry("deep", "deep_copy")?;
    assert_eq!(dir_copy.files_copied, 1);
    assert_eq!(dir_copy.directories_created, 25);
    assert_eq!(dir_copy.bytes_copied, u64::try_from(leaf_bytes.len())?);

    let copied_leaf_rel = deep_leaf_rel.replacen("deep/", "deep_copy/", 1);
    assert_eq!(
        fs::read(root.resolve(&copied_leaf_rel)?.resolved_path())?,
        leaf_bytes
    );

    let moved_file = root.move_entry("workspace/large-copy.bin", "large-moved.bin")?;
    assert_eq!(moved_file.source_relative_path, "workspace/large-copy.bin");
    assert_eq!(moved_file.destination_relative_path, "large-moved.bin");
    assert!(!moved_file.used_streaming_fallback);
    assert_eq!(moved_file.files_moved, 1);
    assert_eq!(moved_file.bytes_moved, u64::try_from(large_size)?);
    assert!(matches!(
        root.entry_metadata("workspace/large-copy.bin"),
        Err(ZeexError::NotFound { .. })
    ));

    let moved_back = root.move_entry("large-moved.bin", "workspace/large-copy.bin")?;
    assert_eq!(
        moved_back.destination_relative_path,
        "workspace/large-copy.bin"
    );

    let moved_dir = root.move_entry("deep_copy", "deep_moved")?;
    assert_eq!(moved_dir.destination_relative_path, "deep_moved");
    assert!(matches!(
        root.entry_metadata("deep_copy"),
        Err(ZeexError::NotFound { .. })
    ));
    let moved_leaf_rel = deep_leaf_rel.replacen("deep/", "deep_moved/", 1);
    assert_eq!(
        fs::read(root.resolve(&moved_leaf_rel)?.resolved_path())?,
        leaf_bytes
    );

    assert_eq!(count_non_lock_temp_entries(&root.internal_temp_dir())?, 0);
    Ok(())
}

#[test]
fn atomic_write_replaces_target_cleanly_and_cleans_up_temp_on_failure() -> TestResult {
    let temp = TempTestDir::create("atomic-write")?;
    let root = StorageRoot::new(temp.path())?;

    let doc = root.resolve_non_root("document.txt")?;
    root.atomic_write_bytes(&doc, b"version-1-initial-content")?;
    assert_eq!(fs::read(doc.resolved_path())?, b"version-1-initial-content");
    assert_eq!(count_non_lock_temp_entries(&root.internal_temp_dir())?, 0);

    root.atomic_write_bytes(&doc, b"version-2-atomic-replacement")?;
    assert_eq!(
        fs::read(doc.resolved_path())?,
        b"version-2-atomic-replacement"
    );
    assert_eq!(count_non_lock_temp_entries(&root.internal_temp_dir())?, 0);

    let mut failing_reader = FailingStreamReader::new(STREAM_COPY_BUFFER_BYTES * 2 + 512);
    let failed_result = root.atomic_write_stream(&doc, &mut failing_reader);
    assert!(failed_result.is_err());
    assert_eq!(
        fs::read(doc.resolved_path())?,
        b"version-2-atomic-replacement"
    );
    assert_eq!(count_non_lock_temp_entries(&root.internal_temp_dir())?, 0);

    root.create_directory("folder")?;
    let folder_path = root.resolve_non_root("folder")?;
    assert!(matches!(
        root.atomic_write_bytes(&folder_path, b"cannot-replace-dir"),
        Err(ZeexError::InvalidPath { .. })
    ));

    let missing_parent = root.resolve_non_root("missing-parent/file.txt")?;
    assert!(matches!(
        root.atomic_write_bytes(&missing_parent, b"no-parent"),
        Err(ZeexError::NotFound { .. })
    ));

    let tampered_dir = TempTestDir::create("tampered-temp")?;
    fs::write(
        tampered_dir.path().join(INTERNAL_TEMP_DIR_NAME),
        b"not-a-dir",
    )?;
    let tampered_root = StorageRoot::new(tampered_dir.path())?;
    let tampered_target = tampered_root.resolve_non_root("report.txt")?;
    assert!(matches!(
        tampered_root.atomic_write_bytes(&tampered_target, b"blocked"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!tampered_target.resolved_path().exists());

    Ok(())
}

#[test]
fn rejects_silent_overwrite_on_create_rename_copy_and_move() -> TestResult {
    let temp = TempTestDir::create("no-silent-overwrite")?;
    let root = StorageRoot::new(temp.path())?;

    let a_path = root.resolve_non_root("a.txt")?;
    let b_path = root.resolve_non_root("b.txt")?;
    root.atomic_write_bytes(&a_path, b"alpha")?;
    root.atomic_write_bytes(&b_path, b"beta")?;

    root.create_directory("dir_a")?;
    root.create_directory("dir_b")?;
    let source_dir_file = root.resolve_non_root("dir_a/x.txt")?;
    let target_dir_file = root.resolve_non_root("dir_b/y.txt")?;
    root.atomic_write_bytes(&source_dir_file, b"from-a")?;
    root.atomic_write_bytes(&target_dir_file, b"from-b")?;

    assert!(matches!(
        root.create_file("a.txt"),
        Err(ZeexError::AlreadyExists { .. })
    ));
    assert!(matches!(
        root.create_file("dir_a"),
        Err(ZeexError::AlreadyExists { .. })
    ));
    assert!(matches!(
        root.create_directory("dir_a"),
        Err(ZeexError::AlreadyExists { .. })
    ));
    assert!(matches!(
        root.create_directory("a.txt"),
        Err(ZeexError::AlreadyExists { .. })
    ));

    assert!(matches!(
        root.rename_entry("a.txt", "b.txt"),
        Err(ZeexError::AlreadyExists { .. })
    ));
    assert!(matches!(
        root.rename_entry("a.txt", "a.txt"),
        Err(ZeexError::AlreadyExists { .. })
    ));
    assert!(matches!(
        root.rename_entry("dir_a", "dir_b"),
        Err(ZeexError::AlreadyExists { .. })
    ));

    assert!(matches!(
        root.copy_entry("a.txt", "b.txt"),
        Err(ZeexError::AlreadyExists { .. })
    ));
    assert!(matches!(
        root.copy_entry("a.txt", "a.txt"),
        Err(ZeexError::AlreadyExists { .. })
    ));
    assert!(matches!(
        root.copy_entry("dir_a", "dir_b"),
        Err(ZeexError::AlreadyExists { .. })
    ));

    assert!(matches!(
        root.move_entry("a.txt", "b.txt"),
        Err(ZeexError::AlreadyExists { .. })
    ));
    assert!(matches!(
        root.move_entry("dir_a", "dir_b"),
        Err(ZeexError::AlreadyExists { .. })
    ));

    assert_eq!(fs::read(a_path.resolved_path())?, b"alpha");
    assert_eq!(fs::read(b_path.resolved_path())?, b"beta");
    assert_eq!(fs::read(source_dir_file.resolved_path())?, b"from-a");
    assert_eq!(fs::read(target_dir_file.resolved_path())?, b"from-b");
    Ok(())
}

fn create_escape_dir_link(link_path: &Path, target_dir: &Path) -> Result<(), Box<dyn Error>> {
    #[cfg(windows)]
    {
        create_windows_junction(link_path, target_dir)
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

struct DirectorySwapDuringRead {
    safe_dir: PathBuf,
    saved_dir: PathBuf,
    outside_dir: PathBuf,
    payload: &'static [u8],
    swapped: bool,
    finished: bool,
}

impl DirectorySwapDuringRead {
    fn new(
        safe_dir: PathBuf,
        saved_dir: PathBuf,
        outside_dir: PathBuf,
        payload: &'static [u8],
    ) -> Self {
        Self {
            safe_dir,
            saved_dir,
            outside_dir,
            payload,
            swapped: false,
            finished: false,
        }
    }
}

impl Read for DirectorySwapDuringRead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished {
            return Ok(0);
        }
        if !self.swapped {
            fs::rename(&self.safe_dir, &self.saved_dir)?;
            create_escape_dir_link(&self.safe_dir, &self.outside_dir)
                .map_err(|error| io::Error::other(error.to_string()))?;
            self.swapped = true;
        }
        let to_copy = buf.len().min(self.payload.len());
        let Some(dst) = buf.get_mut(..to_copy) else {
            return Err(io::Error::other("unexpected destination slice bounds"));
        };
        let Some(src) = self.payload.get(..to_copy) else {
            return Err(io::Error::other("unexpected source slice bounds"));
        };
        dst.copy_from_slice(src);
        self.finished = true;
        Ok(to_copy)
    }
}

struct TargetLinkSwapDuringRead {
    target_path: PathBuf,
    outside_target: PathBuf,
    payload: &'static [u8],
    swapped: bool,
    finished: bool,
}

impl TargetLinkSwapDuringRead {
    fn new(target_path: PathBuf, outside_target: PathBuf, payload: &'static [u8]) -> Self {
        Self {
            target_path,
            outside_target,
            payload,
            swapped: false,
            finished: false,
        }
    }
}

impl Read for TargetLinkSwapDuringRead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished {
            return Ok(0);
        }
        if !self.swapped {
            create_escape_dir_link(&self.target_path, &self.outside_target)
                .map_err(|error| io::Error::other(error.to_string()))?;
            self.swapped = true;
        }
        let to_copy = buf.len().min(self.payload.len());
        let Some(dst) = buf.get_mut(..to_copy) else {
            return Err(io::Error::other("unexpected destination slice bounds"));
        };
        let Some(src) = self.payload.get(..to_copy) else {
            return Err(io::Error::other("unexpected source slice bounds"));
        };
        dst.copy_from_slice(src);
        self.finished = true;
        Ok(to_copy)
    }
}

#[test]
fn atomic_write_stream_rejects_parent_directory_swap_during_read() -> TestResult {
    let temp = TempTestDir::create("atomic-parent-swap")?;
    let storage_dir = temp.path().join("storage-repro");
    let safe_dir = storage_dir.join("safe");
    let saved_dir = storage_dir.join("saved");
    let outside_dir = temp.path().join("outside-storage");
    fs::create_dir_all(&safe_dir)?;
    fs::create_dir_all(&outside_dir)?;

    let _link_guard = RemoveEscapeLinkOnDrop(safe_dir.clone());
    let root = StorageRoot::new(&storage_dir)?;
    let target = root.resolve_non_root("safe/probe.txt")?;

    let mut swap_reader = DirectorySwapDuringRead::new(
        safe_dir,
        saved_dir.clone(),
        outside_dir.clone(),
        b"escape-test",
    );
    let write_result = root.atomic_write_stream(&target, &mut swap_reader);

    assert!(matches!(write_result, Err(ZeexError::InvalidPath { .. })));
    assert!(!outside_dir.join("probe.txt").exists());
    assert!(!saved_dir.join("probe.txt").exists());
    assert_eq!(count_non_lock_temp_entries(&root.internal_temp_dir())?, 0);
    Ok(())
}

#[test]
fn atomic_write_stream_rejects_target_replaced_with_link_during_read() -> TestResult {
    let temp = TempTestDir::create("atomic-target-swap")?;
    let storage_dir = temp.path().join("storage-repro");
    let safe_dir = storage_dir.join("safe");
    let outside_dir = temp.path().join("outside-storage");
    fs::create_dir_all(&safe_dir)?;
    fs::create_dir_all(&outside_dir)?;

    let target_link_path = safe_dir.join("probe.txt");
    let _link_guard = RemoveEscapeLinkOnDrop(target_link_path.clone());
    let root = StorageRoot::new(&storage_dir)?;
    let target = root.resolve_non_root("safe/probe.txt")?;

    let mut swap_reader =
        TargetLinkSwapDuringRead::new(target_link_path, outside_dir.clone(), b"escape-test");
    let write_result = root.atomic_write_stream(&target, &mut swap_reader);

    assert!(matches!(write_result, Err(ZeexError::InvalidPath { .. })));
    assert!(!outside_dir.join("probe.txt").exists());
    assert_eq!(count_non_lock_temp_entries(&root.internal_temp_dir())?, 0);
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

#[test]
fn staged_directory_copy_leaves_destination_absent_and_cleans_staging_on_mid_tree_failure()
-> TestResult {
    let temp = TempTestDir::create("staged-dir-mid-failure")?;
    let storage_dir = temp.path().join("storage");
    let outside_dir = temp.path().join("outside");
    fs::create_dir_all(&storage_dir)?;
    fs::create_dir_all(&outside_dir)?;
    fs::write(outside_dir.join("secret.txt"), b"outside-secret")?;

    let root = StorageRoot::new(&storage_dir)?;
    root.create_directory("bundle")?;
    root.create_directory("bundle/a_data")?;
    root.create_directory("bundle/b_nested")?;
    root.create_directory("bundle/z_broken")?;

    let chunked_bytes = vec![0x42_u8; STREAM_COPY_BUFFER_BYTES * 2 + 17];
    let file_a = root.resolve_non_root("bundle/a_data/large.bin")?;
    root.atomic_write_bytes(&file_a, &chunked_bytes)?;
    let file_b = root.resolve_non_root("bundle/b_nested/note.txt")?;
    root.atomic_write_bytes(&file_b, b"staged-note")?;

    let escape_link = storage_dir.join("bundle").join("z_broken").join("escape");
    create_escape_dir_link(&escape_link, &outside_dir)?;
    let _link_guard = RemoveEscapeLinkOnDrop(escape_link);

    assert!(matches!(
        root.copy_entry("bundle", "bundle_copy"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(!storage_dir.join("bundle_copy").exists());
    assert_eq!(count_non_lock_temp_entries(&root.internal_temp_dir())?, 0);
    assert!(
        root.internal_temp_dir()
            .join(STAGING_COORD_LOCK_FILE_NAME)
            .is_file()
    );
    assert_eq!(fs::read(file_a.resolved_path())?, chunked_bytes);
    assert_eq!(fs::read(file_b.resolved_path())?, b"staged-note");
    assert_eq!(fs::read(outside_dir.join("secret.txt"))?, b"outside-secret");

    root.create_directory("clean_src")?;
    let clean_file = root.resolve_non_root("clean_src/ok.txt")?;
    root.atomic_write_bytes(&clean_file, b"ok-payload")?;
    root.create_directory("existing_dst")?;
    let existing_file = root.resolve_non_root("existing_dst/keep.txt")?;
    root.atomic_write_bytes(&existing_file, b"untouched")?;

    assert!(matches!(
        root.copy_entry("clean_src", "existing_dst"),
        Err(ZeexError::AlreadyExists { .. })
    ));
    assert_eq!(fs::read(existing_file.resolved_path())?, b"untouched");
    assert!(!storage_dir.join("existing_dst").join("ok.txt").exists());
    assert_eq!(count_non_lock_temp_entries(&root.internal_temp_dir())?, 0);

    Ok(())
}

#[test]
fn cleanup_stale_staging_removes_leftover_stage_dirs_preserving_runtime_state_and_temp_files()
-> TestResult {
    let temp = TempTestDir::create("stale-staging-cleanup")?;
    let storage_dir = temp.path().join("storage");
    let outside_dir = temp.path().join("outside");
    fs::create_dir_all(&storage_dir)?;
    fs::create_dir_all(&outside_dir)?;
    fs::write(outside_dir.join("secret.txt"), b"outside-secret")?;

    fs::create_dir_all(storage_dir.join("docs"))?;
    fs::write(storage_dir.join("docs").join("keep.txt"), b"user-data")?;

    let temp_dir = storage_dir.join(INTERNAL_TEMP_DIR_NAME);
    let stale_one = temp_dir.join("stage-999999-111-0").join("nested");
    let stale_two = temp_dir.join("stage-999999-222-1").join("empty");
    fs::create_dir_all(&stale_one)?;
    fs::create_dir_all(&stale_two)?;
    fs::write(stale_one.join("partial.bin"), b"incomplete-tree")?;

    let runtime_state_path = temp_dir.join(LOCAL_RUNTIME_STATE_FILE_NAME);
    let runtime_state_bytes = b"{\"schemaVersion\":1}";
    fs::write(&runtime_state_path, runtime_state_bytes)?;

    let active_temp_file = temp_dir.join("atomic-999999-333-0.tmp");
    fs::write(&active_temp_file, b"in-flight-file")?;

    let trash_lock_file = temp_dir.join(zeex_core::TRASH_LOCK_FILE_NAME);
    fs::write(&trash_lock_file, b"")?;

    let orphan_stage_lock = temp_dir.join("stage-999999-555-9.lock");
    fs::write(&orphan_stage_lock, b"")?;

    let text_save_lock_path = temp_dir.join(TEXT_SAVE_LOCK_FILE_NAME);
    fs::write(&text_save_lock_path, b"")?;

    let staging_coord_lock_path = temp_dir.join(STAGING_COORD_LOCK_FILE_NAME);
    fs::write(&staging_coord_lock_path, b"")?;

    let root = StorageRoot::new(&storage_dir)?;
    assert!(!temp_dir.join("stage-999999-111-0").exists());
    assert!(!temp_dir.join("stage-999999-222-1").exists());
    assert!(!orphan_stage_lock.exists());
    assert!(trash_lock_file.is_file());
    assert!(staging_coord_lock_path.is_file());
    assert_eq!(fs::read(&runtime_state_path)?, runtime_state_bytes);
    assert_eq!(fs::read(&active_temp_file)?, b"in-flight-file");
    assert!(text_save_lock_path.exists());
    assert_eq!(
        fs::read(storage_dir.join("docs").join("keep.txt"))?,
        b"user-data"
    );

    let stale_three = temp_dir.join("stage-888888-444-2").join("deep");
    fs::create_dir_all(&stale_three)?;
    fs::write(stale_three.join("leftover.txt"), b"after-crash")?;

    let removed = root.cleanup_stale_staging()?;
    assert_eq!(removed, 1);
    assert!(!temp_dir.join("stage-888888-444-2").exists());
    assert!(staging_coord_lock_path.is_file());
    assert_eq!(fs::read(&runtime_state_path)?, runtime_state_bytes);
    assert!(text_save_lock_path.exists());
    assert_eq!(fs::read(&active_temp_file)?, b"in-flight-file");

    let tampered_stage = temp_dir.join("stage-tampered");
    create_escape_dir_link(&tampered_stage, &outside_dir)?;
    let _tampered_guard = RemoveEscapeLinkOnDrop(tampered_stage);
    assert!(matches!(
        root.cleanup_stale_staging(),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert_eq!(fs::read(outside_dir.join("secret.txt"))?, b"outside-secret");

    Ok(())
}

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
