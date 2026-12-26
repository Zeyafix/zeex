use std::io;

use cap_std::fs::{Dir, Metadata as CapMetadata};

use super::reconcile::TrashPayloadStatus;
use super::storage::{TrashDirectories, TrashLockGuard, owned_segments, read_trash_metadata_file};
use crate::contracts::{ConflictPolicy, ConflictResolution, ZeexError};
use crate::fs::confined::{
    clone_dir, is_symlink_or_reparse_point, open_confined_dir, open_parent_for_segments,
    open_regular_subdir, sync_confined_ancestor_dirs, sync_dir_handle,
};
use crate::fs::error::map_io_error;
use crate::fs::metadata::kind_from_cap_metadata;
use crate::fs::operations::{ConfinedEntryTarget, ConfinedMoveError};
use crate::fs::path::{StorageRoot, ValidatedPath, parse_non_root_segments};
use crate::trash::types::{
    ConflictOperation, ConflictPrompt, RestoreOutcome, TrashItemId, TrashItemMetadata, TrashReason,
};

struct CreatedParentDir {
    parent_dir: Dir,
    name: String,
}

struct RestoreConflictContext<'a> {
    dirs: &'a TrashDirectories,
    meta_file_name: &'a str,
    payload_meta: &'a CapMetadata,
    target: &'a ValidatedPath,
    target_leaf: &'a str,
    existing_meta: &'a CapMetadata,
}

fn cleanup_created_parents(created_parents: &[CreatedParentDir]) {
    for created in created_parents.iter().rev() {
        let _ = created.parent_dir.remove_dir(&created.name);
    }
}

impl StorageRoot {
    fn ensure_single_restore_parent_dir(
        current_dir: &Dir,
        segment: &str,
        ancestor_path: &str,
        reported_target: &str,
    ) -> Result<(Dir, Option<CreatedParentDir>), ZeexError> {
        let created = match current_dir.symlink_metadata(segment) {
            Ok(meta) => {
                if is_symlink_or_reparse_point(&meta) {
                    return Err(ZeexError::InvalidPath {
                        path: reported_target.to_owned(),
                        reason: String::from("path escapes storage root through symlink or mount"),
                    });
                }
                if !meta.is_dir() {
                    return Err(ZeexError::InvalidPath {
                        path: reported_target.to_owned(),
                        reason: String::from("parent path component is not a directory"),
                    });
                }
                false
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match current_dir.create_dir(segment) {
                    Ok(()) => true,
                    Err(create_error) if create_error.kind() == io::ErrorKind::AlreadyExists => {
                        false
                    }
                    Err(create_error) => return Err(map_io_error(reported_target, &create_error)),
                }
            }
            Err(error) => return Err(map_io_error(reported_target, &error)),
        };

        let next_dir = match open_regular_subdir(
            current_dir,
            segment,
            reported_target,
            "parent path component is not a directory",
        ) {
            Ok(dir) => dir,
            Err(open_error) => {
                if created {
                    let _ = current_dir.remove_dir(segment);
                }
                return Err(open_error);
            }
        };
        if let Err(sync_error) = sync_dir_handle(current_dir, ancestor_path) {
            if created {
                let _ = current_dir.remove_dir(segment);
            }
            return Err(sync_error);
        }
        let created_entry = if created {
            let cleanup_parent = match clone_dir(current_dir, reported_target) {
                Ok(dir) => dir,
                Err(clone_error) => {
                    let _ = current_dir.remove_dir(segment);
                    return Err(clone_error);
                }
            };
            Some(CreatedParentDir {
                parent_dir: cleanup_parent,
                name: segment.to_owned(),
            })
        } else {
            None
        };
        Ok((next_dir, created_entry))
    }

    fn ensure_missing_parents_for_restore(
        &self,
        parent_segments: &[&str],
        reported_target: &str,
    ) -> Result<(Dir, Vec<CreatedParentDir>), ZeexError> {
        let mut current_dir = clone_dir(self.root_dir(), reported_target)?;
        let mut created_parents = Vec::new();
        let mut ancestor_path = String::new();

        for segment in parent_segments {
            if !ancestor_path.is_empty() {
                ancestor_path.push('/');
            }
            ancestor_path.push_str(segment);
            let (next_dir, created_entry) = match Self::ensure_single_restore_parent_dir(
                &current_dir,
                segment,
                &ancestor_path,
                reported_target,
            ) {
                Ok(result) => result,
                Err(error) => {
                    cleanup_created_parents(&created_parents);
                    return Err(error);
                }
            };
            if let Some(entry) = created_entry {
                created_parents.push(entry);
            }
            current_dir = next_dir;
        }

        Ok((current_dir, created_parents))
    }

