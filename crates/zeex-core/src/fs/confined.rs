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

#[cfg(any(target_os = "android", target_os = "linux"))]
pub(crate) fn open_regular_file_read_fast(
    parent: &Dir,
    leaf: &str,
    reported_path: &str,
) -> Result<std::fs::File, ZeexError> {
    let fd = rustix::fs::openat(
        parent,
        leaf,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|errno| {
        if errno == rustix::io::Errno::LOOP {
            ZeexError::InvalidPath {
                path: reported_path.to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            }
        } else {
            map_io_error(reported_path, &io::Error::from(errno))
        }
    })?;
    let file = std::fs::File::from(fd);
    let meta = file
        .metadata()
        .map_err(|error| map_io_error(reported_path, &error))?;
    if !meta.is_file() {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("target path is not a regular file"),
        });
    }
    Ok(file)
}

#[cfg(not(any(target_os = "android", target_os = "linux")))]
pub(crate) fn open_regular_file_read_fast(
    parent: &Dir,
    leaf: &str,
    reported_path: &str,
) -> Result<std::fs::File, ZeexError> {
    open_regular_file_read_after_check(parent, leaf, reported_path).map(CapFile::into_std)
}

#[cfg(any(target_os = "android", target_os = "linux"))]
pub(crate) fn create_new_regular_file_fast(
    parent: &Dir,
    leaf: &str,
    reported_path: &str,
) -> Result<std::fs::File, io::Error> {
    let fd = rustix::fs::openat(
        parent,
        leaf,
        rustix::fs::OFlags::WRONLY
            | rustix::fs::OFlags::CREATE
            | rustix::fs::OFlags::EXCL
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::RUSR
            | rustix::fs::Mode::WUSR
            | rustix::fs::Mode::RGRP
            | rustix::fs::Mode::WGRP
            | rustix::fs::Mode::ROTH,
    )
    .map_err(io::Error::from)?;
    let _ = reported_path;
    Ok(std::fs::File::from(fd))
}

#[cfg(not(any(target_os = "android", target_os = "linux")))]
pub(crate) fn create_new_regular_file_fast(
    parent: &Dir,
    leaf: &str,
    _reported_path: &str,
) -> Result<std::fs::File, io::Error> {
    let mut options = cap_std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    parent.open_with(leaf, &options).map(CapFile::into_std)
}

pub(crate) fn open_regular_file_read_after_check(
    parent: &Dir,
    leaf: &str,
    reported_path: &str,
) -> Result<CapFile, ZeexError> {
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
    Ok(file)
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
            Ok(()) => {}
            Err(create_error) if create_error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(create_error) => return Err(map_io_error(reported_path, &create_error)),
        },
        Err(error) => return Err(map_io_error(reported_path, &error)),
    }

    let dir = open_regular_subdir(parent, segment, reported_path, invalid_reason)?;
    sync_dir_handle(parent, reported_path)?;
    Ok(dir)
}

