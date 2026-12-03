use std::cmp::Ordering;
use std::fs;
use std::time::UNIX_EPOCH;

use cap_std::fs::{Dir, Metadata as CapMetadata};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::contracts::{StorageEntryKind, ZeexError};
use crate::fs::confined::{
    is_std_symlink_or_reparse_point, is_symlink_or_reparse_point, open_confined_dir,
    open_parent_for_segments,
};
use crate::fs::error::map_io_error;
use crate::fs::path::{StorageRoot, parse_relative_segments};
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
    if is_std_symlink_or_reparse_point(metadata) {
        StorageEntryKind::Symlink
    } else if metadata.file_type().is_dir() {
        StorageEntryKind::Directory
    } else {
        StorageEntryKind::File
    }
}

pub(crate) fn kind_from_cap_metadata(metadata: &CapMetadata) -> StorageEntryKind {
    if is_symlink_or_reparse_point(metadata) {
        StorageEntryKind::Symlink
    } else if metadata.is_dir() {
        StorageEntryKind::Directory
    } else {
        StorageEntryKind::File
    }
}

fn modified_unix_secs_from_cap(metadata: &CapMetadata) -> Option<u64> {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.into_std().duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
}

pub(crate) fn build_entry_metadata_from_cap(
    name: String,
    relative_path: String,
    metadata: &CapMetadata,
) -> StorageEntryMetadata {
    let kind = kind_from_cap_metadata(metadata);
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
        modified_unix_secs: modified_unix_secs_from_cap(metadata),
        readonly: metadata.permissions().readonly(),
    }
}

pub(crate) fn metadata_for_entry_in_dir(
    parent_dir: &Dir,
    leaf_name: &str,
    relative_path: &str,
) -> Result<StorageEntryMetadata, ZeexError> {
    let metadata = parent_dir
        .symlink_metadata(leaf_name)
        .map_err(|error| map_io_error(relative_path, &error))?;
    if is_symlink_or_reparse_point(&metadata) {
        return Err(ZeexError::InvalidPath {
            path: relative_path.to_owned(),
            reason: String::from("path escapes storage root through symlink or mount"),
        });
    }
    Ok(build_entry_metadata_from_cap(
        leaf_name.to_owned(),
        relative_path.to_owned(),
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
        let segments = parse_relative_segments(relative_path)?;
        if segments.is_empty() {
            let root_meta = self
                .root_dir()
                .dir_metadata()
                .map_err(|error| map_io_error("", &error))?;
            return Ok(build_entry_metadata_from_cap(
                String::new(),
                String::new(),
                &root_meta,
            ));
        }

        let canonical_relative = segments.join("/");
        let (parent_dir, leaf) =
            open_parent_for_segments(self.root_dir(), &segments, &canonical_relative)?;
        metadata_for_entry_in_dir(&parent_dir, &leaf, &canonical_relative)
    }

    pub fn list_directory(
        &self,
        relative_dir: &str,
    ) -> Result<Vec<StorageEntryMetadata>, ZeexError> {
        let segments = parse_relative_segments(relative_dir)?;
        let canonical_dir = segments.join("/");
        let dir = open_confined_dir(
            self.root_dir(),
            &segments,
            &canonical_dir,
            "target path is not a directory",
        )?;

        let dir_entries = dir
            .entries()
            .map_err(|error| map_io_error(&canonical_dir, &error))?;
        let mut entries = Vec::new();
        let is_root = segments.is_empty();

        for entry_result in dir_entries {
            let entry = entry_result.map_err(|error| map_io_error(&canonical_dir, &error))?;
            let raw_name = entry.file_name();
            let name = raw_name.into_string().map_err(|_| ZeexError::InvalidPath {
                path: canonical_dir.clone(),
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
                format!("{canonical_dir}/{name}")
            };

            let entry_meta = dir
                .symlink_metadata(&name)
                .map_err(|error| map_io_error(&child_relative, &error))?;
            entries.push(build_entry_metadata_from_cap(
                name,
                child_relative,
                &entry_meta,
            ));
        }

        entries.sort_by(cmp_entry_metadata);
        Ok(entries)
    }
}
