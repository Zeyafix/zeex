use std::cmp::Ordering;
use std::fs;
use std::time::UNIX_EPOCH;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::contracts::{StorageEntryKind, ZeexError};
use crate::fs::error::map_io_error;
use crate::fs::path::{StorageRoot, ValidatedPath};
use crate::fs::{INTERNAL_TEMP_DIR_NAME, INTERNAL_TRASH_DIR_NAME};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct StorageEntryMetadata {
    pub name: String,
    pub relative_path: String,
    pub kind: StorageEntryKind,
    #[ts(type = "number")]
    pub size_bytes: u64,
    #[ts(type = "number | null")]
    pub modified_unix_secs: Option<u64>,
    pub readonly: bool,
}

pub(crate) fn kind_from_metadata(metadata: &fs::Metadata) -> StorageEntryKind {
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        StorageEntryKind::Symlink
    } else if file_type.is_dir() {
        StorageEntryKind::Directory
    } else {
        StorageEntryKind::File
    }
}

fn modified_unix_secs(metadata: &fs::Metadata) -> Option<u64> {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
}

pub(crate) fn build_entry_metadata(
    name: String,
    relative_path: String,
    metadata: &fs::Metadata,
) -> StorageEntryMetadata {
    let kind = kind_from_metadata(metadata);
    let size_bytes = if kind == StorageEntryKind::Directory {
        0
    } else {
        metadata.len()
    };
    StorageEntryMetadata {
        name,
        relative_path,
        kind,
        size_bytes,
        modified_unix_secs: modified_unix_secs(metadata),
        readonly: metadata.permissions().readonly(),
    }
}

pub(crate) fn metadata_for_validated_path(
    target: &ValidatedPath,
) -> Result<StorageEntryMetadata, ZeexError> {
    let metadata = fs::symlink_metadata(target.resolved_path())
        .map_err(|error| map_io_error(target.relative_path(), &error))?;
    let name = target.file_name().unwrap_or_default().to_owned();
    Ok(build_entry_metadata(
        name,
        target.relative_path().to_owned(),
        &metadata,
    ))
}

fn cmp_case_insensitive_then_exact(left: &str, right: &str) -> Ordering {
    let left_lower = left.chars().flat_map(char::to_lowercase);
    let right_lower = right.chars().flat_map(char::to_lowercase);
    left_lower.cmp(right_lower).then_with(|| left.cmp(right))
}

fn cmp_entry_metadata(left: &StorageEntryMetadata, right: &StorageEntryMetadata) -> Ordering {
    let left_rank = u8::from(left.kind != StorageEntryKind::Directory);
    let right_rank = u8::from(right.kind != StorageEntryKind::Directory);
    left_rank
        .cmp(&right_rank)
        .then_with(|| cmp_case_insensitive_then_exact(&left.name, &right.name))
}

impl StorageRoot {
    pub fn entry_metadata(&self, relative_path: &str) -> Result<StorageEntryMetadata, ZeexError> {
        let validated = self.resolve(relative_path)?;
        metadata_for_validated_path(&validated)
    }

    pub fn list_directory(
        &self,
        relative_dir: &str,
    ) -> Result<Vec<StorageEntryMetadata>, ZeexError> {
        let validated_dir = self.resolve(relative_dir)?;
        let dir_meta = fs::metadata(validated_dir.resolved_path())
            .map_err(|error| map_io_error(validated_dir.relative_path(), &error))?;
        if !dir_meta.is_dir() {
            return Err(ZeexError::InvalidPath {
                path: validated_dir.relative_path().to_owned(),
                reason: String::from("target path is not a directory"),
            });
        }

        let dir_entries = fs::read_dir(validated_dir.resolved_path())
            .map_err(|error| map_io_error(validated_dir.relative_path(), &error))?;
        let mut entries = Vec::new();
        let is_root = validated_dir.is_root();
        let parent_relative = validated_dir.relative_path();

        for entry_result in dir_entries {
            let entry = entry_result
                .map_err(|error| map_io_error(validated_dir.relative_path(), &error))?;
            let raw_name = entry.file_name();
            let name = raw_name.into_string().map_err(|_| ZeexError::InvalidPath {
                path: validated_dir.relative_path().to_owned(),
                reason: String::from("directory contains an entry with a non-UTF-8 name"),
            })?;

            if is_root
                && (name.eq_ignore_ascii_case(INTERNAL_TEMP_DIR_NAME)
                    || name.eq_ignore_ascii_case(INTERNAL_TRASH_DIR_NAME))
            {
                continue;
            }

            let child_relative = if is_root {
                name.clone()
            } else {
                format!("{parent_relative}/{name}")
            };

            let entry_meta = fs::symlink_metadata(entry.path())
                .map_err(|error| map_io_error(&child_relative, &error))?;
            entries.push(build_entry_metadata(name, child_relative, &entry_meta));
        }

        entries.sort_by(cmp_entry_metadata);
        Ok(entries)
    }
}
