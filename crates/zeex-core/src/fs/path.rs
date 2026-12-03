use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use cap_std::fs::Dir;

use crate::contracts::ZeexError;
use crate::fs::confined::{
    clone_dir, is_symlink_or_reparse_point, open_confined_dir, open_confined_dir_owned,
    open_parent_for_segments, open_regular_file_read, open_regular_subdir, open_root_dir,
};
use crate::fs::error::map_io_error;
use crate::fs::{INTERNAL_TEMP_DIR_NAME, INTERNAL_TRASH_DIR_NAME};

const WINDOWS_RESERVED_DEVICE_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

#[derive(Debug, Clone)]
pub struct StorageRoot {
    canonical_root: PathBuf,
    root_dir: Arc<Dir>,
}

impl PartialEq for StorageRoot {
    fn eq(&self, other: &Self) -> bool {
        self.canonical_root == other.canonical_root
    }
}

impl Eq for StorageRoot {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedPath {
    root_path: PathBuf,
    relative_path: String,
    resolved_path: PathBuf,
    is_root: bool,
}

impl ValidatedPath {
    #[must_use]
    pub fn relative_path(&self) -> &str {
        &self.relative_path
    }

    #[must_use]
    pub fn resolved_path(&self) -> &Path {
        &self.resolved_path
    }

    #[must_use]
    pub fn is_root(&self) -> bool {
        self.is_root
    }

    #[must_use]
    pub fn file_name(&self) -> Option<&str> {
        if self.is_root {
            return None;
        }
        self.relative_path
            .rsplit('/')
            .next()
            .filter(|segment| !segment.is_empty())
    }

    #[must_use]
    pub fn parent_relative_path(&self) -> Option<&str> {
        if self.is_root {
            return None;
        }
        match self.relative_path.rsplit_once('/') {
            Some((parent, _)) => Some(parent),
            None => Some(""),
        }
    }

    #[must_use]
    pub fn is_same_or_descendant_of(&self, ancestor: &Self) -> bool {
        if self.root_path != ancestor.root_path {
            return false;
        }
        if ancestor.is_root {
            return true;
        }
        if self.resolved_path.starts_with(&ancestor.resolved_path) {
            return true;
        }
        self.relative_path == ancestor.relative_path
            || self
                .relative_path
                .strip_prefix(&ancestor.relative_path)
                .is_some_and(|rest| rest.starts_with('/'))
    }

    pub(crate) fn root_path(&self) -> &Path {
        &self.root_path
    }
}

impl fmt::Display for ValidatedPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.relative_path)
    }
}

fn is_windows_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    WINDOWS_RESERVED_DEVICE_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

fn has_windows_drive_prefix(raw_path: &str) -> bool {
    let mut chars = raw_path.chars();
    matches!(
        (chars.next(), chars.next()),
        (Some(drive), Some(':')) if drive.is_ascii_alphabetic()
    )
}

pub fn validate_entry_name(name: &str) -> Result<(), ZeexError> {
    validate_segment_for_path(name, name)
}

pub(crate) fn validate_segment_for_path(
    segment: &str,
    reported_path: &str,
) -> Result<(), ZeexError> {
    if segment.is_empty() {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("empty path segments are not allowed"),
        });
    }
    if segment.trim().is_empty() {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("blank path segments are not allowed"),
        });
    }
    if segment == "." || segment == ".." {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("dot traversal segments are not allowed"),
        });
    }
    for ch in segment.chars() {
        if ch == '\0' {
            return Err(ZeexError::InvalidPath {
                path: reported_path.to_owned(),
                reason: String::from("null bytes are not allowed in paths"),
            });
        }
        if ch.is_control() {
            return Err(ZeexError::InvalidPath {
                path: reported_path.to_owned(),
                reason: String::from("control characters are not allowed in paths"),
            });
        }
        if ch == '/' || ch == '\\' {
            return Err(ZeexError::InvalidPath {
                path: reported_path.to_owned(),
                reason: String::from("path separators are not allowed inside an entry name"),
            });
        }
        if ch == ':' {
            return Err(ZeexError::InvalidPath {
                path: reported_path.to_owned(),
                reason: String::from("colon characters are not allowed in entry names"),
            });
        }
        if matches!(ch, '<' | '>' | '"' | '|' | '?' | '*') {
            return Err(ZeexError::InvalidPath {
                path: reported_path.to_owned(),
                reason: String::from("reserved filesystem characters are not allowed in paths"),
            });
        }
    }
    if segment.ends_with('.') || segment.ends_with(' ') {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("entry names must not end with a dot or space"),
        });
    }
    if is_windows_reserved_device_name(segment) {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("reserved device names are not allowed"),
        });
    }
    Ok(())
}

