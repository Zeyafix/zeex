use std::io;
use std::path::Path;

use cap_std::ambient_authority;
use cap_std::fs::{Dir, File as CapFile, Metadata as CapMetadata};

use crate::contracts::ZeexError;
use crate::fs::error::map_io_error;

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

#[cfg(windows)]
pub(crate) fn is_symlink_or_reparse_point(metadata: &CapMetadata) -> bool {
    use cap_std::fs::MetadataExt;
    metadata.file_type().is_symlink()
        || (metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
pub(crate) fn is_symlink_or_reparse_point(metadata: &CapMetadata) -> bool {
    metadata.file_type().is_symlink()
}

pub(crate) fn open_root_dir(canonical_root: &Path, reported_path: &str) -> Result<Dir, ZeexError> {
    let dir = Dir::open_ambient_dir(canonical_root, ambient_authority())
        .map_err(|error| map_io_error(reported_path, &error))?;
    let meta = dir
        .dir_metadata()
        .map_err(|error| map_io_error(reported_path, &error))?;
    if !meta.is_dir() || is_symlink_or_reparse_point(&meta) {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("storage root must be a regular directory"),
        });
    }
    Ok(dir)
}

pub(crate) fn clone_dir(dir: &Dir, reported_path: &str) -> Result<Dir, ZeexError> {
    dir.try_clone()
        .map_err(|error| map_io_error(reported_path, &error))
}

pub(crate) fn open_regular_subdir(
    parent: &Dir,
    segment: &str,
    reported_path: &str,
    not_dir_reason: &str,
) -> Result<Dir, ZeexError> {
    let meta = parent
        .symlink_metadata(segment)
        .map_err(|error| map_io_error(reported_path, &error))?;
    if is_symlink_or_reparse_point(&meta) {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("path escapes storage root through symlink or mount"),
        });
    }
    if !meta.is_dir() {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: not_dir_reason.to_owned(),
        });
    }

    let child = parent
        .open_dir(segment)
        .map_err(|error| map_io_error(reported_path, &error))?;
    let child_meta = child
        .dir_metadata()
        .map_err(|error| map_io_error(reported_path, &error))?;
    if is_symlink_or_reparse_point(&child_meta) {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("path escapes storage root through symlink or mount"),
        });
    }
    if !child_meta.is_dir() {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: not_dir_reason.to_owned(),
        });
    }
    Ok(child)
}

pub(crate) fn open_confined_dir(
    root: &Dir,
    segments: &[&str],
    reported_path: &str,
    not_dir_reason: &str,
) -> Result<Dir, ZeexError> {
    let mut current = clone_dir(root, reported_path)?;
    for segment in segments {
        current = open_regular_subdir(&current, segment, reported_path, not_dir_reason)?;
    }
    Ok(current)
}

pub(crate) fn open_confined_dir_owned(
    root: &Dir,
    segments: &[String],
    reported_path: &str,
    not_dir_reason: &str,
) -> Result<Dir, ZeexError> {
    let mut current = clone_dir(root, reported_path)?;
    for segment in segments {
        current = open_regular_subdir(&current, segment, reported_path, not_dir_reason)?;
    }
    Ok(current)
}

pub(crate) fn open_parent_for_segments(
    root: &Dir,
    segments: &[&str],
    reported_path: &str,
) -> Result<(Dir, String), ZeexError> {
    let (leaf, parent_segments) = segments
        .split_last()
        .ok_or_else(|| ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("operation is not allowed on storage root itself"),
        })?;
    let parent_dir = open_confined_dir(
        root,
        parent_segments,
        reported_path,
        "parent path is not a directory",
    )?;
    Ok((parent_dir, (*leaf).to_owned()))
}

pub(crate) fn open_regular_file_read_with_metadata(
    parent: &Dir,
    leaf: &str,
    reported_path: &str,
) -> Result<(CapFile, CapMetadata), ZeexError> {
    let meta = parent
        .symlink_metadata(leaf)
        .map_err(|error| map_io_error(reported_path, &error))?;
    if is_symlink_or_reparse_point(&meta) {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("path escapes storage root through symlink or mount"),
        });
    }
    if meta.is_dir() {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("target path is a directory, not a regular file"),
        });
    }
    if !meta.is_file() {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("target path is not a regular file"),
        });
    }

    let file = parent
        .open(leaf)
        .map_err(|error| map_io_error(reported_path, &error))?;
    let opened_meta = file
        .metadata()
        .map_err(|error| map_io_error(reported_path, &error))?;
    if is_symlink_or_reparse_point(&opened_meta) {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("path escapes storage root through symlink or mount"),
        });
    }
    if !opened_meta.is_file() {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("target path is not a regular file"),
        });
    }
    Ok((file, opened_meta))
}

