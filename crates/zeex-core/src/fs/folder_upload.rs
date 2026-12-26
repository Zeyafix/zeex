use std::io::Write;

use cap_std::fs::{Dir, File, OpenOptions};

use super::atomic::StageDirGuard;
use super::confined::{open_confined_dir, sync_dir_handle};
use super::error::map_io_error;
use super::path::parse_non_root_segments;
use super::transfer::MAX_TRANSFER_PATH_BYTES;
use super::{
    FolderEntry, INTERNAL_TEMP_DIR_NAME, MAX_FOLDER_PLAN_BYTES, PreparedEntry, StorageRoot,
};
use crate::ZeexError;

#[derive(Debug)]
pub struct StagedFolder {
    current: Option<(File, String, u64)>,
    last_parent: Option<(String, Dir)>,
    directory: Dir,
    guard: StageDirGuard,
    root: StorageRoot,
    destination: String,
    entry_bytes: usize,
}

impl StorageRoot {
    pub fn stage_folder_upload(&self, destination: &str) -> Result<StagedFolder, ZeexError> {
        self.resolve_non_root(destination)?;
        let segments = parse_non_root_segments(destination)?;
        self.ensure_writable_target(&segments, destination, "upload folder")?;
        let (_, parent_segments) = segments
            .split_last()
            .ok_or_else(|| ZeexError::InvalidPath {
                path: destination.to_owned(),
                reason: "operation is not allowed on storage root itself".into(),
            })?;
        open_confined_dir(
            self.root_dir(),
            parent_segments,
            destination,
            "parent path is not a directory",
        )?;
        let guard = self.create_unique_staging_dir()?;
        Ok(StagedFolder {
            current: None,
            last_parent: None,
            directory: guard.open_dir()?,
            guard,
            root: self.clone(),
            destination: destination.to_owned(),
            entry_bytes: 0,
        })
    }
}

impl StagedFolder {
    fn incomplete(&self) -> ZeexError {
        ZeexError::InvalidPath {
            path: self.destination.clone(),
            reason: "folder upload does not match declared file lengths".into(),
        }
    }

    #[must_use]
    pub fn remaining(&self) -> u64 {
        self.current.as_ref().map_or(0, |(_, _, left)| *left)
    }