pub(crate) fn parse_relative_segments(relative_path: &str) -> Result<Vec<&str>, ZeexError> {
    if relative_path.is_empty() {
        return Ok(Vec::new());
    }
    if relative_path.trim().is_empty() {
        return Err(ZeexError::InvalidPath {
            path: relative_path.to_owned(),
            reason: String::from("path must not be blank"),
        });
    }
    if relative_path.starts_with('/') || relative_path.starts_with('\\') {
        return Err(ZeexError::InvalidPath {
            path: relative_path.to_owned(),
            reason: String::from("absolute paths are not allowed"),
        });
    }
    if has_windows_drive_prefix(relative_path) {
        return Err(ZeexError::InvalidPath {
            path: relative_path.to_owned(),
            reason: String::from("Windows drive prefixes are not allowed"),
        });
    }
    if relative_path.contains('\\') {
        return Err(ZeexError::InvalidPath {
            path: relative_path.to_owned(),
            reason: String::from("backslash path separators are not allowed"),
        });
    }

    let mut segments = Vec::new();
    for (index, segment) in relative_path.split('/').enumerate() {
        validate_segment_for_path(segment, relative_path)?;
        if index == 0 && segment.eq_ignore_ascii_case(INTERNAL_TEMP_DIR_NAME) {
            return Err(ZeexError::InvalidPath {
                path: relative_path.to_owned(),
                reason: String::from("access to internal service temp directory is reserved"),
            });
        }
        if index == 0 && segment.eq_ignore_ascii_case(INTERNAL_TRASH_DIR_NAME) {
            return Err(ZeexError::InvalidPath {
                path: relative_path.to_owned(),
                reason: String::from("access to internal trash directory is reserved"),
            });
        }
        segments.push(segment);
    }

    Ok(segments)
}

pub(crate) fn parse_non_root_segments(relative_path: &str) -> Result<Vec<&str>, ZeexError> {
    let segments = parse_relative_segments(relative_path)?;
    if segments.is_empty() {
        return Err(ZeexError::InvalidPath {
            path: relative_path.to_owned(),
            reason: String::from("operation is not allowed on storage root itself"),
        });
    }
    Ok(segments)
}

impl StorageRoot {
    pub fn new(root_path: impl AsRef<Path>) -> Result<Self, ZeexError> {
        let raw_root = root_path.as_ref();
        let display = raw_root.display().to_string();
        let canonical_root =
            fs::canonicalize(raw_root).map_err(|error| map_io_error(&display, &error))?;
        let metadata =
            fs::metadata(&canonical_root).map_err(|error| map_io_error(&display, &error))?;
        if !metadata.is_dir() {
            return Err(ZeexError::InvalidPath {
                path: display,
                reason: String::from("storage root must be a directory"),
            });
        }
        let root_dir = Arc::new(open_root_dir(&canonical_root, &display)?);
        Ok(Self {
            canonical_root,
            root_dir,
        })
    }

    #[must_use]
    pub fn root_path(&self) -> &Path {
        &self.canonical_root
    }

    #[must_use]
    pub fn root_validated_path(&self) -> ValidatedPath {
        ValidatedPath {
            root_path: self.canonical_root.clone(),
            relative_path: String::new(),
            resolved_path: self.canonical_root.clone(),
            is_root: true,
        }
    }

    #[must_use]
    pub fn internal_temp_dir(&self) -> PathBuf {
        self.canonical_root.join(INTERNAL_TEMP_DIR_NAME)
    }

    #[must_use]
    pub fn internal_trash_dir(&self) -> PathBuf {
        self.canonical_root.join(INTERNAL_TRASH_DIR_NAME)
    }

    pub fn open_file(&self, relative_path: &str) -> Result<File, ZeexError> {
        let segments = parse_non_root_segments(relative_path)?;
        let (parent_dir, leaf) =
            open_parent_for_segments(&self.root_dir, &segments, relative_path)?;
        let file = open_regular_file_read(&parent_dir, &leaf, relative_path)?;
        Ok(file.into_std())
    }

