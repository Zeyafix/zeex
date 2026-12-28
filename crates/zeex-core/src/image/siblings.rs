use std::cmp::Ordering;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contracts::{StorageEntryKind, ZeexError};
use crate::fs::error::map_io_error;
use crate::fs::metadata::{
    child_path, cmp_case_insensitive_then_exact, kind_from_cap_metadata, visible_name,
};
use crate::fs::path::{StorageRoot, parse_non_root_segments};
use crate::image::ImageFormat;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImageNavigationDirection {
    Previous,
    Next,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageSiblings {
    pub current_path: String,
    pub parent_directory: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_path: Option<String>,
    pub position: u32,
    pub total: u32,
}

fn is_supported_image_name(name: &str) -> bool {
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty() && ImageFormat::from_extension(extension).is_some()
}

struct SortedDirectoryImages {
    current_path: String,
    parent_directory: String,
    leaf_name: String,
    image_names: Vec<String>,
}

fn collect_sorted_image_names(
    root: &StorageRoot,
    relative_path: &str,
) -> Result<SortedDirectoryImages, ZeexError> {
    let segments = parse_non_root_segments(relative_path)?;
    let leaf_name = segments
        .last()
        .copied()
        .ok_or_else(|| ZeexError::InvalidPath {
            path: relative_path.to_owned(),
            reason: String::from("image path must not be root"),
        })?
        .to_owned();
    let parent_directory = segments
        .get(..segments.len().saturating_sub(1))
        .unwrap_or(&[])
        .join("/");
    let current_path = segments.join("/");

    let dir =
        root.open_confined_dir_for_relative(&parent_directory, "parent path is not a directory")?;
    let dir_entries = dir
        .entries()
        .map_err(|error| map_io_error(&parent_directory, &error))?;

    let mut image_names = Vec::new();
    for entry_result in dir_entries {
        let entry = match entry_result {
            Ok(entry) => entry,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(map_io_error(&parent_directory, &error)),
        };
        let Some(name) = visible_name(entry.file_name(), &parent_directory)? else {
            continue;
        };
        if !is_supported_image_name(&name) {
            continue;
        }
        let metadata = match dir.symlink_metadata(&name) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(map_io_error(&child_path(&parent_directory, &name), &error));
            }
        };
        if kind_from_cap_metadata(&metadata) == StorageEntryKind::File {
            image_names.push(name);
        }
    }

    image_names.sort_by(|left, right| cmp_case_insensitive_then_exact(left, right));

    Ok(SortedDirectoryImages {
        current_path,
        parent_directory,
        leaf_name,
        image_names,
    })
}

fn siblings_for_present_index(
    parent_directory: &str,
    image_names: &[String],
    index: usize,
) -> Option<ImageSiblings> {
    let leaf_name = image_names.get(index)?;
    let total = u32::try_from(image_names.len()).unwrap_or(u32::MAX);
    let position = u32::try_from(index.saturating_add(1)).unwrap_or(u32::MAX);
    let previous_path = index
        .checked_sub(1)
        .and_then(|idx| image_names.get(idx))
        .map(|name| child_path(parent_directory, name));
    let next_path = image_names
        .get(index.saturating_add(1))
        .map(|name| child_path(parent_directory, name));
    Some(ImageSiblings {
        current_path: child_path(parent_directory, leaf_name),
        parent_directory: parent_directory.to_owned(),
        previous_path,
        next_path,
        position,
        total,
    })
}

fn siblings_for_missing_leaf(
    parent_directory: &str,
    current_path: String,
    image_names: &[String],
    insert_idx: usize,
) -> ImageSiblings {
    let total = u32::try_from(image_names.len()).unwrap_or(u32::MAX);
    let previous_path = insert_idx
        .checked_sub(1)
        .and_then(|idx| image_names.get(idx))
        .map(|name| child_path(parent_directory, name));
    let next_path = image_names
        .get(insert_idx)
        .map(|name| child_path(parent_directory, name));
    ImageSiblings {
        current_path,
        parent_directory: parent_directory.to_owned(),
        previous_path,
        next_path,
        position: 0,
        total,
    }
}

pub fn resolve_image_siblings(
    root: &StorageRoot,
    relative_path: &str,
) -> Result<ImageSiblings, ZeexError> {
    let sorted = collect_sorted_image_names(root, relative_path)?;
    if let Some(index) = sorted
        .image_names
        .iter()
        .position(|name| name == &sorted.leaf_name)
        && let Some(siblings) =
            siblings_for_present_index(&sorted.parent_directory, &sorted.image_names, index)
    {
        return Ok(siblings);
    }
    let insert_idx = sorted.image_names.partition_point(|name| {
        cmp_case_insensitive_then_exact(name, &sorted.leaf_name) == Ordering::Less
    });
    Ok(siblings_for_missing_leaf(
        &sorted.parent_directory,
        sorted.current_path,
        &sorted.image_names,
        insert_idx,
    ))
}

pub fn step_image_siblings(
    root: &StorageRoot,
    current_path: &str,
    direction: ImageNavigationDirection,
) -> Result<(Option<String>, ImageSiblings), ZeexError> {
    step_image_siblings_by(root, current_path, direction, 1)
}

pub fn step_image_siblings_by(
    root: &StorageRoot,
    current_path: &str,
    direction: ImageNavigationDirection,
    steps: u32,
) -> Result<(Option<String>, ImageSiblings), ZeexError> {
    let sorted = collect_sorted_image_names(root, current_path)?;
    let count = usize::try_from(steps.max(1)).unwrap_or(usize::MAX);
    let len = sorted.image_names.len();

    if let Some(index) = sorted
        .image_names
        .iter()
        .position(|name| name == &sorted.leaf_name)
    {
        let target_index = match direction {
            ImageNavigationDirection::Previous => {
                if index == 0 {
                    None
                } else {
                    Some(index.saturating_sub(count))
                }
            }
            ImageNavigationDirection::Next => {
                if index.saturating_add(1) >= len {
                    None
                } else {
                    Some(index.saturating_add(count).min(len.saturating_sub(1)))
                }
            }
        };
        if let Some(target_idx) = target_index
            && let Some(target_siblings) = siblings_for_present_index(
                &sorted.parent_directory,
                &sorted.image_names,
                target_idx,
            )
        {
            let target_path = target_siblings.current_path.clone();
            return Ok((Some(target_path), target_siblings));
        }
        if let Some(current_siblings) =
            siblings_for_present_index(&sorted.parent_directory, &sorted.image_names, index)
        {
            return Ok((None, current_siblings));
        }
    }

    let insert_idx = sorted.image_names.partition_point(|name| {
        cmp_case_insensitive_then_exact(name, &sorted.leaf_name) == Ordering::Less
    });
    let target_index = match direction {
        ImageNavigationDirection::Previous => {
            if insert_idx == 0 {
                None
            } else {
                Some(insert_idx.saturating_sub(count))
            }
        }
        ImageNavigationDirection::Next => {
            if insert_idx >= len {
                None
            } else {
                Some(
                    insert_idx
                        .saturating_add(count.saturating_sub(1))
                        .min(len.saturating_sub(1)),
                )
            }
        }
    };
    if let Some(target_idx) = target_index
        && let Some(target_siblings) =
            siblings_for_present_index(&sorted.parent_directory, &sorted.image_names, target_idx)
    {
        let target_path = target_siblings.current_path.clone();
        return Ok((Some(target_path), target_siblings));
    }
    Ok((
        None,
        siblings_for_missing_leaf(
            &sorted.parent_directory,
            sorted.current_path,
            &sorted.image_names,
            insert_idx,
        ),
    ))
}
