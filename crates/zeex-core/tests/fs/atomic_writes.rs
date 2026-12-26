use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;

use zeex_core::ZeexError;
use zeex_core::fs::{INTERNAL_TEMP_DIR_NAME, STREAM_COPY_BUFFER_BYTES, StorageRoot};

use crate::support::{
    RemoveEscapeLinkOnDrop, TempTestDir, TestResult, count_non_lock_temp_entries,
    create_escape_dir_link,
};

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