pub(crate) fn open_regular_file_read(
    parent: &Dir,
    leaf: &str,
    reported_path: &str,
) -> Result<CapFile, ZeexError> {
    open_regular_file_read_with_metadata(parent, leaf, reported_path).map(|(file, _)| file)
}

pub(crate) fn inspect_regular_subdir(
    parent: &Dir,
    segment: &str,
    reported_path: &str,
    invalid_reason: &str,
) -> Result<Option<Dir>, ZeexError> {
    match parent.symlink_metadata(segment) {
        Ok(meta) => {
            if is_symlink_or_reparse_point(&meta) || !meta.is_dir() {
                return Err(ZeexError::InvalidPath {
                    path: reported_path.to_owned(),
                    reason: invalid_reason.to_owned(),
                });
            }
            open_regular_subdir(parent, segment, reported_path, invalid_reason).map(Some)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(map_io_error(reported_path, &error)),
    }
}

pub(crate) fn ensure_regular_subdir(
    parent: &Dir,
    segment: &str,
    reported_path: &str,
    invalid_reason: &str,
) -> Result<Dir, ZeexError> {
    match parent.symlink_metadata(segment) {
        Ok(meta) => {
            if is_symlink_or_reparse_point(&meta) || !meta.is_dir() {
                return Err(ZeexError::InvalidPath {
                    path: reported_path.to_owned(),
                    reason: invalid_reason.to_owned(),
                });
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => match parent.create_dir(segment) {
            Ok(()) => {
                sync_dir_handle(parent);
            }
            Err(create_error) if create_error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(create_error) => return Err(map_io_error(reported_path, &create_error)),
        },
        Err(error) => return Err(map_io_error(reported_path, &error)),
    }

    open_regular_subdir(parent, segment, reported_path, invalid_reason)
}

#[cfg(unix)]
pub(crate) fn are_same_entry_in_dir(
    dir: &Dir,
    left_name: &str,
    right_name: &str,
) -> Result<bool, io::Error> {
    use cap_std::fs::MetadataExt;

    if left_name == right_name {
        return Ok(dir.symlink_metadata(left_name).is_ok());
    }
    let left_meta = dir.symlink_metadata(left_name)?;
    let right_meta = match dir.symlink_metadata(right_name) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(left_meta.dev() == right_meta.dev() && left_meta.ino() == right_meta.ino())
}

#[cfg(not(unix))]
pub(crate) fn are_same_entry_in_dir(
    dir: &Dir,
    left_name: &str,
    right_name: &str,
) -> Result<bool, io::Error> {
    if left_name == right_name {
        return Ok(dir.symlink_metadata(left_name).is_ok());
    }
    if left_name.to_lowercase() != right_name.to_lowercase() {
        return Ok(false);
    }
    let _ = dir.symlink_metadata(left_name)?;
    match dir.symlink_metadata(right_name) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    }

    let mut found_exact_left = false;
    let mut found_exact_right = false;
    for entry_result in dir.entries()? {
        let entry = entry_result?;
        let name = entry.file_name();
        if name == left_name {
            found_exact_left = true;
        } else if name == right_name {
            found_exact_right = true;
        }
    }
    Ok(found_exact_left != found_exact_right)
}

pub(crate) fn is_case_only_same_entry(
    from_segments: &[&str],
    to_segments: &[&str],
    parent_dir: &Dir,
) -> bool {
    let Some((from_leaf, from_parents)) = from_segments.split_last() else {
        return false;
    };
    let Some((to_leaf, to_parents)) = to_segments.split_last() else {
        return false;
    };
    if from_parents != to_parents {
        return false;
    }
    if from_leaf == to_leaf || from_leaf.to_lowercase() != to_leaf.to_lowercase() {
        return false;
    }
    are_same_entry_in_dir(parent_dir, from_leaf, to_leaf).unwrap_or(false)
}

pub(crate) fn is_segment_path_same_or_descendant(
    root: &Dir,
    ancestor_segments: &[&str],
    candidate_segments: &[&str],
    reported_path: &str,
) -> Result<bool, ZeexError> {
    if ancestor_segments.is_empty() {
        return Ok(true);
    }
    if candidate_segments.len() < ancestor_segments.len() {
        return Ok(false);
    }

    let mut current = clone_dir(root, reported_path)?;
    for (index, ancestor_segment) in ancestor_segments.iter().enumerate() {
        let Some(candidate_segment) = candidate_segments.get(index) else {
            return Ok(false);
        };
        let same_segment = if ancestor_segment == candidate_segment {
            true
        } else {
            are_same_entry_in_dir(&current, ancestor_segment, candidate_segment).unwrap_or(false)
        };
        if !same_segment {
            return Ok(false);
        }
        if index + 1 < ancestor_segments.len() {
            current = open_regular_subdir(
                &current,
                ancestor_segment,
                reported_path,
                "parent path is not a directory",
            )?;
        }
    }
    Ok(true)
}

enum RemoveWorkItem {
    EnterDir {
        parent_segments: Vec<String>,
        dir_name: String,
    },
    RemoveEmptyDir {
        parent_segments: Vec<String>,
        dir_name: String,
    },
}

pub(crate) fn remove_confined_dir_tree(
    base_dir: &Dir,
    dir_name: &str,
    reported_path: &str,
) -> Result<(), ZeexError> {
    let meta = match base_dir.symlink_metadata(dir_name) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(map_io_error(reported_path, &error)),
    };
    if is_symlink_or_reparse_point(&meta) {
        return remove_symlink_entry(base_dir, dir_name, reported_path);
    }
    if !meta.is_dir() {
        return base_dir
            .remove_file(dir_name)
            .map_err(|error| map_io_error(reported_path, &error));
    }

    let mut stack = vec![RemoveWorkItem::EnterDir {
        parent_segments: Vec::new(),
        dir_name: dir_name.to_owned(),
    }];

    while let Some(item) = stack.pop() {
        match item {
            RemoveWorkItem::EnterDir {
                parent_segments,
                dir_name: current_name,
            } => {
                let parent_dir = open_confined_dir_owned(
                    base_dir,
                    &parent_segments,
                    reported_path,
                    "parent path is not a directory",
                )?;
                let current_dir = open_regular_subdir(
                    &parent_dir,
                    &current_name,
                    reported_path,
                    "target path is not a directory",
                )?;

                let mut child_parent_segments = parent_segments.clone();
                child_parent_segments.push(current_name.clone());

                stack.push(RemoveWorkItem::RemoveEmptyDir {
                    parent_segments,
                    dir_name: current_name,
                });

                let entries = current_dir
                    .entries()
                    .map_err(|error| map_io_error(reported_path, &error))?;
                for entry_result in entries {
                    let entry =
                        entry_result.map_err(|error| map_io_error(reported_path, &error))?;
                    let child_name =
                        entry
                            .file_name()
                            .into_string()
                            .map_err(|_| ZeexError::InvalidPath {
                                path: reported_path.to_owned(),
                                reason: String::from(
                                    "directory contains an entry with a non-UTF-8 name",
                                ),
                            })?;
                    let child_meta = current_dir
                        .symlink_metadata(&child_name)
                        .map_err(|error| map_io_error(reported_path, &error))?;
                    if is_symlink_or_reparse_point(&child_meta) {
                        remove_symlink_entry(&current_dir, &child_name, reported_path)?;
                    } else if child_meta.is_dir() {
                        stack.push(RemoveWorkItem::EnterDir {
                            parent_segments: child_parent_segments.clone(),
                            dir_name: child_name,
                        });
                    } else {
                        current_dir
                            .remove_file(&child_name)
                            .map_err(|error| map_io_error(reported_path, &error))?;
                    }
                }
            }
            RemoveWorkItem::RemoveEmptyDir {
                parent_segments,
                dir_name: current_name,
            } => {
                let parent_dir = open_confined_dir_owned(
                    base_dir,
                    &parent_segments,
                    reported_path,
                    "parent path is not a directory",
                )?;
                parent_dir
                    .remove_dir(&current_name)
                    .map_err(|error| map_io_error(reported_path, &error))?;
            }
        }
    }

    Ok(())
}

fn remove_symlink_entry(parent: &Dir, name: &str, reported_path: &str) -> Result<(), ZeexError> {
    if let Err(file_error) = parent.remove_file(name)
        && parent.remove_dir(name).is_err()
    {
        return Err(map_io_error(reported_path, &file_error));
    }
    Ok(())
}

pub(crate) fn remove_entry_in_dir(
    parent: &Dir,
    leaf: &str,
    reported_path: &str,
) -> Result<(), ZeexError> {
    let meta = match parent.symlink_metadata(leaf) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(map_io_error(reported_path, &error)),
    };

    if is_symlink_or_reparse_point(&meta) {
        return remove_symlink_entry(parent, leaf, reported_path);
    }
    if meta.is_dir() {
        return remove_confined_dir_tree(parent, leaf, reported_path);
    }
    parent
        .remove_file(leaf)
        .map_err(|error| map_io_error(reported_path, &error))
}

