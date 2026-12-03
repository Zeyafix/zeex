use std::io;
use std::path::Path;

use cap_std::fs::{Dir, OpenOptions as CapOpenOptions};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::contracts::ZeexError;
use crate::fs::STREAM_COPY_BUFFER_BYTES;
use crate::fs::atomic::PublishMode;
use crate::fs::confined::{
    clone_dir, is_case_only_same_entry, is_segment_path_same_or_descendant,
    is_symlink_or_reparse_point, open_confined_dir_owned, open_parent_for_segments,
    open_regular_file_read, open_regular_subdir, remove_confined_dir_tree, remove_entry_in_dir,
};
use crate::fs::error::{is_cross_device_error, map_io_error};
use crate::fs::metadata::{StorageEntryMetadata, metadata_for_entry_in_dir};
use crate::fs::path::{StorageRoot, ValidatedPath, parse_non_root_segments, validate_entry_name};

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
    parent_dir: Dir,
    dir_name: String,
    reported_path: String,
    armed: bool,
}

impl DirRollbackGuard {
    fn new(parent_dir: Dir, dir_name: String, reported_path: String) -> Self {
        Self {
            parent_dir,
            dir_name,
            reported_path,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for DirRollbackGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = remove_confined_dir_tree(&self.parent_dir, &self.dir_name, &self.reported_path);
        }
    }
}

struct CopyDirectoryProgress<'a> {
    files_copied: u64,
    directories_created: u64,
    bytes_copied: u64,
    work_stack: Vec<CopyWorkItem>,
    buffer: &'a mut [u8],
}

struct CopyWorkItem {
    source_segments: Vec<String>,
    source_relative: String,
    dest_segments: Vec<String>,
    dest_relative: String,
}

