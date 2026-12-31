use std::io;

use cap_std::fs::{Dir, Metadata as CapMetadata};

use super::storage::{
    TRASH_ITEMS_SUBDIR, TRASH_META_SUBDIR, TrashDirectories, TrashLockGuard,
    read_trash_metadata_file,
};
use crate::contracts::ZeexError;
use crate::fs::INTERNAL_TRASH_DIR_NAME;
use crate::fs::confined::{
    clone_dir, is_symlink_or_reparse_point, open_regular_subdir, remove_regular_entry_in_dir,
    sync_dir_handle,
};
use crate::fs::error::map_io_error;
use crate::fs::path::{StorageRoot, parse_non_root_segments};
use crate::trash::types::{TrashItemId, TrashItemMetadata};

pub(super) const TRASH_EMPTY_ITEMS_SYNC_PATH: &str = ".zeex-trash/items";
pub(super) const TRASH_EMPTY_META_SYNC_PATH: &str = ".zeex-trash/meta";

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EmptyTrashReport {
    pub removed_count: u64,
    pub invalidated_paths: Vec<String>,
}

pub(super) enum TrashPayloadStatus {
    Committed(CapMetadata),
    OrphanRemoved,
}

fn try_open_existing_regular_parent_dir(
    root_dir: &Dir,
    parent_segments: &[&str],
    reported_path: &str,
) -> Result<Option<Dir>, ZeexError> {
    let mut current_dir = clone_dir(root_dir, reported_path)?;
    for segment in parent_segments {
        match current_dir.symlink_metadata(segment) {
            Ok(meta) => {
                if is_symlink_or_reparse_point(&meta) {
                    return Err(ZeexError::InvalidPath {
                        path: reported_path.to_owned(),
                        reason: String::from("path escapes storage root through symlink or mount"),
                    });
                }
                if !meta.is_dir() {
                    return Ok(None);
                }
                current_dir = open_regular_subdir(
                    &current_dir,
                    segment,
                    reported_path,
                    "parent path component is not a directory",
                )?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(map_io_error(reported_path, &error)),
        }
    }
    Ok(Some(current_dir))
}

impl StorageRoot {
    fn enforce_pre_reconcile_durability_barrier(
        &self,
        dirs: &TrashDirectories,
        metadata: &TrashItemMetadata,
    ) -> Result<(), ZeexError> {
        sync_dir_handle(&dirs.items_dir, metadata.id.as_str())?;
        if let Ok(segments) = parse_non_root_segments(&metadata.original_relative_path)
            && let Some((_, parent_segments)) = segments.split_last()
            && let Some(parent_dir) = try_open_existing_regular_parent_dir(
                self.root_dir(),
                parent_segments,
                &metadata.original_relative_path,
            )?
        {
            sync_dir_handle(&parent_dir, &metadata.original_relative_path)?;
        }
        Ok(())
    }

    pub(super) fn inspect_or_reconcile_trash_payload_locked(
        &self,
        _lock: &TrashLockGuard<'_>,
        dirs: &TrashDirectories,
        metadata: &TrashItemMetadata,
        meta_file_name: &str,
        payload_reported_path: &str,
        propagate_orphan_remove_error: bool,
    ) -> Result<TrashPayloadStatus, ZeexError> {
        let item_id = metadata.id.as_str();
        match dirs.items_dir.symlink_metadata(item_id) {
            Ok(payload_meta) => {
                if is_symlink_or_reparse_point(&payload_meta) {
                    return Err(ZeexError::InvalidPath {
                        path: payload_reported_path.to_owned(),
                        reason: String::from(
                            "internal trash path escapes storage root through symlink or mount",
                        ),
                    });
                }
                Ok(TrashPayloadStatus::Committed(payload_meta))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.enforce_pre_reconcile_durability_barrier(dirs, metadata)?;
                let remove_result =
                    remove_regular_entry_in_dir(&dirs.meta_dir, meta_file_name, item_id);
                if propagate_orphan_remove_error {
                    remove_result?;
                    sync_dir_handle(&dirs.meta_dir, item_id)?;
                } else if remove_result.is_ok() {
                    let _ = sync_dir_handle(&dirs.meta_dir, item_id);
                }
                Ok(TrashPayloadStatus::OrphanRemoved)
            }
            Err(error) => Err(map_io_error(item_id, &error)),
        }
    }

    pub fn get_trash_item(&self, item_id: &TrashItemId) -> Result<TrashItemMetadata, ZeexError> {
        TrashItemId::validate_str(item_id.as_str())?;
        if self.existing_trash_directories()?.is_none() {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        }
        let lock = self.acquire_trash_lock()?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        };
        let meta_file_name = TrashDirectories::meta_file_name(item_id);
        let metadata = read_trash_metadata_file(&dirs.meta_dir, &meta_file_name, item_id.as_str())?;
        match self.inspect_or_reconcile_trash_payload_locked(
            &lock,
            &dirs,
            &metadata,
            &meta_file_name,
            item_id.as_str(),
            false,
        )? {
            TrashPayloadStatus::Committed(_) => Ok(metadata),
            TrashPayloadStatus::OrphanRemoved => Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            }),
        }
    }

    fn collect_committed_trash_items_locked(
        &self,
        lock: &TrashLockGuard<'_>,
        dirs: &TrashDirectories,
    ) -> Result<Vec<TrashItemMetadata>, ZeexError> {
        let mut candidate_meta_files: Vec<(String, String)> = Vec::new();
        {
            let meta_entries = dirs
                .meta_dir
                .entries()
                .map_err(|error| map_io_error(INTERNAL_TRASH_DIR_NAME, &error))?;

            for entry_result in meta_entries {
                let entry =
                    entry_result.map_err(|error| map_io_error(INTERNAL_TRASH_DIR_NAME, &error))?;
                let file_name =
                    entry
                        .file_name()
                        .into_string()
                        .map_err(|_| ZeexError::InvalidPath {
                            path: INTERNAL_TRASH_DIR_NAME.to_owned(),
                            reason: String::from(
                                "trash metadata directory contains a non-UTF-8 file name",
                            ),
                        })?;
                let entry_meta = match dirs.meta_dir.symlink_metadata(&file_name) {
                    Ok(meta) => meta,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(map_io_error(INTERNAL_TRASH_DIR_NAME, &error)),
                };
                if is_symlink_or_reparse_point(&entry_meta) {
                    return Err(ZeexError::InvalidPath {
                        path: format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_META_SUBDIR}/{file_name}"),
                        reason: String::from(
                            "internal trash path escapes storage root through symlink or mount",
                        ),
                    });
                }
                if !entry_meta.is_file() {
                    continue;
                }
                let Some(expected_id) = file_name.strip_suffix(".json") else {
                    continue;
                };
                TrashItemId::validate_str(expected_id)?;
                let owned_id = expected_id.to_owned();
                candidate_meta_files.push((file_name, owned_id));
            }
        }

        let mut items = Vec::with_capacity(candidate_meta_files.len());
        for (file_name, expected_id) in candidate_meta_files {
            let metadata = match read_trash_metadata_file(&dirs.meta_dir, &file_name, &expected_id)
            {
                Ok(metadata) => metadata,
                Err(ZeexError::NotFound { .. }) => continue,
                Err(error) => return Err(error),
            };
            let payload_reported =
                format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_ITEMS_SUBDIR}/{expected_id}");
            if let TrashPayloadStatus::Committed(_) = self
                .inspect_or_reconcile_trash_payload_locked(
                    lock,
                    dirs,
                    &metadata,
                    &file_name,
                    &payload_reported,
                    false,
                )?
            {
                items.push(metadata);
            }
        }

        Ok(items)
    }

    fn list_trash_locked(
        &self,
        lock: &TrashLockGuard<'_>,
        dirs: &TrashDirectories,
    ) -> Result<Vec<TrashItemMetadata>, ZeexError> {
        let mut items = self.collect_committed_trash_items_locked(lock, dirs)?;

        items.sort_by(|left, right| {
            right
                .deleted_unix_secs
                .cmp(&left.deleted_unix_secs)
                .then_with(|| right.id.as_str().cmp(left.id.as_str()))
        });

        Ok(items)
    }

    pub fn list_trash(&self) -> Result<Vec<TrashItemMetadata>, ZeexError> {
        if self.existing_trash_directories()?.is_none() {
            return Ok(Vec::new());
        }
        let lock = self.acquire_trash_lock()?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Ok(Vec::new());
        };
        self.list_trash_locked(&lock, &dirs)
    }

    pub fn delete_trash_item_permanently(&self, item_id: &TrashItemId) -> Result<(), ZeexError> {
        TrashItemId::validate_str(item_id.as_str())?;
        if self.existing_trash_directories()?.is_none() {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        }
        let lock = self.acquire_trash_lock()?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        };

        let meta_file_name = TrashDirectories::meta_file_name(item_id);
        let metadata = read_trash_metadata_file(&dirs.meta_dir, &meta_file_name, item_id.as_str())?;

        match self.inspect_or_reconcile_trash_payload_locked(
            &lock,
            &dirs,
            &metadata,
            &meta_file_name,
            item_id.as_str(),
            true,
        )? {
            TrashPayloadStatus::Committed(_) => {
                remove_regular_entry_in_dir(&dirs.items_dir, item_id.as_str(), item_id.as_str())?;
                sync_dir_handle(&dirs.items_dir, item_id.as_str())?;
                remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, item_id.as_str())?;
                sync_dir_handle(&dirs.meta_dir, item_id.as_str())?;
                Ok(())
            }
            TrashPayloadStatus::OrphanRemoved => Ok(()),
        }
    }

    pub fn empty_trash(&self) -> Result<u64, ZeexError> {
        self.empty_trash_with_report()
            .map(|report| report.removed_count)
    }

    pub fn empty_trash_with_report(&self) -> Result<EmptyTrashReport, ZeexError> {
        if self.existing_trash_directories()?.is_none() {
            return Ok(EmptyTrashReport::default());
        }
        let lock = self.acquire_trash_lock()?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Ok(EmptyTrashReport::default());
        };

        let items = self.collect_committed_trash_items_locked(&lock, &dirs)?;
        let mut removed_items = Vec::with_capacity(items.len());
        for item in items {
            remove_regular_entry_in_dir(&dirs.items_dir, item.id.as_str(), item.id.as_str())?;
            removed_items.push(item);
        }
        if !removed_items.is_empty() {
            sync_dir_handle(&dirs.items_dir, TRASH_EMPTY_ITEMS_SYNC_PATH)?;
        }

        let mut removed_count: u64 = 0;
        let mut invalidated_paths = Vec::with_capacity(removed_items.len());
        for item in removed_items {
            let meta_file_name = TrashDirectories::meta_file_name(&item.id);
            remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, item.id.as_str())?;
            removed_count = removed_count.saturating_add(1);
            invalidated_paths.push(item.original_relative_path);
        }
        if removed_count > 0 {
            sync_dir_handle(&dirs.meta_dir, TRASH_EMPTY_META_SYNC_PATH)?;
        }

        let mut remaining_payload_names = Vec::new();
        {
            let remaining_payloads = dirs
                .items_dir
                .entries()
                .map_err(|error| map_io_error(INTERNAL_TRASH_DIR_NAME, &error))?;
            for entry_result in remaining_payloads {
                let entry =
                    entry_result.map_err(|error| map_io_error(INTERNAL_TRASH_DIR_NAME, &error))?;
                let entry_name =
                    entry
                        .file_name()
                        .into_string()
                        .map_err(|_| ZeexError::InvalidPath {
                            path: INTERNAL_TRASH_DIR_NAME.to_owned(),
                            reason: String::from(
                                "trash items directory contains a non-UTF-8 entry name",
                            ),
                        })?;
                remaining_payload_names.push(entry_name);
            }
        }

        let mut removed_extra_payloads = false;
        for entry_name in remaining_payload_names {
            let meta_file_name = format!("{entry_name}.json");
            let should_remove = match dirs.meta_dir.symlink_metadata(&meta_file_name) {
                Ok(_) => false,
                Err(error) if error.kind() == io::ErrorKind::NotFound => true,
                Err(error) => return Err(map_io_error(&entry_name, &error)),
            };
            if should_remove {
                remove_regular_entry_in_dir(&dirs.items_dir, &entry_name, INTERNAL_TRASH_DIR_NAME)?;
                removed_extra_payloads = true;
            }
        }
        if removed_extra_payloads {
            sync_dir_handle(&dirs.items_dir, INTERNAL_TRASH_DIR_NAME)?;
        }

        Ok(EmptyTrashReport {
            removed_count,
            invalidated_paths,
        })
    }
}