fn ensure_confined_dir_tree_has_no_links(
    base_dir: &Dir,
    dir_name: &str,
    reported_path: &str,
) -> Result<(), ZeexError> {
    let mut stack = vec![vec![dir_name.to_owned()]];

    while let Some(segments) = stack.pop() {
        let current_dir = open_confined_dir_owned(
            base_dir,
            &segments,
            reported_path,
            "target path is not a directory",
        )?;
        let entries = current_dir
            .entries()
            .map_err(|error| map_io_error(reported_path, &error))?;
        for entry_result in entries {
            let entry = entry_result.map_err(|error| map_io_error(reported_path, &error))?;
            let child_name =
                entry
                    .file_name()
                    .into_string()
                    .map_err(|_| ZeexError::InvalidPath {
                        path: reported_path.to_owned(),
                        reason: String::from("directory contains an entry with a non-UTF-8 name"),
                    })?;
            let child_meta = current_dir
                .symlink_metadata(&child_name)
                .map_err(|error| map_io_error(reported_path, &error))?;
            if is_symlink_or_reparse_point(&child_meta) {
                return Err(ZeexError::InvalidPath {
                    path: reported_path.to_owned(),
                    reason: String::from("path escapes storage root through symlink or mount"),
                });
            }
            if child_meta.is_dir() {
                let mut child_segments = segments.clone();
                child_segments.push(child_name);
                stack.push(child_segments);
            }
        }
    }

    Ok(())
}

