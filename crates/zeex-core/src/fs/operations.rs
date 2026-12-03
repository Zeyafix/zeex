use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::contracts::ZeexError;
use crate::fs::STREAM_COPY_BUFFER_BYTES;
use crate::fs::atomic::{PublishMode, ensure_parent_directory};
use crate::fs::error::{is_cross_device_error, map_io_error};
use crate::fs::metadata::{StorageEntryMetadata, metadata_for_validated_path};
use crate::fs::path::{StorageRoot, ValidatedPath, validate_entry_name};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct CopyReport {
    pub source_relative_path: String,
    pub destination_relative_path: String,
    #[ts(type = "number")]
    pub files_copied: u64,
    #[ts(type = "number")]
    pub directories_created: u64,
    #[ts(type = "number")]
    pub bytes_copied: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct MoveReport {
    pub source_relative_path: String,
    pub destination_relative_path: String,
    pub used_streaming_fallback: bool,
    #[ts(type = "number")]
    pub files_moved: u64,
    #[ts(type = "number")]
    pub directories_created: u64,
    #[ts(type = "number")]
    pub bytes_moved: u64,
}

#[derive(Debug)]
struct DirRollbackGuard {
    path: PathBuf,
    armed: bool,
}

impl DirRollbackGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for DirRollbackGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

struct CopyDirectoryProgress<'a> {
    files_copied: u64,
    directories_created: u64,
    bytes_copied: u64,
    active_ancestors: HashSet<PathBuf>,
    work_stack: Vec<CopyWorkItem>,
    buffer: &'a mut [u8],
}

enum CopyWorkItem {
    EnterDir {
        source_canonical: PathBuf,
        source_relative: String,
        dest_path: PathBuf,
        dest_relative: String,
    },
    LeaveDir {
        source_canonical: PathBuf,
    },
}

pub(crate) fn is_case_only_same_entry_rename(
    from: &ValidatedPath,
    to: &ValidatedPath,
    from_canonical: &Path,
) -> bool {
    if from.parent_relative_path() != to.parent_relative_path() {
        return false;
    }
    let Some((from_name, to_name)) = from.file_name().zip(to.file_name()) else {
        return false;
    };
    if from_name == to_name || from_name.to_lowercase() != to_name.to_lowercase() {
        return false;
    }
    fs::canonicalize(to.resolved_path()).is_ok_and(|to_canonical| to_canonical == from_canonical)
}

pub(crate) fn is_directory_target_inside_source(from_canonical: &Path, to: &ValidatedPath) -> bool {
    if to.resolved_path().starts_with(from_canonical) {
        return true;
    }
    fs::canonicalize(to.resolved_path())
        .is_ok_and(|to_canonical| to_canonical.starts_with(from_canonical))
}

impl StorageRoot {
    pub fn create_file(&self, relative_path: &str) -> Result<StorageEntryMetadata, ZeexError> {
        let target = self.resolve_non_root(relative_path)?;
        ensure_parent_directory(&target)?;

        if fs::symlink_metadata(target.resolved_path()).is_ok() {
            return Err(ZeexError::AlreadyExists {
                path: target.relative_path().to_owned(),
            });
        }

        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target.resolved_path())
            .map_err(|error| map_io_error(target.relative_path(), &error))?;
        drop(file);

