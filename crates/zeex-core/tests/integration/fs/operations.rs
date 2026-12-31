use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read};

use zeex_core::fs::{
    INTERNAL_TEMP_DIR_NAME, STAGING_COORD_LOCK_FILE_NAME, STREAM_COPY_BUFFER_BYTES, StorageRoot,
    TEXT_SAVE_LOCK_FILE_NAME,
};
use zeex_core::{LOCAL_RUNTIME_STATE_FILE_NAME, StorageEntryKind, ZeexError};

use super::support::{
    RemoveEscapeLinkOnDrop, TempTestDir, TestResult, count_non_lock_temp_entries,
    create_escape_dir_link,
};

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

#[test]
fn folder_planning_stops_on_cancellation_and_rejects_changes_before_open() -> TestResult {
    let temp = TempTestDir::create("folder-plan")?;
    let storage_dir = temp.path().join("storage");
    let outside_dir = temp.path().join("outside");
    fs::create_dir_all(&storage_dir)?;
    fs::create_dir_all(&outside_dir)?;
    let root = StorageRoot::new(&storage_dir)?;
    let path = storage_dir.join("file");
    fs::write(&path, b"data")?;

    assert!(root.plan_folder("", || true).is_err());
    let plan = root.plan_folder("", || false)?;
    let entry = plan.entries().first().ok_or("missing file")?;
    fs::write(path, b"shorter or longer")?;
    assert!(plan.open_file(entry).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside_dir, storage_dir.join("link"))?;
        assert!(root.plan_folder("", || false).is_err());
    }
    Ok(())
}