    pub fn resolve(&self, relative_path: &str) -> Result<ValidatedPath, ZeexError> {
        let segments = parse_relative_segments(relative_path)?;
        if segments.is_empty() {
            return Ok(self.root_validated_path());
        }

        let segment_count = segments.len();
        let mut current_dir = clone_dir(&self.root_dir, relative_path)?;

        for (index, segment) in segments.iter().enumerate() {
            let is_last = index + 1 == segment_count;
            match current_dir.symlink_metadata(segment) {
                Ok(meta) => {
                    if is_symlink_or_reparse_point(&meta) {
                        return Err(ZeexError::InvalidPath {
                            path: relative_path.to_owned(),
                            reason: String::from(
                                "path escapes storage root through symlink or mount",
                            ),
                        });
                    }
                    if !is_last {
                        if !meta.is_dir() {
                            return Err(ZeexError::InvalidPath {
                                path: relative_path.to_owned(),
                                reason: String::from("parent path component is not a directory"),
                            });
                        }
                        current_dir = open_regular_subdir(
                            &current_dir,
                            segment,
                            relative_path,
                            "parent path component is not a directory",
                        )?;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    break;
                }
                Err(error) => {
                    return Err(map_io_error(relative_path, &error));
                }
            }
        }

        let mut resolved_path = self.canonical_root.clone();
        for segment in &segments {
            resolved_path.push(segment);
        }

        if !resolved_path.starts_with(&self.canonical_root) {
            return Err(ZeexError::InvalidPath {
                path: relative_path.to_owned(),
                reason: String::from("resolved path escapes storage root"),
            });
        }

        Ok(ValidatedPath {
            root_path: self.canonical_root.clone(),
            relative_path: segments.join("/"),
            resolved_path,
            is_root: false,
        })
    }

    pub fn resolve_non_root(&self, relative_path: &str) -> Result<ValidatedPath, ZeexError> {
        let validated = self.resolve(relative_path)?;
        if validated.is_root() {
            return Err(ZeexError::InvalidPath {
                path: relative_path.to_owned(),
                reason: String::from("operation is not allowed on storage root itself"),
            });
        }
        Ok(validated)
    }

    pub(crate) fn root_dir(&self) -> &Dir {
        &self.root_dir
    }

    pub(crate) fn open_confined_dir_for_relative(
        &self,
        relative_dir: &str,
        not_dir_reason: &str,
    ) -> Result<Dir, ZeexError> {
        let segments = parse_relative_segments(relative_dir)?;
        open_confined_dir(&self.root_dir, &segments, relative_dir, not_dir_reason)
    }

    pub(crate) fn open_parent_for_relative(
        &self,
        relative_path: &str,
    ) -> Result<(Dir, String), ZeexError> {
        let segments = parse_non_root_segments(relative_path)?;
        open_parent_for_segments(&self.root_dir, &segments, relative_path)
    }

    pub(crate) fn ensure_owned_non_root(
        &self,
        target: &ValidatedPath,
    ) -> Result<ValidatedPath, ZeexError> {
        if target.root_path() != self.canonical_root
            || !target.resolved_path().starts_with(&self.canonical_root)
        {
            return Err(ZeexError::InvalidPath {
                path: target.relative_path().to_owned(),
                reason: String::from("validated path does not belong to this storage root"),
            });
        }
        if target.is_root() {
            return Err(ZeexError::InvalidPath {
                path: target.relative_path().to_owned(),
                reason: String::from("operation is not allowed on storage root itself"),
            });
        }
        self.resolve_non_root(target.relative_path())
    }

    pub(crate) fn internal_segments_for_resolved_path(
        &self,
        resolved: &Path,
        reported_path: &str,
    ) -> Result<Vec<String>, ZeexError> {
        let relative =
            resolved
                .strip_prefix(&self.canonical_root)
                .map_err(|_| ZeexError::InvalidPath {
                    path: reported_path.to_owned(),
                    reason: String::from("path does not belong to this storage root"),
                })?;

        let mut segments = Vec::new();
        for component in relative.components() {
            match component {
                Component::Normal(raw) => {
                    let segment = raw.to_str().ok_or_else(|| ZeexError::InvalidPath {
                        path: reported_path.to_owned(),
                        reason: String::from("path contains non-UTF-8 segment"),
                    })?;
                    validate_segment_for_path(segment, reported_path)?;
                    segments.push(segment.to_owned());
                }
                Component::ParentDir
                | Component::CurDir
                | Component::RootDir
                | Component::Prefix(_) => {
                    return Err(ZeexError::InvalidPath {
                        path: reported_path.to_owned(),
                        reason: String::from("non-normal path components are not allowed"),
                    });
                }
            }
        }

        if segments.is_empty() {
            return Err(ZeexError::InvalidPath {
                path: reported_path.to_owned(),
                reason: String::from("operation is not allowed on storage root itself"),
            });
        }

        Ok(segments)
    }

    pub(crate) fn open_internal_parent_for_resolved_path(
        &self,
        resolved: &Path,
        reported_path: &str,
    ) -> Result<(Dir, String), ZeexError> {
        let segments = self.internal_segments_for_resolved_path(resolved, reported_path)?;
        let (leaf, parent_segments) =
            segments
                .split_last()
                .ok_or_else(|| ZeexError::InvalidPath {
                    path: reported_path.to_owned(),
                    reason: String::from("operation is not allowed on storage root itself"),
                })?;
        let parent_dir = open_confined_dir_owned(
            &self.root_dir,
            parent_segments,
            reported_path,
            "parent path is not a directory",
        )?;
        Ok((parent_dir, leaf.clone()))
    }

    pub(crate) fn canonicalize_within_root(
        &self,
        path: &Path,
        reported_path: &str,
    ) -> Result<PathBuf, ZeexError> {
        let (parent_dir, leaf) =
            self.open_internal_parent_for_resolved_path(path, reported_path)?;
        let meta = parent_dir
            .symlink_metadata(&leaf)
            .map_err(|error| map_io_error(reported_path, &error))?;
        if is_symlink_or_reparse_point(&meta) {
            return Err(ZeexError::InvalidPath {
                path: reported_path.to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }
        let canonical =
            fs::canonicalize(path).map_err(|error| map_io_error(reported_path, &error))?;
        if !canonical.starts_with(&self.canonical_root) {
            return Err(ZeexError::InvalidPath {
                path: reported_path.to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }
        Ok(canonical)
    }
}
