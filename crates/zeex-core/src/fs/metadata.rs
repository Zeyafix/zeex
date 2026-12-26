use std::cmp::Ordering;
use std::time::UNIX_EPOCH;

use cap_std::fs::{Dir, Metadata as CapMetadata};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contracts::{StorageEntryKind, ZeexError};
use crate::fs::confined::{
    is_symlink_or_reparse_point, open_confined_dir, open_parent_for_segments,
};
use crate::fs::error::map_io_error;
use crate::fs::path::{
    StorageRoot, classify_path_protection, is_hidden_entry_metadata, parse_relative_segments,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PathProtection {
    #[default]
    None,
    InternalReadOnly,
    SystemReadOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StorageEntryMetadata {
    pub name: String,
    pub relative_path: String,
    pub kind: StorageEntryKind,
    pub size_bytes: u64,
    pub modified_unix_secs: Option<u64>,
    pub readonly: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub protection: PathProtection,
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
    let protection = classify_path_protection(&relative_path, metadata);
    let hidden = is_hidden_entry_metadata(&name, metadata);
    StorageEntryMetadata {
        name,
        relative_path,
        kind,
        size_bytes,
        modified_unix_secs: modified_unix_secs_from_cap(metadata),
        readonly: protection != PathProtection::None,
        hidden,
        protection,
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

pub(crate) fn cmp_case_insensitive_then_exact(left: &str, right: &str) -> Ordering {
    let folded = if left.is_ascii() && right.is_ascii() {
        left.bytes()
            .map(|b| b.to_ascii_lowercase())
            .cmp(right.bytes().map(|b| b.to_ascii_lowercase()))
    } else {
        left.chars()
            .flat_map(char::to_lowercase)
            .cmp(right.chars().flat_map(char::to_lowercase))
    };
    folded.then_with(|| left.cmp(right))
}

fn cmp_entry_metadata(left: &StorageEntryMetadata, right: &StorageEntryMetadata) -> Ordering {
    let left_rank = u8::from(left.kind != StorageEntryKind::Directory);
    let right_rank = u8::from(right.kind != StorageEntryKind::Directory);
    left_rank
        .cmp(&right_rank)
        .then_with(|| cmp_case_insensitive_then_exact(&left.name, &right.name))
}

pub(crate) fn visible_name(
    raw: std::ffi::OsString,
    path: &str,
) -> Result<Option<String>, ZeexError> {
    let name = raw.into_string().map_err(|_| ZeexError::InvalidPath {
        path: path.to_owned(),
        reason: String::from("directory contains an entry with a non-UTF-8 name"),
    })?;
    Ok(Some(name))
}

pub(crate) fn child_path(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_owned()
    } else {
        format!("{path}/{name}")
    }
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

    pub(crate) fn directory_paths(
        &self,
        path: &str,
    ) -> Result<std::collections::BTreeSet<String>, ZeexError> {
        let dir = self.open_confined_dir_for_relative(path, "expected a directory")?;
        let mut paths = std::collections::BTreeSet::new();
        for entry in dir.entries().map_err(|e| map_io_error(path, &e))? {
            let entry = entry.map_err(|e| map_io_error(path, &e))?;
            if let Some(name) = visible_name(entry.file_name(), path)? {
                paths.insert(child_path(path, &name));
            }
        }
        Ok(paths)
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

        for entry_result in dir_entries {
            let entry = entry_result.map_err(|error| map_io_error(&canonical_dir, &error))?;
            let Some(name) = visible_name(entry.file_name(), &canonical_dir)? else {
                continue;
            };
            let child_relative = child_path(&canonical_dir, &name);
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

#[cfg(test)]
mod tests {
    use super::cmp_case_insensitive_then_exact;

    #[test]
    fn ascii_and_mixed_names_keep_unicode_order_and_exact_ties() {
        let mut names: Vec<_> = (0_u8..=127)
            .map(|byte| format!("prefix{}1", char::from(byte)))
            .collect();
        names.extend(
            [
                "", "a", "A", "aa", "aA", "Z.txt", "z.TXT", "Файл", "файл", "東京", "İ",
                "i\u{307}", "K", "\u{212a}", "straße", "STRASSE", "ΟΣ", "οσ",
            ]
            .map(String::from),
        );
        let reference: Vec<_> = names
            .iter()
            .map(|s| s.chars().flat_map(char::to_lowercase).collect::<String>())
            .collect();
        for (left, a) in names.iter().zip(&reference) {
            for (right, b) in names.iter().zip(&reference) {
                assert_eq!(
                    cmp_case_insensitive_then_exact(left, right),
                    a.cmp(b).then_with(|| left.cmp(right)),
                    "{left:?} and {right:?}"
                );
            }
        }
    }
}
