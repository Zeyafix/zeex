use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use cap_std::fs::{Dir, File as CapFile, Metadata as CapMetadata};

use crate::contracts::ZeexError;
use crate::fs::confined::{
    clone_dir, is_symlink_or_reparse_point, open_confined_dir, open_parent_for_segments,
    open_regular_file_read, open_regular_file_read_with_metadata, open_regular_subdir,
    open_root_dir,
};
use crate::fs::error::map_io_error;
use crate::fs::metadata::PathProtection;
use crate::fs::{INTERNAL_TEMP_DIR_NAME, INTERNAL_TRASH_DIR_NAME};
use crate::trash::TrashStoreCoordinator;

#[cfg(windows)]
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0002;
#[cfg(windows)]
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x0004;

const WINDOWS_RESERVED_DEVICE_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

#[derive(Debug, Default)]
pub(crate) struct StorageRootCaps {
    pub(crate) temp_dir_synced: AtomicBool,
    pub(crate) hard_link_unsupported: AtomicBool,
    #[cfg(any(target_os = "android", target_os = "linux"))]
    pub(crate) rename_noreplace_unsupported: AtomicBool,
}

#[derive(Debug, Clone)]
pub struct StorageRoot {
    canonical_root: PathBuf,
    root_dir: Arc<Dir>,
    trash_coordinator: Arc<TrashStoreCoordinator>,
    caps: Arc<StorageRootCaps>,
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
    for segment in relative_path.split('/') {
        validate_segment_for_path(segment, relative_path)?;
        segments.push(segment);
    }

    Ok(segments)
}

#[must_use]
pub fn is_protected_internal_path(relative_path: &str) -> bool {
    let trimmed = relative_path.trim_matches('/');
    let Some(first) = trimmed.split('/').next() else {
        return false;
    };
    first.eq_ignore_ascii_case(INTERNAL_TEMP_DIR_NAME)
        || first.eq_ignore_ascii_case(INTERNAL_TRASH_DIR_NAME)
}

pub(crate) fn is_protected_internal_segments(segments: &[&str]) -> bool {
    segments.first().is_some_and(|first| {
        first.eq_ignore_ascii_case(INTERNAL_TEMP_DIR_NAME)
            || first.eq_ignore_ascii_case(INTERNAL_TRASH_DIR_NAME)
    })
}

#[cfg(windows)]
pub(crate) fn is_os_readonly_or_system(metadata: &CapMetadata) -> bool {
    use cap_std::fs::MetadataExt;
    let attrs = metadata.file_attributes();
    if (attrs & FILE_ATTRIBUTE_SYSTEM) != 0 {
        return true;
    }
    !metadata.is_dir() && metadata.permissions().readonly()
}

#[cfg(not(windows))]
pub(crate) fn is_os_readonly_or_system(metadata: &CapMetadata) -> bool {
    metadata.permissions().readonly()
}

#[cfg(windows)]
pub(crate) fn is_hidden_entry_metadata(name: &str, metadata: &CapMetadata) -> bool {
    use cap_std::fs::MetadataExt;
    name.starts_with('.') || (metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN) != 0
}

#[cfg(not(windows))]
pub(crate) fn is_hidden_entry_metadata(name: &str, _metadata: &CapMetadata) -> bool {
    name.starts_with('.')
}

pub(crate) fn classify_path_protection(
    relative_path: &str,
    metadata: &CapMetadata,
) -> PathProtection {
    if is_protected_internal_path(relative_path) {
        PathProtection::InternalReadOnly
    } else if is_os_readonly_or_system(metadata) {
        PathProtection::SystemReadOnly
    } else {
        PathProtection::None
    }
}