    fn move_trash_payload_and_delete_meta(
        &self,
        dirs: &TrashDirectories,
        item_id: &TrashItemId,
        meta_file_name: &str,
        to_target: &ConfinedEntryTarget<'_>,
    ) -> Result<(), ZeexError> {
        if let Some((_, parent_segments)) = to_target.segments.split_last() {
            sync_confined_ancestor_dirs(self.root_dir(), parent_segments, to_target.reported_path)?;
        }
        let from_owned = TrashDirectories::item_segments(item_id);
        let from_target = ConfinedEntryTarget {
            parent_dir: &dirs.items_dir,
            leaf: item_id.as_str(),
            segments: &from_owned,
            reported_path: item_id.as_str(),
        };
        self.move_entry_between_dirs(&from_target, to_target)
            .map_err(ConfinedMoveError::into_error)?;
        match dirs.meta_dir.remove_file(meta_file_name) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(meta_error) => return Err(map_io_error(item_id.as_str(), &meta_error)),
        }
        sync_dir_handle(&dirs.meta_dir, item_id.as_str())?;
        Ok(())
    }

    fn restore_item_into_parent(
        &self,
        dirs: &TrashDirectories,
        item: TrashItemMetadata,
        meta_file_name: &str,
        target_parent: &Dir,
        target_segments: &[&str],
        reported_target: &str,
    ) -> Result<RestoreOutcome, ZeexError> {
        let target_leaf =
            target_segments
                .last()
                .copied()
                .ok_or_else(|| ZeexError::InvalidPath {
                    path: reported_target.to_owned(),
                    reason: String::from("restore target path does not have an entry name"),
                })?;
        let to_owned = owned_segments(target_segments);
        let to_target = ConfinedEntryTarget {
            parent_dir: target_parent,
            leaf: target_leaf,
            segments: &to_owned,
            reported_path: reported_target,
        };
        self.move_trash_payload_and_delete_meta(dirs, &item.id, meta_file_name, &to_target)?;
        Ok(RestoreOutcome::Restored {
            restored_relative_path: reported_target.to_owned(),
            item,
            applied_policy: None,
            overwritten_trash_item_id: None,
        })
    }

    pub fn restore_from_trash(
        &self,
        item_id: &TrashItemId,
        resolution: Option<ConflictResolution>,
    ) -> Result<RestoreOutcome, ZeexError> {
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
        let item = read_trash_metadata_file(&dirs.meta_dir, &meta_file_name, item_id.as_str())?;
        let payload_meta = match self.inspect_or_reconcile_trash_payload_locked(
            &lock,
            &dirs,
            &item,
            &meta_file_name,
            item_id.as_str(),
            false,
        )? {
            TrashPayloadStatus::Committed(meta) => meta,
            TrashPayloadStatus::OrphanRemoved => {
                return Err(ZeexError::NotFound {
                    path: item_id.as_str().to_owned(),
                });
            }
        };

        let target = self.resolve_non_root(&item.original_relative_path)?;
        let target_segments = parse_non_root_segments(target.relative_path())?;
        self.ensure_writable_target(&target_segments, target.relative_path(), "restore")?;
        let (target_leaf, parent_segments) =
            target_segments
                .split_last()
                .ok_or_else(|| ZeexError::InvalidPath {
                    path: target.relative_path().to_owned(),
                    reason: String::from("restore target path does not have an entry name"),
                })?;

        match open_confined_dir(
            self.root_dir(),
            parent_segments,
            target.relative_path(),
            "parent path component is not a directory",
        ) {
            Ok(target_parent) => match target_parent.symlink_metadata(target_leaf) {
                Ok(existing_meta) => {
                    if is_symlink_or_reparse_point(&existing_meta) {
                        return Err(ZeexError::InvalidPath {
                            path: target.relative_path().to_owned(),
                            reason: String::from(
                                "path escapes storage root through symlink or mount",
                            ),
                        });
                    }
                    let context = RestoreConflictContext {
                        dirs: &dirs,
                        meta_file_name: &meta_file_name,
                        payload_meta: &payload_meta,
                        target: &target,
                        target_leaf,
                        existing_meta: &existing_meta,
                    };
                    self.restore_conflicting_trash_item(&lock, item, &context, resolution)
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => self
                    .restore_item_into_parent(
                        &dirs,
                        item,
                        &meta_file_name,
                        &target_parent,
                        &target_segments,
                        target.relative_path(),
                    ),
                Err(error) => Err(map_io_error(target.relative_path(), &error)),
            },
            Err(ZeexError::NotFound { .. }) => {
                let (target_parent, created_parents) = self
                    .ensure_missing_parents_for_restore(parent_segments, target.relative_path())?;
                match self.restore_item_into_parent(
                    &dirs,
                    item,
                    &meta_file_name,
                    &target_parent,
                    &target_segments,
                    target.relative_path(),
                ) {
                    Ok(outcome) => Ok(outcome),
                    Err(move_error) => {
                        cleanup_created_parents(&created_parents);
                        Err(move_error)
                    }
                }
            }
            Err(other_error) => Err(other_error),
        }
    }

    fn restore_conflicting_trash_item(
        &self,
        lock: &TrashLockGuard<'_>,
        item: TrashItemMetadata,
        context: &RestoreConflictContext<'_>,
        resolution: Option<ConflictResolution>,
    ) -> Result<RestoreOutcome, ZeexError> {
        let source_kind = kind_from_cap_metadata(context.payload_meta);
        let existing_kind = kind_from_cap_metadata(context.existing_meta);
        let parent_relative = context.target.parent_relative_path().unwrap_or_default();

        let Some(chosen) = resolution else {
            let suggested_rename_relative_path = self.generate_non_conflicting_relative_path(
                parent_relative,
                context.target_leaf,
                source_kind,
            )?;
            return Ok(RestoreOutcome::Conflict {
                prompt: ConflictPrompt {
                    operation: ConflictOperation::Restore,
                    source_relative_path: item.original_relative_path,
                    destination_relative_path: context.target.relative_path().to_owned(),
                    source_kind,
                    existing_kind,
                    suggested_rename_relative_path,
                    trash_item_id: Some(item.id),
                },
            });
        };

        match chosen.policy {
            ConflictPolicy::Skip => Ok(RestoreOutcome::Skipped {
                item,
                existing_relative_path: context.target.relative_path().to_owned(),
            }),
            ConflictPolicy::Overwrite => {
                let replaced = self.move_validated_to_trash_locked(
                    lock,
                    context.target,
                    TrashReason::OverwrittenByRestore,
                )?;
                let fresh_segments = parse_non_root_segments(context.target.relative_path())?;
                let (fresh_parent, fresh_leaf) = match open_parent_for_segments(
                    self.root_dir(),
                    &fresh_segments,
                    context.target.relative_path(),
                ) {
                    Ok(opened) => opened,
                    Err(error) => {
                        let _ = self.rollback_trashed_entry_locked(lock, &replaced);
                        return Err(error);
                    }
                };
                let to_owned = owned_segments(&fresh_segments);
                let to_target = ConfinedEntryTarget {
                    parent_dir: &fresh_parent,
                    leaf: &fresh_leaf,
                    segments: &to_owned,
                    reported_path: context.target.relative_path(),
                };
                if let Err(move_error) = self.move_trash_payload_and_delete_meta(
                    context.dirs,
                    &item.id,
                    context.meta_file_name,
                    &to_target,
                ) {
                    let _ = self.rollback_trashed_entry_locked(lock, &replaced);
                    return Err(move_error);
                }
                Ok(RestoreOutcome::Restored {
                    restored_relative_path: context.target.relative_path().to_owned(),
                    item,
                    applied_policy: Some(ConflictPolicy::Overwrite),
                    overwritten_trash_item_id: Some(replaced.id),
                })
            }
            ConflictPolicy::Rename => {
                let renamed_relative = self.generate_non_conflicting_relative_path(
                    parent_relative,
                    context.target_leaf,
                    source_kind,
                )?;
                let renamed_segments = parse_non_root_segments(&renamed_relative)?;
                let (renamed_parent, renamed_leaf) = open_parent_for_segments(
                    self.root_dir(),
                    &renamed_segments,
                    &renamed_relative,
                )?;
                let to_owned = owned_segments(&renamed_segments);
                let to_target = ConfinedEntryTarget {
                    parent_dir: &renamed_parent,
                    leaf: &renamed_leaf,
                    segments: &to_owned,
                    reported_path: &renamed_relative,
                };
                self.move_trash_payload_and_delete_meta(
                    context.dirs,
                    &item.id,
                    context.meta_file_name,
                    &to_target,
                )?;
                Ok(RestoreOutcome::Restored {
                    restored_relative_path: renamed_relative,
                    item,
                    applied_policy: Some(ConflictPolicy::Rename),
                    overwritten_trash_item_id: None,
                })
            }
        }
    }
}