fn ensure_target_slot_available(
    parent_dir: &Dir,
    leaf: &str,
    reported_path: &str,
    allow_existing_same_entry: bool,
) -> Result<(), ZeexError> {
    match parent_dir.symlink_metadata(leaf) {
        Ok(meta) => {
            if is_symlink_or_reparse_point(&meta) {
                return Err(ZeexError::InvalidPath {
                    path: reported_path.to_owned(),
                    reason: String::from("path escapes storage root through symlink or mount"),
                });
            }
            if !allow_existing_same_entry {
                return Err(ZeexError::AlreadyExists {
                    path: reported_path.to_owned(),
                });
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(map_io_error(reported_path, &error)),
    }
}

impl StorageRoot {
    pub(crate) fn is_case_only_same_entry_rename(
        &self,
        from: &ValidatedPath,
        to: &ValidatedPath,
    ) -> bool {
        let Ok(from_segments) = parse_non_root_segments(from.relative_path()) else {
            return false;
        };
        let Ok(to_segments) = parse_non_root_segments(to.relative_path()) else {
            return false;
        };
        let Ok((parent_dir, _)) =
            open_parent_for_segments(self.root_dir(), &from_segments, from.relative_path())
        else {
            return false;
        };
        is_case_only_same_entry(&from_segments, &to_segments, &parent_dir)
    }

    pub(crate) fn is_directory_target_inside_source(
        &self,
        from: &ValidatedPath,
        to: &ValidatedPath,
    ) -> bool {
        let Ok(from_segments) = parse_non_root_segments(from.relative_path()) else {
            return false;
        };
        let Ok(to_segments) = parse_non_root_segments(to.relative_path()) else {
            return false;
        };
        is_segment_path_same_or_descendant(
            self.root_dir(),
            &from_segments,
            &to_segments,
            to.relative_path(),
        )
        .unwrap_or(false)
    }

    pub fn create_file(&self, relative_path: &str) -> Result<StorageEntryMetadata, ZeexError> {
        let segments = parse_non_root_segments(relative_path)?;
        let canonical_relative = segments.join("/");
        let (parent_dir, leaf) =
            open_parent_for_segments(self.root_dir(), &segments, &canonical_relative)?;

        ensure_target_slot_available(&parent_dir, &leaf, &canonical_relative, false)?;

        let mut options = CapOpenOptions::new();
        options.write(true).create_new(true);
        let file = parent_dir
            .open_with(&leaf, &options)
            .map_err(|error| map_io_error(&canonical_relative, &error))?;
        drop(file);

        metadata_for_entry_in_dir(&parent_dir, &leaf, &canonical_relative)
    }

    pub fn create_directory(&self, relative_path: &str) -> Result<StorageEntryMetadata, ZeexError> {
        let segments = parse_non_root_segments(relative_path)?;
        let canonical_relative = segments.join("/");
        let (parent_dir, leaf) =
            open_parent_for_segments(self.root_dir(), &segments, &canonical_relative)?;

        ensure_target_slot_available(&parent_dir, &leaf, &canonical_relative, false)?;

        parent_dir
            .create_dir(&leaf)
            .map_err(|error| map_io_error(&canonical_relative, &error))?;

        metadata_for_entry_in_dir(&parent_dir, &leaf, &canonical_relative)
    }

    pub fn rename_entry(
        &self,
        from_relative: &str,
        to_relative: &str,
    ) -> Result<StorageEntryMetadata, ZeexError> {
        let from_segments = parse_non_root_segments(from_relative)?;
        let to_segments = parse_non_root_segments(to_relative)?;
        let from_canonical_rel = from_segments.join("/");
        let to_canonical_rel = to_segments.join("/");

        let (from_parent, from_leaf) =
            open_parent_for_segments(self.root_dir(), &from_segments, &from_canonical_rel)?;
        let from_meta = from_parent
            .symlink_metadata(&from_leaf)
            .map_err(|error| map_io_error(&from_canonical_rel, &error))?;
        if is_symlink_or_reparse_point(&from_meta) {
            return Err(ZeexError::InvalidPath {
                path: from_canonical_rel,
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }

        let (to_parent, to_leaf) =
            open_parent_for_segments(self.root_dir(), &to_segments, &to_canonical_rel)?;

        let case_only_same = is_case_only_same_entry(&from_segments, &to_segments, &from_parent);

        if from_meta.is_dir()
            && is_segment_path_same_or_descendant(
                self.root_dir(),
                &from_segments,
                &to_segments,
                &to_canonical_rel,
            )?
            && !case_only_same
        {
            return Err(ZeexError::InvalidPath {
                path: to_canonical_rel,
                reason: String::from("cannot rename a directory into itself or its descendant"),
            });
        }

        ensure_target_slot_available(&to_parent, &to_leaf, &to_canonical_rel, case_only_same)?;

        from_parent
            .rename(&from_leaf, &to_parent, &to_leaf)
            .map_err(|error| map_io_error(&to_canonical_rel, &error))?;

        metadata_for_entry_in_dir(&to_parent, &to_leaf, &to_canonical_rel)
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
        let from_segments = parse_non_root_segments(from.relative_path())?;
        let to_segments = parse_non_root_segments(to.relative_path())?;

        let (from_parent, from_leaf) =
            open_parent_for_segments(self.root_dir(), &from_segments, from.relative_path())?;
        let from_meta = from_parent
            .symlink_metadata(&from_leaf)
            .map_err(|error| map_io_error(from.relative_path(), &error))?;
        if is_symlink_or_reparse_point(&from_meta) {
            return Err(ZeexError::InvalidPath {
                path: from.relative_path().to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }

        let (to_parent, to_leaf) =
            open_parent_for_segments(self.root_dir(), &to_segments, to.relative_path())?;

        let case_only_same = is_case_only_same_entry(&from_segments, &to_segments, &from_parent);

        if from_meta.is_dir()
            && is_segment_path_same_or_descendant(
                self.root_dir(),
                &from_segments,
                &to_segments,
                to.relative_path(),
            )?
            && !case_only_same
        {
            return Err(ZeexError::InvalidPath {
                path: to.relative_path().to_owned(),
                reason: String::from("cannot move a directory into itself or its descendant"),
            });
        }

        ensure_target_slot_available(&to_parent, &to_leaf, to.relative_path(), case_only_same)?;

        match from_parent.rename(&from_leaf, &to_parent, &to_leaf) {
            Ok(()) => {
                let (files_moved, bytes_moved) = if from_meta.is_file() {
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
                drop(from_parent);
                drop(to_parent);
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
        let fresh_from = self.ensure_owned_non_root(from)?;
        let fresh_to = self.ensure_owned_non_root(to)?;
        let from_segments = parse_non_root_segments(fresh_from.relative_path())?;
        let to_segments = parse_non_root_segments(fresh_to.relative_path())?;

        let (from_parent, from_leaf) =
            open_parent_for_segments(self.root_dir(), &from_segments, fresh_from.relative_path())?;
        let from_meta = from_parent
            .symlink_metadata(&from_leaf)
            .map_err(|error| map_io_error(fresh_from.relative_path(), &error))?;
        if is_symlink_or_reparse_point(&from_meta) {
            return Err(ZeexError::InvalidPath {
                path: fresh_from.relative_path().to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }

        let (to_parent, to_leaf) =
            open_parent_for_segments(self.root_dir(), &to_segments, fresh_to.relative_path())?;

        if from_meta.is_dir()
            && is_segment_path_same_or_descendant(
                self.root_dir(),
                &from_segments,
                &to_segments,
                fresh_to.relative_path(),
            )?
        {
            return Err(ZeexError::InvalidPath {
                path: fresh_to.relative_path().to_owned(),
                reason: String::from("cannot copy a directory into itself or its descendant"),
            });
        }

        ensure_target_slot_available(&to_parent, &to_leaf, fresh_to.relative_path(), false)?;

        let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];

        if from_meta.is_file() {
            let mut source_file =
                open_regular_file_read(&from_parent, &from_leaf, fresh_from.relative_path())?;
            drop(to_parent);
            let bytes_copied = self.atomic_write_to_segments_reopening(
                &to_segments,
                fresh_to.relative_path(),
                &mut source_file,
                &mut buffer,
                PublishMode::CreateNewOnly,
            )?;
            return Ok(CopyReport {
                source_relative_path: fresh_from.relative_path().to_owned(),
                destination_relative_path: fresh_to.relative_path().to_owned(),
                files_copied: 1,
                directories_created: 0,
                bytes_copied,
            });
        }

        if from_meta.is_dir() {
            let _ = open_regular_subdir(
                &from_parent,
                &from_leaf,
                fresh_from.relative_path(),
                "source path is not a directory",
            )?;
            drop(from_parent);
            let source_owned: Vec<String> = from_segments
                .iter()
                .map(|segment| (*segment).to_owned())
                .collect();
            let dest_owned: Vec<String> = to_segments
                .iter()
                .map(|segment| (*segment).to_owned())
                .collect();
            return self.copy_directory_iterative(
                source_owned,
                fresh_from.relative_path(),
                &to_parent,
                &to_leaf,
                dest_owned,
                fresh_to.relative_path(),
                &mut buffer,
            );
        }

        Err(ZeexError::InvalidPath {
            path: fresh_from.relative_path().to_owned(),
            reason: String::from("unsupported filesystem entry type for copy"),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn copy_directory_iterative(
        &self,
        source_segments: Vec<String>,
        source_relative: &str,
        dest_parent: &Dir,
        dest_leaf: &str,
        dest_segments: Vec<String>,
        dest_relative: &str,
        buffer: &mut [u8],
    ) -> Result<CopyReport, ZeexError> {
        dest_parent
            .create_dir(dest_leaf)
            .map_err(|error| map_io_error(dest_relative, &error))?;
        let guard_parent = clone_dir(dest_parent, dest_relative)?;
        let mut rollback_guard =
            DirRollbackGuard::new(guard_parent, dest_leaf.to_owned(), dest_relative.to_owned());

        let mut progress = CopyDirectoryProgress {
            files_copied: 0,
            directories_created: 1,
            bytes_copied: 0,
            work_stack: vec![CopyWorkItem {
                source_segments,
                source_relative: source_relative.to_owned(),
                dest_segments,
                dest_relative: dest_relative.to_owned(),
            }],
            buffer,
        };

        while let Some(item) = progress.work_stack.pop() {
            self.copy_directory_children(&item, &mut progress)?;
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
        item: &CopyWorkItem,
        progress: &mut CopyDirectoryProgress<'_>,
    ) -> Result<(), ZeexError> {
        let source_dir = open_confined_dir_owned(
            self.root_dir(),
            &item.source_segments,
            &item.source_relative,
            "source path is not a directory",
        )?;
        let dest_dir = open_confined_dir_owned(
            self.root_dir(),
            &item.dest_segments,
            &item.dest_relative,
            "destination path is not a directory",
        )?;

        let entries = source_dir
            .entries()
            .map_err(|error| map_io_error(&item.source_relative, &error))?;
        for entry_result in entries {
            let entry =
                entry_result.map_err(|error| map_io_error(&item.source_relative, &error))?;
            let entry_name =
                entry
                    .file_name()
                    .into_string()
                    .map_err(|_| ZeexError::InvalidPath {
                        path: item.source_relative.clone(),
                        reason: String::from("directory contains an entry with a non-UTF-8 name"),
                    })?;
            validate_entry_name(&entry_name)?;

            let child_source_relative = format!("{}/{entry_name}", item.source_relative);
            let child_dest_relative = format!("{}/{entry_name}", item.dest_relative);

            let child_meta = source_dir
                .symlink_metadata(&entry_name)
                .map_err(|error| map_io_error(&child_source_relative, &error))?;
            if is_symlink_or_reparse_point(&child_meta) {
                return Err(ZeexError::InvalidPath {
                    path: child_source_relative,
                    reason: String::from("path escapes storage root through symlink or mount"),
                });
            }

            if child_meta.is_file() {
                let mut source_file =
                    open_regular_file_read(&source_dir, &entry_name, &child_source_relative)?;
                let written = self.atomic_write_into_dir(
                    &dest_dir,
                    &entry_name,
                    &child_dest_relative,
                    &mut source_file,
                    progress.buffer,
                    PublishMode::CreateNewOnly,
                )?;
                progress.files_copied = progress.files_copied.saturating_add(1);
                progress.bytes_copied = progress.bytes_copied.saturating_add(written);
            } else if child_meta.is_dir() {
                let mut child_source_segments = item.source_segments.clone();
                child_source_segments.push(entry_name.clone());
                let mut child_dest_segments = item.dest_segments.clone();
                child_dest_segments.push(entry_name.clone());

                let source_refs: Vec<&str> =
                    child_source_segments.iter().map(String::as_str).collect();
                let dest_refs: Vec<&str> = child_dest_segments.iter().map(String::as_str).collect();
                if is_segment_path_same_or_descendant(
                    self.root_dir(),
                    &source_refs,
                    &dest_refs,
                    &child_source_relative,
                )? {
                    return Err(ZeexError::InvalidPath {
                        path: child_source_relative,
                        reason: String::from(
                            "symlink cycle or recursive containment detected during copy",
                        ),
                    });
                }

                dest_dir
                    .create_dir(&entry_name)
                    .map_err(|error| map_io_error(&child_dest_relative, &error))?;
                progress.directories_created = progress.directories_created.saturating_add(1);
                progress.work_stack.push(CopyWorkItem {
                    source_segments: child_source_segments,
                    source_relative: child_source_relative,
                    dest_segments: child_dest_segments,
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
        let fresh_from = self.ensure_owned_non_root(from)?;
        let fresh_to = self.ensure_owned_non_root(to)?;
        let from_segments = parse_non_root_segments(fresh_from.relative_path())?;
        let to_segments = parse_non_root_segments(fresh_to.relative_path())?;

        let (from_parent, from_leaf) =
            open_parent_for_segments(self.root_dir(), &from_segments, fresh_from.relative_path())?;
        let from_meta = from_parent
            .symlink_metadata(&from_leaf)
            .map_err(|error| map_io_error(fresh_from.relative_path(), &error))?;
        if is_symlink_or_reparse_point(&from_meta) {
            return Err(ZeexError::InvalidPath {
                path: fresh_from.relative_path().to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }
        let from_is_file = from_meta.is_file();
        drop(from_parent);

        let report = self.copy_validated_entry(&fresh_from, &fresh_to)?;

        let (to_parent, to_leaf) =
            open_parent_for_segments(self.root_dir(), &to_segments, fresh_to.relative_path())?;
        let dest_meta = to_parent
            .symlink_metadata(&to_leaf)
            .map_err(|error| map_io_error(fresh_to.relative_path(), &error))?;
        if from_is_file && dest_meta.len() != report.bytes_copied {
            return Err(ZeexError::Internal {
                detail: format!(
                    "destination size verification failed after streaming move of {}",
                    fresh_to.relative_path()
                ),
            });
        }
        drop(to_parent);

        let (remove_parent, remove_leaf) =
            open_parent_for_segments(self.root_dir(), &from_segments, fresh_from.relative_path())?;
        remove_entry_in_dir(&remove_parent, &remove_leaf, fresh_from.relative_path())?;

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
        let from_segments = self.internal_segments_for_resolved_path(from_path, from_reported)?;
        let to_segments = self.internal_segments_for_resolved_path(to_path, to_reported)?;
        let (from_parent, from_leaf) =
            self.open_internal_parent_for_resolved_path(from_path, from_reported)?;
        let (to_parent, to_leaf) =
            self.open_internal_parent_for_resolved_path(to_path, to_reported)?;

        let from_meta = from_parent
            .symlink_metadata(&from_leaf)
            .map_err(|error| map_io_error(from_reported, &error))?;
        if is_symlink_or_reparse_point(&from_meta) {
            return Err(ZeexError::InvalidPath {
                path: from_reported.to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }

        match from_parent.rename(&from_leaf, &to_parent, &to_leaf) {
            Ok(()) => Ok(()),
            Err(error) if is_cross_device_error(&error) => {
                let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];
                if from_meta.is_file() {
                    let mut source_file =
                        open_regular_file_read(&from_parent, &from_leaf, from_reported)?;
                    let bytes_copied = self.atomic_write_into_dir(
                        &to_parent,
                        &to_leaf,
                        to_reported,
                        &mut source_file,
                        &mut buffer,
                        PublishMode::CreateNewOnly,
                    )?;
                    drop(source_file);
                    let dest_meta = to_parent
                        .symlink_metadata(&to_leaf)
                        .map_err(|meta_error| map_io_error(to_reported, &meta_error))?;
                    if dest_meta.len() != bytes_copied {
                        return Err(ZeexError::Internal {
                            detail: format!(
                                "destination size verification failed after cross-device move to {to_reported}"
                            ),
                        });
                    }
                    remove_entry_in_dir(&from_parent, &from_leaf, from_reported)?;
                    Ok(())
                } else if from_meta.is_dir() {
                    let _ = open_regular_subdir(
                        &from_parent,
                        &from_leaf,
                        from_reported,
                        "source path is not a directory",
                    )?;
                    let _ = self.copy_directory_iterative(
                        from_segments,
                        from_reported,
                        &to_parent,
                        &to_leaf,
                        to_segments,
                        to_reported,
                        &mut buffer,
                    )?;
                    remove_entry_in_dir(&from_parent, &from_leaf, from_reported)?;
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