    fn parent_for<'a>(
        &'a mut self,
        path: &str,
        parent_segments: &[&str],
    ) -> Result<&'a Dir, ZeexError> {
        if parent_segments.is_empty() {
            return Ok(&self.directory);
        }
        let key = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        let hit = self
            .last_parent
            .as_ref()
            .is_some_and(|(cached, _)| cached == key);
        if !hit {
            let dir = open_confined_dir(
                &self.directory,
                parent_segments,
                path,
                "parent path is not a directory",
            )?;
            self.last_parent = Some((key.to_owned(), dir));
        }
        self.last_parent
            .as_ref()
            .map(|(_, dir)| dir)
            .ok_or_else(|| self.incomplete())
    }

    pub fn begin_entry(&mut self, path: String, size: Option<u64>) -> Result<(), ZeexError> {
        if self.current.is_some() {
            return Err(self.incomplete());
        }
        if path.len() > MAX_TRANSFER_PATH_BYTES {
            return Err(ZeexError::ResourceLimitExceeded {
                resource: "transfer_path".into(),
                limit_bytes: MAX_TRANSFER_PATH_BYTES as u64,
                reason: "folder entry path is too long".into(),
            });
        }
        self.entry_bytes = self
            .entry_bytes
            .saturating_add(path.len() + 2 * size_of::<usize>() + size_of::<FolderEntry>());
        if self.entry_bytes > MAX_FOLDER_PLAN_BYTES {
            return Err(ZeexError::ResourceLimitExceeded {
                resource: "folder_plan".into(),
                limit_bytes: MAX_FOLDER_PLAN_BYTES as u64,
                reason: "folder exceeds the transfer metadata budget".into(),
            });
        }
        let segments = parse_non_root_segments(&path)?;
        let (leaf, parent_segments) =
            segments
                .split_last()
                .ok_or_else(|| ZeexError::InvalidPath {
                    path: path.clone(),
                    reason: "operation is not allowed on storage root itself".into(),
                })?;
        let leaf = (*leaf).to_owned();
        let parent_dir_segments: Vec<String> = parent_segments
            .iter()
            .map(|segment| (*segment).to_owned())
            .collect();
        let parent_refs: Vec<&str> = parent_dir_segments.iter().map(String::as_str).collect();
        let parent = self.parent_for(&path, &parent_refs)?;
        if let Some(size) = size {
            let file = parent
                .open_with(&leaf, OpenOptions::new().write(true).create_new(true))
                .map_err(|error| map_io_error(&path, &error))?;
            self.current = Some((file, path, size));
            if size == 0 {
                self.append(&[])?;
            }
        } else {
            parent
                .create_dir(&leaf)
                .map_err(|error| map_io_error(&path, &error))?;
        }
        Ok(())
    }

    pub fn append(&mut self, data: &[u8]) -> Result<(), ZeexError> {
        let Some((file, path, remaining)) = self.current.as_mut() else {
            return Err(self.incomplete());
        };
        let Some(left) = remaining.checked_sub(data.len() as u64) else {
            return Err(self.incomplete());
        };
        file.write_all(data)
            .map_err(|error| map_io_error(path, &error))?;
        if left == 0 {
            file.flush().map_err(|error| map_io_error(path, &error))?;
            self.current = None;
        } else {
            *remaining = left;
        }
        Ok(())
    }

    pub fn prepare(self) -> Result<PreparedEntry, ZeexError> {
        if self.current.is_some() {
            return Err(self.incomplete());
        }
        drop(self.last_parent);
        #[cfg(any(target_os = "android", target_os = "linux"))]
        {
            let syncable = self
                .directory
                .open(".")
                .map_err(|error| map_io_error(&self.destination, &error))?;
            rustix::fs::syncfs(&syncable)
                .map_err(|error| map_io_error(&self.destination, &error.into()))?;
        }
        #[cfg(not(any(target_os = "android", target_os = "linux")))]
        sync_dir_handle(&self.directory, &self.destination)?;
        drop(self.directory);
        sync_dir_handle(self.guard.temp_dir(), INTERNAL_TEMP_DIR_NAME)?;
        Ok(PreparedEntry::folder(
            self.root,
            self.destination,
            self.guard,
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn create(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../temp")
                .join(format!(
                    "folder-upload-{label}-{}-{nanos}",
                    std::process::id()
                ));
            fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn staged_folder_validates_entries_lengths_and_cleans_up_on_drop()
    -> Result<(), Box<dyn std::error::Error>> {
        let scratch = Scratch::create("validate")?;
        let root = StorageRoot::new(&scratch.0)?;
        assert!(root.stage_folder_upload("").is_err());
        assert!(root.stage_folder_upload("../escape").is_err());
        assert!(root.stage_folder_upload("missing/folder").is_err());

        let mut staged = root.stage_folder_upload("incoming")?;
        for bad in ["", "../x", "/abs", "a\\b", ".zeex-temp/x", "missing/file"] {
            assert!(staged.begin_entry(bad.into(), Some(0)).is_err(), "{bad}");
        }
        staged.begin_entry("sub".into(), None)?;
        assert!(staged.begin_entry("sub".into(), None).is_err());
        staged.begin_entry("sub/empty".into(), Some(0))?;
        assert_eq!(staged.remaining(), 0);
        staged.begin_entry("sub/data.bin".into(), Some(4))?;
        assert!(staged.begin_entry("other".into(), None).is_err());
        staged.append(b"ab")?;
        assert_eq!(staged.remaining(), 2);
        assert!(staged.append(b"cde").is_err());
        drop(staged);
        assert!(!scratch.0.join("incoming").exists());
        assert!(
            !fs::read_dir(root.internal_temp_dir())?
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().starts_with("stage-"))
        );

        let mut staged = root.stage_folder_upload("published")?;
        staged.begin_entry("empty-dir".into(), None)?;
        staged.begin_entry("sub".into(), None)?;
        staged.begin_entry("sub/note.txt".into(), Some(5))?;
        staged.append(b"he")?;
        staged.append(b"llo")?;
        staged.prepare()?.publish_new()?;
        assert!(scratch.0.join("published/empty-dir").is_dir());
        assert_eq!(
            fs::read(scratch.0.join("published/sub/note.txt"))?,
            b"hello"
        );
        Ok(())
    }
}