pub(crate) fn remove_regular_entry_in_dir(
    parent: &Dir,
    leaf: &str,
    reported_path: &str,
) -> Result<(), ZeexError> {
    let meta = match parent.symlink_metadata(leaf) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(map_io_error(reported_path, &error)),
    };

    if is_symlink_or_reparse_point(&meta) {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("path escapes storage root through symlink or mount"),
        });
    }
    if meta.is_dir() {
        ensure_confined_dir_tree_has_no_links(parent, leaf, reported_path)?;
        return remove_confined_regular_dir_tree(parent, leaf, reported_path);
    }
    parent
        .remove_file(leaf)
        .map_err(|error| map_io_error(reported_path, &error))
}

fn remove_confined_regular_dir_tree(
    base_dir: &Dir,
    dir_name: &str,
    reported_path: &str,
) -> Result<(), ZeexError> {
    let mut stack = vec![RemoveWorkItem::EnterDir {
        parent_segments: Vec::new(),
        dir_name: dir_name.to_owned(),
    }];

    while let Some(item) = stack.pop() {
        match item {
            RemoveWorkItem::EnterDir {
                parent_segments,
                dir_name: current_name,
            } => {
                let parent_dir = open_confined_dir_owned(
                    base_dir,
                    &parent_segments,
                    reported_path,
                    "parent path is not a directory",
                )?;
                let current_dir = open_regular_subdir(
                    &parent_dir,
                    &current_name,
                    reported_path,
                    "target path is not a directory",
                )?;

                let mut child_parent_segments = parent_segments.clone();
                child_parent_segments.push(current_name.clone());

                stack.push(RemoveWorkItem::RemoveEmptyDir {
                    parent_segments,
                    dir_name: current_name,
                });

                let entries = current_dir
                    .entries()
                    .map_err(|error| map_io_error(reported_path, &error))?;
                for entry_result in entries {
                    let entry =
                        entry_result.map_err(|error| map_io_error(reported_path, &error))?;
                    let child_name =
                        entry
                            .file_name()
                            .into_string()
                            .map_err(|_| ZeexError::InvalidPath {
                                path: reported_path.to_owned(),
                                reason: String::from(
                                    "directory contains an entry with a non-UTF-8 name",
                                ),
                            })?;
                    let child_meta = current_dir
                        .symlink_metadata(&child_name)
                        .map_err(|error| map_io_error(reported_path, &error))?;
                    if is_symlink_or_reparse_point(&child_meta) {
                        return Err(ZeexError::InvalidPath {
                            path: reported_path.to_owned(),
                            reason: String::from(
                                "path escapes storage root through symlink or mount",
                            ),
                        });
                    }
                    if child_meta.is_dir() {
                        stack.push(RemoveWorkItem::EnterDir {
                            parent_segments: child_parent_segments.clone(),
                            dir_name: child_name,
                        });
                    } else {
                        current_dir
                            .remove_file(&child_name)
                            .map_err(|error| map_io_error(reported_path, &error))?;
                    }
                }
            }
            RemoveWorkItem::RemoveEmptyDir {
                parent_segments,
                dir_name: current_name,
            } => {
                let parent_dir = open_confined_dir_owned(
                    base_dir,
                    &parent_segments,
                    reported_path,
                    "parent path is not a directory",
                )?;
                parent_dir
                    .remove_dir(&current_name)
                    .map_err(|error| map_io_error(reported_path, &error))?;
            }
        }
    }

    Ok(())
}

#[cfg(unix)]
pub(crate) fn sync_dir_handle(dir: &Dir) {
    if let Ok(cloned) = dir.try_clone() {
        let std_file = cloned.into_std_file();
        let _ = std_file.sync_all();
    }
}

#[cfg(not(unix))]
pub(crate) fn sync_dir_handle(_dir: &Dir) {}