pub(crate) fn sync_confined_ancestor_dirs(
    root: &Dir,
    segments: &[String],
    reported_path: &str,
) -> Result<(), ZeexError> {
    if segments.is_empty() {
        return Ok(());
    }
    let mut current = clone_dir(root, reported_path)?;
    let mut ancestor_path = String::new();
    for segment in segments {
        if !ancestor_path.is_empty() {
            ancestor_path.push('/');
        }
        ancestor_path.push_str(segment);
        let next = open_regular_subdir(
            &current,
            segment,
            &ancestor_path,
            "parent path component is not a directory",
        )?;
        sync_dir_handle(&current, &ancestor_path)?;
        current = next;
    }
    Ok(())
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

const MAX_OPEN_WALK_DIRS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LinkHandling {
    RemoveLink,
    RejectLink,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChildEntryKind {
    File,
    Dir,
    Link,
}

struct DirWalkFrame {
    name: String,
    dir: Option<Dir>,
    pending_subdirs: Vec<String>,
}

enum DirHandleRef<'a> {
    Borrowed(&'a Dir),
    Owned(Dir),
}

impl DirHandleRef<'_> {
    fn as_dir(&self) -> &Dir {
        match self {
            Self::Borrowed(dir) => dir,
            Self::Owned(dir) => dir,
        }
    }
}

#[cfg(unix)]
fn classify_dir_entry(
    parent_dir: &Dir,
    entry: &cap_std::fs::DirEntry,
    child_name: &str,
    reported_path: &str,
) -> Result<ChildEntryKind, ZeexError> {
    if let Ok(file_type) = entry.file_type() {
        if file_type.is_symlink() {
            return Ok(ChildEntryKind::Link);
        }
        if file_type.is_dir() {
            return Ok(ChildEntryKind::Dir);
        }
        if file_type.is_file() {
            return Ok(ChildEntryKind::File);
        }
    }
    let meta = parent_dir
        .symlink_metadata(child_name)
        .map_err(|error| map_io_error(reported_path, &error))?;
    if is_symlink_or_reparse_point(&meta) {
        Ok(ChildEntryKind::Link)
    } else if meta.is_dir() {
        Ok(ChildEntryKind::Dir)
    } else {
        Ok(ChildEntryKind::File)
    }
}

#[cfg(not(unix))]
fn classify_dir_entry(
    parent_dir: &Dir,
    _entry: &cap_std::fs::DirEntry,
    child_name: &str,
    reported_path: &str,
) -> Result<ChildEntryKind, ZeexError> {
    let meta = parent_dir
        .symlink_metadata(child_name)
        .map_err(|error| map_io_error(reported_path, &error))?;
    if is_symlink_or_reparse_point(&meta) {
        Ok(ChildEntryKind::Link)
    } else if meta.is_dir() {
        Ok(ChildEntryKind::Dir)
    } else {
        Ok(ChildEntryKind::File)
    }
}

fn borrow_or_open_top_dir<'a>(
    base_dir: &'a Dir,
    stack: &'a [DirWalkFrame],
    reported_path: &str,
) -> Result<DirHandleRef<'a>, ZeexError> {
    let Some(top) = stack.last() else {
        return Ok(DirHandleRef::Borrowed(base_dir));
    };
    if let Some(dir) = top.dir.as_ref() {
        return Ok(DirHandleRef::Borrowed(dir));
    }
    let mut anchor_idx: Option<usize> = None;
    for (idx, frame) in stack.iter().enumerate().rev() {
        if frame.dir.is_some() {
            anchor_idx = Some(idx);
            break;
        }
    }
    let (mut current, start_idx) = match anchor_idx {
        Some(idx) => {
            let anchor = stack
                .get(idx)
                .and_then(|frame| frame.dir.as_ref())
                .ok_or_else(|| ZeexError::Internal {
                    detail: String::from("missing ancestor directory handle"),
                })?;
            (clone_dir(anchor, reported_path)?, idx + 1)
        }
        None => (clone_dir(base_dir, reported_path)?, 0),
    };
    for frame in stack.iter().skip(start_idx) {
        current = open_regular_subdir(
            &current,
            &frame.name,
            reported_path,
            "parent path is not a directory",
        )?;
    }
    Ok(DirHandleRef::Owned(current))
}

fn scan_and_clear_dir_files(
    current_dir: &Dir,
    reported_path: &str,
    link_handling: LinkHandling,
) -> Result<Vec<String>, ZeexError> {
    let mut subdirs = Vec::new();
    let mut files = Vec::new();
    let mut links = Vec::new();
    let entries = current_dir
        .entries()
        .map_err(|error| map_io_error(reported_path, &error))?;
    for entry_result in entries {
        let entry = entry_result.map_err(|error| map_io_error(reported_path, &error))?;
        let child_name = entry
            .file_name()
            .into_string()
            .map_err(|_| ZeexError::InvalidPath {
                path: reported_path.to_owned(),
                reason: String::from("directory contains an entry with a non-UTF-8 name"),
            })?;
        match classify_dir_entry(current_dir, &entry, &child_name, reported_path)? {
            ChildEntryKind::Link => match link_handling {
                LinkHandling::RejectLink => {
                    return Err(ZeexError::InvalidPath {
                        path: reported_path.to_owned(),
                        reason: String::from("path escapes storage root through symlink or mount"),
                    });
                }
                LinkHandling::RemoveLink => links.push(child_name),
            },
            ChildEntryKind::Dir => subdirs.push(child_name),
            ChildEntryKind::File => files.push(child_name),
        }
    }
    for link_name in links {
        remove_symlink_entry(current_dir, &link_name, reported_path)?;
    }
    for file_name in files {
        #[cfg(test)]
        check_injected_remove_entry_fault(&file_name, reported_path)?;
        current_dir
            .remove_file(&file_name)
            .map_err(|error| map_io_error(reported_path, &error))?;
    }
    Ok(subdirs)
}