        metadata_for_validated_path(&target)
    }

    pub fn create_directory(&self, relative_path: &str) -> Result<StorageEntryMetadata, ZeexError> {
        let target = self.resolve_non_root(relative_path)?;
        ensure_parent_directory(&target)?;

        if fs::symlink_metadata(target.resolved_path()).is_ok() {
            return Err(ZeexError::AlreadyExists {
                path: target.relative_path().to_owned(),
            });
        }

        fs::create_dir(target.resolved_path())
            .map_err(|error| map_io_error(target.relative_path(), &error))?;

        metadata_for_validated_path(&target)
    }

    pub fn rename_entry(
        &self,
        from_relative: &str,
        to_relative: &str,
    ) -> Result<StorageEntryMetadata, ZeexError> {
        let from = self.resolve_non_root(from_relative)?;
        let to = self.resolve_non_root(to_relative)?;

        let from_canonical =
            self.canonicalize_within_root(from.resolved_path(), from.relative_path())?;
        let from_target_meta = fs::metadata(&from_canonical)
            .map_err(|error| map_io_error(from.relative_path(), &error))?;

        ensure_parent_directory(&to)?;

        if from_target_meta.is_dir()
            && is_directory_target_inside_source(&from_canonical, &to)
            && !is_case_only_same_entry_rename(&from, &to, &from_canonical)
        {
            return Err(ZeexError::InvalidPath {
                path: to.relative_path().to_owned(),
                reason: String::from("cannot rename a directory into itself or its descendant"),
            });
        }

        if fs::symlink_metadata(to.resolved_path()).is_ok()
            && !is_case_only_same_entry_rename(&from, &to, &from_canonical)
        {
            return Err(ZeexError::AlreadyExists {
                path: to.relative_path().to_owned(),
            });
        }

        fs::rename(from.resolved_path(), to.resolved_path())
            .map_err(|error| map_io_error(to.relative_path(), &error))?;

        metadata_for_validated_path(&to)
    }

    pub fn copy_entry(
        &self,
        from_relative: &str,
        to_relative: &str,
    ) -> Result<CopyReport, ZeexError> {
        let from = self.resolve_non_root(from_relative)?;
        let to = self.resolve_non_root(to_relative)?;
        self.copy_validated_entry(&from, &to)
    }

    pub fn move_entry(
        &self,
        from_relative: &str,
        to_relative: &str,
    ) -> Result<MoveReport, ZeexError> {
        let from = self.resolve_non_root(from_relative)?;
        let to = self.resolve_non_root(to_relative)?;

        let from_meta = fs::symlink_metadata(from.resolved_path())
            .map_err(|error| map_io_error(from.relative_path(), &error))?;
        let from_canonical =
            self.canonicalize_within_root(from.resolved_path(), from.relative_path())?;
        let from_target_meta = fs::metadata(&from_canonical)
            .map_err(|error| map_io_error(from.relative_path(), &error))?;

        ensure_parent_directory(&to)?;

        if from_target_meta.is_dir()
            && is_directory_target_inside_source(&from_canonical, &to)
            && !is_case_only_same_entry_rename(&from, &to, &from_canonical)
        {
            return Err(ZeexError::InvalidPath {
                path: to.relative_path().to_owned(),
                reason: String::from("cannot move a directory into itself or its descendant"),
            });
        }

        if fs::symlink_metadata(to.resolved_path()).is_ok()
            && !is_case_only_same_entry_rename(&from, &to, &from_canonical)
        {
            return Err(ZeexError::AlreadyExists {
                path: to.relative_path().to_owned(),
            });
        }

        match fs::rename(from.resolved_path(), to.resolved_path()) {
            Ok(()) => {
                let (files_moved, bytes_moved) = if from_meta.file_type().is_file() {
                    (1, from_meta.len())
                } else {
                    (0, 0)
                };
                Ok(MoveReport {
                    source_relative_path: from.relative_path().to_owned(),
                    destination_relative_path: to.relative_path().to_owned(),
                    used_streaming_fallback: false,
                    files_moved,
                    directories_created: 0,
                    bytes_moved,
                })
            }
            Err(error) if is_cross_device_error(&error) => {
                self.move_via_streaming_fallback(&from, &to)
            }
            Err(error) => Err(map_io_error(to.relative_path(), &error)),
        }
    }

    pub(crate) fn copy_validated_entry(
        &self,
        from: &ValidatedPath,
        to: &ValidatedPath,
    ) -> Result<CopyReport, ZeexError> {
        let from_canonical =
            self.canonicalize_within_root(from.resolved_path(), from.relative_path())?;
        let from_target_meta = fs::metadata(&from_canonical)
            .map_err(|error| map_io_error(from.relative_path(), &error))?;

        ensure_parent_directory(to)?;

        if from_target_meta.is_dir() && is_directory_target_inside_source(&from_canonical, to) {
            return Err(ZeexError::InvalidPath {
                path: to.relative_path().to_owned(),
                reason: String::from("cannot copy a directory into itself or its descendant"),
            });
        }

        if fs::symlink_metadata(to.resolved_path()).is_ok() {
            return Err(ZeexError::AlreadyExists {
                path: to.relative_path().to_owned(),
            });
        }

        let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];

        if from_target_meta.is_file() {
            let bytes_copied = self.copy_single_file(
                &from_canonical,
                from.relative_path(),
                to.resolved_path(),
                to.relative_path(),
                &mut buffer,
            )?;
            return Ok(CopyReport {
                source_relative_path: from.relative_path().to_owned(),
                destination_relative_path: to.relative_path().to_owned(),
                files_copied: 1,
                directories_created: 0,
                bytes_copied,
            });
        }

        if from_target_meta.is_dir() {
            return self.copy_directory_iterative(
                &from_canonical,
                from.relative_path(),
                to.resolved_path(),
                to.relative_path(),
                &mut buffer,
            );
        }

        Err(ZeexError::InvalidPath {
            path: from.relative_path().to_owned(),
            reason: String::from("unsupported filesystem entry type for copy"),
        })
    }

    fn copy_single_file(
        &self,
        source_canonical: &Path,
        source_relative: &str,
        dest_path: &Path,
        dest_relative: &str,
        buffer: &mut [u8],
    ) -> Result<u64, ZeexError> {
        let mut source_file =
            File::open(source_canonical).map_err(|error| map_io_error(source_relative, &error))?;
        self.atomic_write_to_resolved_path(
            dest_path,
            dest_relative,
            &mut source_file,
            buffer,
            PublishMode::CreateNewOnly,
        )
    }

    fn copy_directory_iterative(
        &self,
        source_canonical: &Path,
        source_relative: &str,
        dest_root: &Path,
        dest_relative: &str,
        buffer: &mut [u8],
    ) -> Result<CopyReport, ZeexError> {
        fs::create_dir(dest_root).map_err(|error| map_io_error(dest_relative, &error))?;
        let mut rollback_guard = DirRollbackGuard::new(dest_root.to_path_buf());

        let mut progress = CopyDirectoryProgress {
            files_copied: 0,
            directories_created: 1,
            bytes_copied: 0,
            active_ancestors: HashSet::new(),
            work_stack: vec![CopyWorkItem::EnterDir {
                source_canonical: source_canonical.to_path_buf(),
                source_relative: source_relative.to_owned(),
                dest_path: dest_root.to_path_buf(),
                dest_relative: dest_relative.to_owned(),
            }],
            buffer,
        };

        while let Some(item) = progress.work_stack.pop() {
            match item {
                CopyWorkItem::LeaveDir {
                    source_canonical: dir_canonical,
                } => {
                    progress.active_ancestors.remove(&dir_canonical);
                }
                CopyWorkItem::EnterDir {
                    source_canonical: dir_canonical,
                    source_relative: dir_relative,
                    dest_path: current_dest,
                    dest_relative: current_dest_relative,
                } => {
                    if !progress.active_ancestors.insert(dir_canonical.clone()) {
                        return Err(ZeexError::InvalidPath {
                            path: dir_relative,
                            reason: String::from("symlink cycle detected during directory copy"),
                        });
                    }
                    progress.work_stack.push(CopyWorkItem::LeaveDir {
                        source_canonical: dir_canonical.clone(),
                    });
                    self.copy_directory_children(
                        &dir_canonical,
                        &dir_relative,
                        &current_dest,
                        &current_dest_relative,
                        &mut progress,
                    )?;
                }
            }
        }

        rollback_guard.disarm();

        Ok(CopyReport {
            source_relative_path: source_relative.to_owned(),
            destination_relative_path: dest_relative.to_owned(),
            files_copied: progress.files_copied,
            directories_created: progress.directories_created,
            bytes_copied: progress.bytes_copied,
        })
    }

    fn copy_directory_children(
        &self,
        dir_canonical: &Path,
        dir_relative: &str,
        current_dest: &Path,
        current_dest_relative: &str,
        progress: &mut CopyDirectoryProgress<'_>,
    ) -> Result<(), ZeexError> {
        let entries =
            fs::read_dir(dir_canonical).map_err(|error| map_io_error(dir_relative, &error))?;
        for entry_result in entries {
            let entry = entry_result.map_err(|error| map_io_error(dir_relative, &error))?;
            let entry_name =
                entry
                    .file_name()
                    .into_string()
                    .map_err(|_| ZeexError::InvalidPath {
                        path: dir_relative.to_owned(),
                        reason: String::from("directory contains an entry with a non-UTF-8 name"),
                    })?;
            validate_entry_name(&entry_name)?;

            let child_source_relative = format!("{dir_relative}/{entry_name}");
            let child_dest_relative = format!("{current_dest_relative}/{entry_name}");
            let child_dest_path = current_dest.join(&entry_name);

            let child_canonical =
                self.canonicalize_within_root(&entry.path(), &child_source_relative)?;
            let child_target_meta = fs::metadata(&child_canonical)
                .map_err(|error| map_io_error(&child_source_relative, &error))?;

            if child_target_meta.is_file() {
                let written = self.copy_single_file(
                    &child_canonical,
                    &child_source_relative,
                    &child_dest_path,
                    &child_dest_relative,
                    progress.buffer,
                )?;
                progress.files_copied = progress.files_copied.saturating_add(1);
                progress.bytes_copied = progress.bytes_copied.saturating_add(written);
            } else if child_target_meta.is_dir() {
                if progress.active_ancestors.contains(&child_canonical)
                    || child_dest_path.starts_with(&child_canonical)
                {
                    return Err(ZeexError::InvalidPath {
                        path: child_source_relative,
                        reason: String::from(
                            "symlink cycle or recursive containment detected during copy",
                        ),
                    });
                }
                fs::create_dir(&child_dest_path)
                    .map_err(|error| map_io_error(&child_dest_relative, &error))?;
                progress.directories_created = progress.directories_created.saturating_add(1);
                progress.work_stack.push(CopyWorkItem::EnterDir {
                    source_canonical: child_canonical,
                    source_relative: child_source_relative,
                    dest_path: child_dest_path,
                    dest_relative: child_dest_relative,
                });
            } else {
                return Err(ZeexError::InvalidPath {
                    path: child_source_relative,
                    reason: String::from("unsupported filesystem entry type for copy"),
                });
            }
        }
        Ok(())
    }

    pub(crate) fn move_via_streaming_fallback(
        &self,
        from: &ValidatedPath,
        to: &ValidatedPath,
    ) -> Result<MoveReport, ZeexError> {
        let from_meta = fs::symlink_metadata(from.resolved_path())
            .map_err(|error| map_io_error(from.relative_path(), &error))?;
        let report = self.copy_validated_entry(from, to)?;

        let dest_meta = fs::symlink_metadata(to.resolved_path())
            .map_err(|error| map_io_error(to.relative_path(), &error))?;
        if from_meta.file_type().is_file() && dest_meta.len() != report.bytes_copied {
            return Err(ZeexError::Internal {
                detail: format!(
                    "destination size verification failed after streaming move of {}",
                    to.relative_path()
                ),
            });
        }

        if from_meta.file_type().is_file() {
            fs::remove_file(from.resolved_path())
                .map_err(|error| map_io_error(from.relative_path(), &error))?;
        } else if from_meta.file_type().is_symlink() {
            if let Err(file_error) = fs::remove_file(from.resolved_path())
                && fs::remove_dir(from.resolved_path()).is_err()
            {
                return Err(map_io_error(from.relative_path(), &file_error));
            }
        } else if from_meta.file_type().is_dir() {
            fs::remove_dir_all(from.resolved_path())
                .map_err(|error| map_io_error(from.relative_path(), &error))?;
        } else {
            return Err(ZeexError::InvalidPath {
                path: from.relative_path().to_owned(),
                reason: String::from("unsupported filesystem entry type for move"),
            });
        }

        Ok(MoveReport {
            source_relative_path: report.source_relative_path,
            destination_relative_path: report.destination_relative_path,
            used_streaming_fallback: true,
            files_moved: report.files_copied,
            directories_created: report.directories_created,
            bytes_moved: report.bytes_copied,
        })
    }

    pub(crate) fn move_existing_path_within_root(
        &self,
        from_path: &Path,
        from_reported: &str,
        to_path: &Path,
        to_reported: &str,
    ) -> Result<(), ZeexError> {
        match fs::rename(from_path, to_path) {
            Ok(()) => Ok(()),
            Err(error) if is_cross_device_error(&error) => {
                let from_meta = fs::symlink_metadata(from_path)
                    .map_err(|meta_error| map_io_error(from_reported, &meta_error))?;
                let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];
                if from_meta.file_type().is_file() {
                    let from_canonical = self.canonicalize_within_root(from_path, from_reported)?;
                    let bytes_copied = self.copy_single_file(
                        &from_canonical,
                        from_reported,
                        to_path,
                        to_reported,
                        &mut buffer,
                    )?;
                    let dest_meta = fs::symlink_metadata(to_path)
                        .map_err(|meta_error| map_io_error(to_reported, &meta_error))?;
                    if dest_meta.len() != bytes_copied {
                        return Err(ZeexError::Internal {
                            detail: format!(
                                "destination size verification failed after cross-device move to {to_reported}"
                            ),
                        });
                    }
                    fs::remove_file(from_path)
                        .map_err(|remove_error| map_io_error(from_reported, &remove_error))?;
                    Ok(())
                } else if from_meta.file_type().is_dir() {
                    let from_canonical = self.canonicalize_within_root(from_path, from_reported)?;
                    let _ = self.copy_directory_iterative(
                        &from_canonical,
                        from_reported,
                        to_path,
                        to_reported,
                        &mut buffer,
                    )?;
                    fs::remove_dir_all(from_path)
                        .map_err(|remove_error| map_io_error(from_reported, &remove_error))?;
                    Ok(())
                } else {
                    Err(ZeexError::InvalidPath {
                        path: from_reported.to_owned(),
                        reason: String::from(
                            "unsupported filesystem entry type for cross-device move",
                        ),
                    })
                }
            }
            Err(error) => Err(map_io_error(to_reported, &error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    type TestResult = Result<(), Box<dyn Error>>;
    static UNIT_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct UnitTempDir {
        path: PathBuf,
    }

    impl UnitTempDir {
        fn create(label: &str) -> Result<Self, Box<dyn Error>> {
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let repo_root = manifest_dir
                .parent()
                .and_then(Path::parent)
                .ok_or("failed to resolve workspace root")?;
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let seq = UNIT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = repo_root.join("temp").join(format!(
                "zeex-fs-unit-{label}-{}-{nanos}-{seq}",
                process::id()
            ));
            fs::create_dir_all(&path)?;
            Ok(Self { path })
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for UnitTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn streaming_move_fallback_moves_files_and_nested_directories_and_removes_source() -> TestResult
    {
        let temp_dir = UnitTempDir::create("streaming-move-fallback")?;
        let root = StorageRoot::new(temp_dir.path())?;

        let file_src = root.resolve_non_root("source.bin")?;
        let payload = vec![0x5A_u8; STREAM_COPY_BUFFER_BYTES * 3 + 137];
        root.atomic_write_bytes(&file_src, &payload)?;

        let file_dst = root.resolve_non_root("moved.bin")?;
        let file_report = root.move_via_streaming_fallback(&file_src, &file_dst)?;
        assert!(file_report.used_streaming_fallback);
        assert_eq!(file_report.files_moved, 1);
        assert_eq!(file_report.bytes_moved, u64::try_from(payload.len())?);
        assert!(!file_src.resolved_path().exists());
        assert_eq!(fs::read(file_dst.resolved_path())?, payload);

        root.create_directory("tree")?;
        root.create_directory("tree/nested")?;
        let leaf = root.resolve_non_root("tree/nested/note.txt")?;
        root.atomic_write_bytes(&leaf, b"cross-device-payload")?;

        let dir_src = root.resolve_non_root("tree")?;
        let dir_dst = root.resolve_non_root("tree_moved")?;
        let dir_report = root.move_via_streaming_fallback(&dir_src, &dir_dst)?;
        assert!(dir_report.used_streaming_fallback);
        assert_eq!(dir_report.files_moved, 1);
        assert_eq!(dir_report.directories_created, 2);
        assert_eq!(dir_report.bytes_moved, 20);
        assert!(!dir_src.resolved_path().exists());
        let moved_leaf = root.resolve_non_root("tree_moved/nested/note.txt")?;
        assert_eq!(
            fs::read(moved_leaf.resolved_path())?,
            b"cross-device-payload"
        );

        Ok(())
    }

    #[test]
    fn cross_device_error_classifier_recognizes_standard_error_kind() {
        let err = io::Error::from(io::ErrorKind::CrossesDevices);
        assert!(is_cross_device_error(&err));
        let other = io::Error::from(io::ErrorKind::NotFound);
        assert!(!is_cross_device_error(&other));
    }
}
