use std::fs;
use std::io;

use crate::contracts::{StorageEntryKind, ZeexError};
use crate::fs::error::map_io_error;
use crate::fs::path::{StorageRoot, validate_entry_name};

const MAX_RENAME_ATTEMPTS: u64 = 100_000;

fn split_name_for_rename(name: &str, kind: StorageEntryKind) -> (&str, Option<&str>) {
    if kind == StorageEntryKind::Directory {
        return (name, None);
    }
    match name.rsplit_once('.') {
        Some((stem, extension))
            if !stem.is_empty()
                && !extension.is_empty()
                && !stem.chars().all(|character| character == '.') =>
        {
            (stem, Some(extension))
        }
        _ => (name, None),
    }
}

fn format_renamed_candidate(stem: &str, extension: Option<&str>, counter: u64) -> String {
    match extension {
        Some(ext) => format!("{stem} ({counter}).{ext}"),
        None => format!("{stem} ({counter})"),
    }
}

pub(crate) fn join_relative_path(parent_relative: &str, name: &str) -> String {
    if parent_relative.is_empty() {
        name.to_owned()
    } else {
        format!("{parent_relative}/{name}")
    }
}

pub fn generate_non_conflicting_name(
    root: &StorageRoot,
    parent_relative: &str,
    original_name: &str,
    kind: StorageEntryKind,
) -> Result<String, ZeexError> {
    root.generate_non_conflicting_name(parent_relative, original_name, kind)
}

impl StorageRoot {
    pub fn generate_non_conflicting_name(
        &self,
        parent_relative: &str,
        original_name: &str,
        kind: StorageEntryKind,
    ) -> Result<String, ZeexError> {
        validate_entry_name(original_name)?;
        let parent = self.resolve(parent_relative)?;
        let parent_meta = fs::metadata(parent.resolved_path())
            .map_err(|error| map_io_error(parent.relative_path(), &error))?;
        if !parent_meta.is_dir() {
            return Err(ZeexError::InvalidPath {
                path: parent.relative_path().to_owned(),
                reason: String::from("target parent path is not a directory"),
            });
        }

        let (stem, extension) = split_name_for_rename(original_name, kind);
        for counter in 1..=MAX_RENAME_ATTEMPTS {
            let candidate_name = format_renamed_candidate(stem, extension, counter);
            validate_entry_name(&candidate_name)?;
            let candidate_relative = join_relative_path(parent.relative_path(), &candidate_name);
            let resolved = self.resolve_non_root(&candidate_relative)?;
            match fs::symlink_metadata(resolved.resolved_path()) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Ok(candidate_name);
                }
                Err(error) => return Err(map_io_error(&candidate_relative, &error)),
            }
        }

        Err(ZeexError::Internal {
            detail: format!(
                "exhausted attempts to generate non-conflicting name for {original_name}"
            ),
        })
    }

    pub(crate) fn generate_non_conflicting_relative_path(
        &self,
        parent_relative: &str,
        original_name: &str,
        kind: StorageEntryKind,
    ) -> Result<String, ZeexError> {
        let parent = self.resolve(parent_relative)?;
        let candidate_name =
            self.generate_non_conflicting_name(parent.relative_path(), original_name, kind)?;
        Ok(join_relative_path(parent.relative_path(), &candidate_name))
    }
}