fn remove_dir_tree_confined(
    base_dir: &Dir,
    dir_name: &str,
    reported_path: &str,
    link_handling: LinkHandling,
) -> Result<(), ZeexError> {
    let root_dir = open_regular_subdir(
        base_dir,
        dir_name,
        reported_path,
        "target path is not a directory",
    )?;
    let root_subdirs = scan_and_clear_dir_files(&root_dir, reported_path, link_handling)?;
    if root_subdirs.is_empty() {
        drop(root_dir);
        #[cfg(test)]
        check_injected_remove_entry_fault(dir_name, reported_path)?;
        return base_dir
            .remove_dir(dir_name)
            .map_err(|error| map_io_error(reported_path, &error));
    }

    let mut stack = vec![DirWalkFrame {
        name: dir_name.to_owned(),
        dir: Some(root_dir),
        pending_subdirs: root_subdirs,
    }];

    while let Some(next_subdir) = stack.last_mut().and_then(|frame| {
        if frame.pending_subdirs.is_empty() {
            None
        } else {
            frame.pending_subdirs.pop()
        }
    }) {
        let opened = {
            let parent_ref = borrow_or_open_top_dir(base_dir, &stack, reported_path)?;
            let child_dir = open_regular_subdir(
                parent_ref.as_dir(),
                &next_subdir,
                reported_path,
                "target path is not a directory",
            )?;
            let child_subdirs = scan_and_clear_dir_files(&child_dir, reported_path, link_handling)?;
            if child_subdirs.is_empty() {
                drop(child_dir);
                #[cfg(test)]
                check_injected_remove_entry_fault(&next_subdir, reported_path)?;
                parent_ref
                    .as_dir()
                    .remove_dir(&next_subdir)
                    .map_err(|error| map_io_error(reported_path, &error))?;
                None
            } else {
                Some((child_dir, child_subdirs))
            }
        };
        if let Some((child_dir, child_subdirs)) = opened {
            let held_dir = if stack.len() < MAX_OPEN_WALK_DIRS {
                Some(child_dir)
            } else {
                drop(child_dir);
                None
            };
            stack.push(DirWalkFrame {
                name: next_subdir,
                dir: held_dir,
                pending_subdirs: child_subdirs,
            });
        }
        while stack
            .last()
            .is_some_and(|frame| frame.pending_subdirs.is_empty())
        {
            let Some(finished) = stack.pop() else {
                break;
            };
            drop(finished.dir);
            let parent_ref = borrow_or_open_top_dir(base_dir, &stack, reported_path)?;
            #[cfg(test)]
            check_injected_remove_entry_fault(&finished.name, reported_path)?;
            parent_ref
                .as_dir()
                .remove_dir(&finished.name)
                .map_err(|error| map_io_error(reported_path, &error))?;
        }
    }

    Ok(())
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
    remove_dir_tree_confined(base_dir, dir_name, reported_path, LinkHandling::RemoveLink)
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
        return remove_dir_tree_confined(parent, leaf, reported_path, LinkHandling::RejectLink);
    }
    parent
        .remove_file(leaf)
        .map_err(|error| map_io_error(reported_path, &error))
}

#[cfg(test)]
type EntryFaultHook = Box<dyn FnMut(&str) -> Option<io::Error>>;

#[cfg(test)]
thread_local! {
    static DIR_SYNC_FAULT_HOOK: std::cell::RefCell<Option<EntryFaultHook>> =
        std::cell::RefCell::new(None);
    static REMOVE_ENTRY_FAULT_HOOK: std::cell::RefCell<Option<EntryFaultHook>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
#[derive(Debug)]
pub(crate) struct ScopedDirSyncFaultGuard;

#[cfg(test)]
impl ScopedDirSyncFaultGuard {
    pub(crate) fn install<F>(predicate: F) -> Self
    where
        F: FnMut(&str) -> Option<io::Error> + 'static,
    {
        DIR_SYNC_FAULT_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(predicate));
        });
        Self
    }
}

#[cfg(test)]
impl Drop for ScopedDirSyncFaultGuard {
    fn drop(&mut self) {
        DIR_SYNC_FAULT_HOOK.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

#[cfg(test)]
#[derive(Debug)]
pub(crate) struct ScopedRemoveEntryFaultGuard;

#[cfg(test)]
impl ScopedRemoveEntryFaultGuard {
    pub(crate) fn install<F>(predicate: F) -> Self
    where
        F: FnMut(&str) -> Option<io::Error> + 'static,
    {
        REMOVE_ENTRY_FAULT_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(predicate));
        });
        Self
    }
}