pub fn validate_non_root_path(relative_path: &str) -> Result<(), ZeexError> {
    parse_non_root_segments(relative_path).map(drop)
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
        let trash_coordinator = TrashStoreCoordinator::for_root(&canonical_root);
        let root = Self {
            canonical_root,
            root_dir,
            trash_coordinator,
            caps: Arc::new(StorageRootCaps::default()),
        };
        let _ = root.cleanup_stale_staging();
        Ok(root)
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

    pub(crate) fn trash_coordinator(&self) -> &Arc<TrashStoreCoordinator> {
        &self.trash_coordinator
    }

    pub(crate) fn caps(&self) -> &StorageRootCaps {
        &self.caps
    }

    pub(crate) fn open_confined_dir_for_relative(
        &self,
        relative_dir: &str,
        not_dir_reason: &str,
    ) -> Result<Dir, ZeexError> {
        let segments = parse_relative_segments(relative_dir)?;
        open_confined_dir(&self.root_dir, &segments, relative_dir, not_dir_reason)
    }

    pub(crate) fn open_regular_file_with_metadata(
        &self,
        relative_path: &str,
    ) -> Result<(CapFile, CapMetadata), ZeexError> {
        let segments = parse_non_root_segments(relative_path)?;
        let canonical_relative = segments.join("/");
        let (parent_dir, leaf) =
            open_parent_for_segments(&self.root_dir, &segments, &canonical_relative)?;
        open_regular_file_read_with_metadata(&parent_dir, &leaf, &canonical_relative)
    }

    pub(crate) fn validate_existing_directory(
        &self,
        relative_dir: &str,
    ) -> Result<String, ZeexError> {
        let segments = parse_relative_segments(relative_dir)?;
        let canonical_relative = segments.join("/");
        let _dir = open_confined_dir(
            &self.root_dir,
            &segments,
            &canonical_relative,
            "target path is not a directory",
        )?;
        Ok(canonical_relative)
    }

    pub(crate) fn check_replaceable_regular_file_or_missing(
        &self,
        relative_path: &str,
    ) -> Result<(), ZeexError> {
        let segments = parse_non_root_segments(relative_path)?;
        let canonical_relative = segments.join("/");
        let (parent_dir, leaf) =
            open_parent_for_segments(&self.root_dir, &segments, &canonical_relative)?;
        match parent_dir.symlink_metadata(&leaf) {
            Ok(meta) => {
                if is_symlink_or_reparse_point(&meta) {
                    return Err(ZeexError::InvalidPath {
                        path: canonical_relative,
                        reason: String::from("path escapes storage root through symlink or mount"),
                    });
                }
                if meta.is_dir() {
                    return Err(ZeexError::InvalidPath {
                        path: canonical_relative,
                        reason: String::from("cannot overwrite a directory"),
                    });
                }
                if !meta.is_file() {
                    return Err(ZeexError::InvalidPath {
                        path: canonical_relative,
                        reason: String::from("target path is not a regular file"),
                    });
                }
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(map_io_error(&canonical_relative, &error)),
        }
    }

    pub fn path_protection(&self, relative_path: &str) -> PathProtection {
        if is_protected_internal_path(relative_path) {
            return PathProtection::InternalReadOnly;
        }
        let Ok(segments) = parse_relative_segments(relative_path) else {
            return PathProtection::None;
        };
        if segments.is_empty() {
            return self
                .root_dir
                .dir_metadata()
                .ok()
                .filter(is_os_readonly_or_system)
                .map_or(PathProtection::None, |_| PathProtection::SystemReadOnly);
        }
        let Ok(mut current) = clone_dir(&self.root_dir, relative_path) else {
            return PathProtection::None;
        };
        if current
            .dir_metadata()
            .is_ok_and(|meta| is_os_readonly_or_system(&meta))
        {
            return PathProtection::SystemReadOnly;
        }
        for (index, segment) in segments.iter().enumerate() {
            let Ok(meta) = current.symlink_metadata(segment) else {
                break;
            };
            if is_symlink_or_reparse_point(&meta) {
                break;
            }
            if is_os_readonly_or_system(&meta) {
                return PathProtection::SystemReadOnly;
            }
            if index + 1 < segments.len() {
                if !meta.is_dir() {
                    break;
                }
                let Ok(next) = open_regular_subdir(
                    &current,
                    segment,
                    relative_path,
                    "parent path component is not a directory",
                ) else {
                    break;
                };
                current = next;
            }
        }
        PathProtection::None
    }

    #[must_use]
    pub fn is_path_read_only(&self, relative_path: &str) -> bool {
        self.path_protection(relative_path) != PathProtection::None
    }

    pub(crate) fn ensure_writable_target(
        &self,
        segments: &[&str],
        reported_path: &str,
        action: &str,
    ) -> Result<(), ZeexError> {
        if is_protected_internal_segments(segments) {
            return Err(ZeexError::ReadOnlyPath {
                path: reported_path.to_owned(),
                reason: format!("cannot {action} in protected internal directory"),
            });
        }
        let mut current = clone_dir(&self.root_dir, reported_path)?;
        if current
            .dir_metadata()
            .is_ok_and(|meta| is_os_readonly_or_system(&meta))
        {
            return Err(ZeexError::ReadOnlyPath {
                path: reported_path.to_owned(),
                reason: format!("cannot {action} in read-only storage root"),
            });
        }
        for (index, segment) in segments.iter().enumerate() {
            let is_last = index + 1 == segments.len();
            match current.symlink_metadata(segment) {
                Ok(meta) => {
                    if is_symlink_or_reparse_point(&meta) {
                        return Ok(());
                    }
                    if is_os_readonly_or_system(&meta) {
                        return Err(ZeexError::ReadOnlyPath {
                            path: reported_path.to_owned(),
                            reason: format!("cannot {action} on read-only path"),
                        });
                    }
                    if !is_last {
                        if !meta.is_dir() {
                            return Ok(());
                        }
                        current = open_regular_subdir(
                            &current,
                            segment,
                            reported_path,
                            "parent path component is not a directory",
                        )?;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(_) => break,
            }
        }
        Ok(())
    }

    pub(crate) fn ensure_writable_existing_entry(
        &self,
        segments: &[&str],
        reported_path: &str,
        action: &str,
    ) -> Result<(), ZeexError> {
        self.ensure_writable_target(segments, reported_path, action)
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

    #[must_use]
    pub fn probe_regular_file_presence(&self, relative_path: &str) -> SourcePresence {
        if self.root_dir.symlink_metadata(".").is_err() {
            return SourcePresence::Inaccessible;
        }
        let Ok(segments) = parse_non_root_segments(relative_path) else {
            return SourcePresence::Inaccessible;
        };
        let Ok(mut current_dir) = clone_dir(&self.root_dir, relative_path) else {
            return SourcePresence::Inaccessible;
        };
        let count = segments.len();
        for (index, segment) in segments.iter().enumerate() {
            let is_last = index + 1 == count;
            match current_dir.symlink_metadata(segment) {
                Ok(meta) => {
                    if is_symlink_or_reparse_point(&meta) {
                        return SourcePresence::Inaccessible;
                    }
                    if is_last {
                        return if meta.is_file() {
                            SourcePresence::Present
                        } else {
                            SourcePresence::DefinitelyMissing
                        };
                    }
                    if !meta.is_dir() {
                        return if self.root_dir.symlink_metadata(".").is_ok() {
                            SourcePresence::DefinitelyMissing
                        } else {
                            SourcePresence::Inaccessible
                        };
                    }
                    match current_dir.open_dir(segment) {
                        Ok(next_dir) => current_dir = next_dir,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {
                            return if self.root_dir.symlink_metadata(".").is_ok() {
                                SourcePresence::DefinitelyMissing
                            } else {
                                SourcePresence::Inaccessible
                            };
                        }
                        Err(_) => return SourcePresence::Inaccessible,
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return if self.root_dir.symlink_metadata(".").is_ok() {
                        SourcePresence::DefinitelyMissing
                    } else {
                        SourcePresence::Inaccessible
                    };
                }
                Err(_) => return SourcePresence::Inaccessible,
            }
        }
        SourcePresence::Inaccessible
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourcePresence {
    Present,
    DefinitelyMissing,
    Inaccessible,
}