#[cfg(test)]
impl Drop for ScopedRemoveEntryFaultGuard {
    fn drop(&mut self) {
        REMOVE_ENTRY_FAULT_HOOK.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

#[cfg(test)]
fn check_injected_remove_entry_fault(
    entry_name: &str,
    reported_path: &str,
) -> Result<(), ZeexError> {
    let injected = REMOVE_ENTRY_FAULT_HOOK.with(|slot| {
        let mut guard = slot.borrow_mut();
        guard.as_mut().and_then(|hook| hook(entry_name))
    });
    if let Some(error) = injected {
        return Err(map_io_error(reported_path, &error));
    }
    Ok(())
}

#[cfg(unix)]
fn sync_dir_handle_os(dir: &Dir, reported_path: &str) -> Result<(), ZeexError> {
    let syncable_dir = dir
        .open(".")
        .map_err(|error| map_io_error(reported_path, &error))?;
    syncable_dir
        .sync_all()
        .map_err(|error| map_io_error(reported_path, &error))
}

#[cfg(not(unix))]
fn sync_dir_handle_os(dir: &Dir, reported_path: &str) -> Result<(), ZeexError> {
    let _cloned = clone_dir(dir, reported_path)?;
    Ok(())
}

pub(crate) fn sync_dir_handle(dir: &Dir, reported_path: &str) -> Result<(), ZeexError> {
    #[cfg(test)]
    {
        let injected = DIR_SYNC_FAULT_HOOK.with(|slot| {
            let mut guard = slot.borrow_mut();
            guard.as_mut().and_then(|hook| hook(reported_path))
        });
        if let Some(error) = injected {
            return Err(map_io_error(reported_path, &error));
        }
    }
    sync_dir_handle_os(dir, reported_path)
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    type TestResult = Result<(), Box<dyn Error>>;
    static CONFINED_UNIT_SEQ: AtomicU64 = AtomicU64::new(0);

    struct ConfinedUnitTempDir {
        path: PathBuf,
    }

    impl ConfinedUnitTempDir {
        fn create(label: &str) -> Result<Self, Box<dyn Error>> {
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let repo_root = manifest_dir
                .parent()
                .and_then(Path::parent)
                .ok_or("failed to resolve workspace root")?;
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let seq = CONFINED_UNIT_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = repo_root.join("temp").join(format!(
                "zeex-confined-unit-{label}-{}-{nanos}-{seq}",
                process::id()
            ));
            fs::create_dir_all(&path)?;
            Ok(Self { path })
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for ConfinedUnitTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn sync_dir_handle_succeeds_on_valid_dir_and_propagates_sync_failures() -> TestResult {
        let temp = ConfinedUnitTempDir::create("sync-dir-handle")?;
        let dir = open_root_dir(temp.path(), "root")?;

        sync_dir_handle(&dir, "root")?;
        let sub_dir = ensure_regular_subdir(
            &dir,
            "nested",
            "nested",
            "nested path is not a regular directory",
        )?;
        sync_dir_handle(&sub_dir, "nested")?;

        let _fault = ScopedDirSyncFaultGuard::install(|reported_path| {
            if reported_path == "barrier" {
                Some(io::Error::other("simulated directory sync failure"))
            } else {
                None
            }
        });
        assert!(matches!(
            sync_dir_handle(&dir, "barrier"),
            Err(ZeexError::Internal { .. })
        ));
        sync_dir_handle(&dir, "other")?;
        Ok(())
    }

    #[test]
    fn ensure_regular_subdir_retries_parent_sync_barrier_when_directory_already_exists()
    -> TestResult {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;

        let temp = ConfinedUnitTempDir::create("ensure-subdir-retry-sync")?;
        let dir = open_root_dir(temp.path(), "root")?;

        let sync_attempts = Arc::new(AtomicUsize::new(0));
        let hook_attempts = Arc::clone(&sync_attempts);
        let fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
            if reported_path == "service" {
                hook_attempts.fetch_add(1, Ordering::SeqCst);
                Some(io::Error::other("simulated parent dir sync failure"))
            } else {
                None
            }
        });

        assert!(matches!(
            ensure_regular_subdir(&dir, "service", "service", "service is not a directory"),
            Err(ZeexError::Internal { .. })
        ));
        assert!(temp.path().join("service").is_dir());
        assert_eq!(sync_attempts.load(Ordering::SeqCst), 1);

        assert!(matches!(
            ensure_regular_subdir(&dir, "service", "service", "service is not a directory"),
            Err(ZeexError::Internal { .. })
        ));
        assert_eq!(sync_attempts.load(Ordering::SeqCst), 2);

        let reopened_root = open_root_dir(temp.path(), "root")?;
        assert!(matches!(
            ensure_regular_subdir(
                &reopened_root,
                "service",
                "service",
                "service is not a directory",
            ),
            Err(ZeexError::Internal { .. })
        ));
        assert_eq!(sync_attempts.load(Ordering::SeqCst), 3);

        drop(fault);
        let ensured = ensure_regular_subdir(
            &reopened_root,
            "service",
            "service",
            "service is not a directory",
        )?;
        sync_dir_handle(&ensured, "service")?;
        Ok(())
    }
}
