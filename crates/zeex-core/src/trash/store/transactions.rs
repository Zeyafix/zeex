use std::collections::HashSet;
use std::io;

use cap_std::fs::{Dir, Metadata as CapMetadata};

use super::storage::{
    TRASH_ITEMS_SUBDIR, TrashDirectories, TrashLockGuard, owned_segments, reserve_trash_item_id,
};
use crate::contracts::ZeexError;
use crate::fs::atomic::{PublishMode, publish_temp_file_into_dir};
use crate::fs::confined::{
    is_segment_path_same_or_descendant, is_symlink_or_reparse_point, open_confined_dir_owned,
    open_parent_for_segments, open_regular_file_read, open_regular_subdir, remove_entry_in_dir,
    remove_regular_entry_in_dir, sync_dir_handle,
};
use crate::fs::error::{is_cross_device_error, map_io_error};
use crate::fs::metadata::kind_from_cap_metadata;
#[cfg(test)]
use crate::fs::operations::is_cross_device_move_forced;
use crate::fs::operations::{ConfinedEntryTarget, ConfinedMoveError, ensure_target_slot_available};
use crate::fs::path::{StorageRoot, ValidatedPath, parse_non_root_segments};
use crate::fs::{
    INTERNAL_TEMP_DIR_NAME, INTERNAL_TRASH_DIR_NAME, STREAM_COPY_BUFFER_BYTES, VolumeId,
};
use crate::trash::types::{TrashItemId, TrashItemMetadata, TrashReason};

pub(super) struct PreparedTrashMove<'a> {
    lock: TrashLockGuard<'a>,
    dirs: TrashDirectories,
    from_parent: Dir,
    from_leaf: String,
    from_owned: Vec<String>,
    from_relative: String,
    meta_file_name: String,
    pub(super) metadata: TrashItemMetadata,
}

struct CrossDeviceTrashSource<'a> {
    from_parent: &'a Dir,
    from_leaf: &'a str,
    from_owned: &'a [String],
    from_relative: &'a str,
    source_meta: &'a CapMetadata,
    size_bytes: u64,
    reason: TrashReason,
}

fn cleanup_uncommitted_trash_move(
    dirs: &TrashDirectories,
    from_parent: &Dir,
    from_leaf: &str,
    id: &TrashItemId,
    meta_file_name: &str,
) {
    match dirs.items_dir.symlink_metadata(id.as_str()) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let _ = remove_regular_entry_in_dir(&dirs.meta_dir, meta_file_name, id.as_str());
            let _ = sync_dir_handle(&dirs.meta_dir, id.as_str());
        }
        Ok(_) => {
            if from_parent.symlink_metadata(from_leaf).is_ok()
                && remove_regular_entry_in_dir(&dirs.items_dir, id.as_str(), id.as_str()).is_ok()
            {
                let _ = sync_dir_handle(&dirs.items_dir, id.as_str());
                let _ = remove_regular_entry_in_dir(&dirs.meta_dir, meta_file_name, id.as_str());
                let _ = sync_dir_handle(&dirs.meta_dir, id.as_str());
            }
        }
        Err(_) => {}
    }
}

fn compute_entry_size_bytes_confined(
    parent_dir: &Dir,
    leaf: &str,
    metadata: &CapMetadata,
    reported_path: &str,
) -> Result<u64, ZeexError> {
    if is_symlink_or_reparse_point(metadata) {
        return Err(ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: String::from("path escapes storage root through symlink or mount"),
        });
    }
    if !metadata.is_dir() {
        return Ok(metadata.len());
    }

    let root_dir = open_regular_subdir(
        parent_dir,
        leaf,
        reported_path,
        "target path is not a directory",
    )?;
    let mut total_bytes: u64 = 0;
    let mut stack: Vec<Vec<String>> = vec![Vec::new()];

    while let Some(sub_segments) = stack.pop() {
        let current_dir = open_confined_dir_owned(
            &root_dir,
            &sub_segments,
            reported_path,
            "target path is not a directory",
        )?;
        let entries = current_dir
            .entries()
            .map_err(|error| map_io_error(reported_path, &error))?;
        for entry_result in entries {
            let entry = entry_result.map_err(|error| map_io_error(reported_path, &error))?;
            let entry_name =
                entry
                    .file_name()
                    .into_string()
                    .map_err(|_| ZeexError::InvalidPath {
                        path: reported_path.to_owned(),
                        reason: String::from("directory contains an entry with a non-UTF-8 name"),
                    })?;
            let entry_meta = current_dir
                .symlink_metadata(&entry_name)
                .map_err(|error| map_io_error(reported_path, &error))?;
            if is_symlink_or_reparse_point(&entry_meta) {
                return Err(ZeexError::InvalidPath {
                    path: reported_path.to_owned(),
                    reason: String::from("path escapes storage root through symlink or mount"),
                });
            }
            if entry_meta.is_dir() {
                let mut child_segments = sub_segments.clone();
                child_segments.push(entry_name);
                stack.push(child_segments);
            } else if entry_meta.is_file() {
                total_bytes = total_bytes.saturating_add(entry_meta.len());
            }
        }
    }

    Ok(total_bytes)
}

impl StorageRoot {
    pub(super) fn prepare_trash_metadata(
        &self,
        validated: &ValidatedPath,
        reason: TrashReason,
    ) -> Result<PreparedTrashMove<'_>, ZeexError> {
        let fresh = self.ensure_owned_non_root(validated)?;
        let from_segments = parse_non_root_segments(fresh.relative_path())?;
        self.ensure_writable_existing_entry(&from_segments, fresh.relative_path(), "delete")?;
        let (from_parent, from_leaf) =
            open_parent_for_segments(self.root_dir(), &from_segments, fresh.relative_path())?;
        let source_meta = from_parent
            .symlink_metadata(&from_leaf)
            .map_err(|error| map_io_error(fresh.relative_path(), &error))?;
        if is_symlink_or_reparse_point(&source_meta) {
            return Err(ZeexError::InvalidPath {
                path: fresh.relative_path().to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }
        let original_name = from_leaf.clone();
        let kind = kind_from_cap_metadata(&source_meta);
        let size_bytes = compute_entry_size_bytes_confined(
            &from_parent,
            &from_leaf,
            &source_meta,
            fresh.relative_path(),
        )?;

        let lock = self.acquire_trash_lock()?;
        let dirs = self.ensure_trash_directories()?;
        let (id, deleted_unix_secs) = reserve_trash_item_id(&lock, &dirs)?;
        let meta_file_name = TrashDirectories::meta_file_name(&id);
        let from_owned = owned_segments(&from_segments);

        let metadata = TrashItemMetadata {
            id: id.clone(),
            volume_id: VolumeId::primary(),
            original_relative_path: fresh.relative_path().to_owned(),
            original_name,
            kind,
            size_bytes,
            deleted_unix_secs,
            reason,
        };

        if let Err(error) =
            self.write_trash_metadata_atomically(&dirs.meta_dir, &meta_file_name, &metadata)
        {
            let _ = remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, id.as_str());
            let _ = sync_dir_handle(&dirs.meta_dir, id.as_str());
            return Err(error);
        }

        Ok(PreparedTrashMove {
            lock,
            dirs,
            from_parent,
            from_leaf,
            from_owned,
            from_relative: fresh.relative_path().to_owned(),
            meta_file_name,
            metadata,
        })
    }

    fn commit_trash_move_cross_device_dir(
        &self,
        source: &CrossDeviceTrashSource<'_>,
    ) -> Result<TrashItemMetadata, ZeexError> {
        let _ = open_regular_subdir(
            source.from_parent,
            source.from_leaf,
            source.from_relative,
            "source path is not a directory",
        )?;
        let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];
        let stage_dest_segments = vec![
            INTERNAL_TRASH_DIR_NAME.to_owned(),
            TRASH_ITEMS_SUBDIR.to_owned(),
        ];
        let stage_dest_relative = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_ITEMS_SUBDIR}");
        let (mut stage_guard, _) = self.stage_directory_tree(
            source.from_owned.to_vec(),
            source.from_relative,
            stage_dest_segments,
            &stage_dest_relative,
            &mut buffer,
        )?;

        let lock = self.acquire_trash_lock()?;
        let dirs = self.ensure_trash_directories()?;
        let (id, deleted_unix_secs) = reserve_trash_item_id(&lock, &dirs)?;
        let meta_file_name = TrashDirectories::meta_file_name(&id);
        let metadata = TrashItemMetadata {
            id: id.clone(),
            volume_id: VolumeId::primary(),
            original_relative_path: source.from_relative.to_owned(),
            original_name: source.from_leaf.to_owned(),
            kind: kind_from_cap_metadata(source.source_meta),
            size_bytes: source.size_bytes,
            deleted_unix_secs,
            reason: source.reason,
        };

        if let Err(error) =
            self.write_trash_metadata_atomically(&dirs.meta_dir, &meta_file_name, &metadata)
        {
            let _ = remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, id.as_str());
            let _ = sync_dir_handle(&dirs.meta_dir, id.as_str());
            return Err(error);
        }

        if let Err(error) =
            ensure_target_slot_available(&dirs.items_dir, id.as_str(), id.as_str(), false)
        {
            cleanup_uncommitted_trash_move(
                &dirs,
                source.from_parent,
                source.from_leaf,
                &id,
                &meta_file_name,
            );
            return Err(error);
        }

        if let Err(error) =
            stage_guard
                .temp_dir()
                .rename(stage_guard.dir_name(), &dirs.items_dir, id.as_str())
        {
            cleanup_uncommitted_trash_move(
                &dirs,
                source.from_parent,
                source.from_leaf,
                &id,
                &meta_file_name,
            );
            return Err(map_io_error(id.as_str(), &error));
        }
        stage_guard.disarm();

        if let Err(error) = sync_dir_handle(&dirs.items_dir, id.as_str())
            .and_then(|()| sync_dir_handle(stage_guard.temp_dir(), INTERNAL_TEMP_DIR_NAME))
        {
            cleanup_uncommitted_trash_move(
                &dirs,
                source.from_parent,
                source.from_leaf,
                &id,
                &meta_file_name,
            );
            return Err(error);
        }

        drop(stage_guard);
        drop(lock);

        remove_entry_in_dir(source.from_parent, source.from_leaf, source.from_relative)?;
        sync_dir_handle(source.from_parent, source.from_relative)?;
        Ok(metadata)
    }

    fn commit_trash_move_cross_device_file(
        &self,
        source: &CrossDeviceTrashSource<'_>,
    ) -> Result<TrashItemMetadata, ZeexError> {
        let mut source_file =
            open_regular_file_read(source.from_parent, source.from_leaf, source.from_relative)?;
        let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];
        let (mut temp_guard, bytes_copied) =
            self.stage_file_in_temp(source.from_relative, &mut source_file, &mut buffer)?;
        drop(source_file);

        let lock = self.acquire_trash_lock()?;
        let dirs = self.ensure_trash_directories()?;
        let (id, deleted_unix_secs) = reserve_trash_item_id(&lock, &dirs)?;
        let meta_file_name = TrashDirectories::meta_file_name(&id);
        let metadata = TrashItemMetadata {
            id: id.clone(),
            volume_id: VolumeId::primary(),
            original_relative_path: source.from_relative.to_owned(),
            original_name: source.from_leaf.to_owned(),
            kind: kind_from_cap_metadata(source.source_meta),
            size_bytes: source.size_bytes,
            deleted_unix_secs,
            reason: source.reason,
        };

        if let Err(error) =
            self.write_trash_metadata_atomically(&dirs.meta_dir, &meta_file_name, &metadata)
        {
            let _ = remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, id.as_str());
            let _ = sync_dir_handle(&dirs.meta_dir, id.as_str());
            return Err(error);
        }

        if let Err(error) = publish_temp_file_into_dir(
            &mut temp_guard,
            &dirs.items_dir,
            id.as_str(),
            id.as_str(),
            PublishMode::CreateNewOnly,
        ) {
            cleanup_uncommitted_trash_move(
                &dirs,
                source.from_parent,
                source.from_leaf,
                &id,
                &meta_file_name,
            );
            return Err(error);
        }

        let dest_meta = match dirs.items_dir.symlink_metadata(id.as_str()) {
            Ok(meta) => meta,
            Err(error) => {
                cleanup_uncommitted_trash_move(
                    &dirs,
                    source.from_parent,
                    source.from_leaf,
                    &id,
                    &meta_file_name,
                );
                return Err(map_io_error(id.as_str(), &error));
            }
        };
        if dest_meta.len() != bytes_copied {
            cleanup_uncommitted_trash_move(
                &dirs,
                source.from_parent,
                source.from_leaf,
                &id,
                &meta_file_name,
            );
            return Err(ZeexError::Internal {
                detail: format!(
                    "destination size verification failed after cross-device move to {}",
                    id.as_str()
                ),
            });
        }

        drop(temp_guard);
        drop(lock);

        remove_entry_in_dir(source.from_parent, source.from_leaf, source.from_relative)?;
        sync_dir_handle(source.from_parent, source.from_relative)?;
        Ok(metadata)
    }

    fn dispatch_cross_device_trash_move(
        &self,
        source: &CrossDeviceTrashSource<'_>,
    ) -> Result<TrashItemMetadata, ZeexError> {
        if source.source_meta.is_dir() {
            return self.commit_trash_move_cross_device_dir(source);
        }
        if source.source_meta.is_file() {
            return self.commit_trash_move_cross_device_file(source);
        }
        Err(ZeexError::InvalidPath {
            path: source.from_relative.to_owned(),
            reason: String::from("unsupported filesystem entry type for cross-device move"),
        })
    }

    pub(super) fn commit_trash_move(
        &self,
        prepared: PreparedTrashMove<'_>,
    ) -> Result<TrashItemMetadata, ZeexError> {
        let PreparedTrashMove {
            lock,
            dirs,
            from_parent,
            from_leaf,
            from_owned,
            from_relative,
            meta_file_name,
            metadata,
        } = prepared;

        let source_meta = match from_parent.symlink_metadata(&from_leaf) {
            Ok(meta) => meta,
            Err(error) => {
                cleanup_uncommitted_trash_move(
                    &dirs,
                    &from_parent,
                    &from_leaf,
                    &metadata.id,
                    &meta_file_name,
                );
                drop(lock);
                return Err(map_io_error(&from_relative, &error));
            }
        };
        if is_symlink_or_reparse_point(&source_meta) {
            cleanup_uncommitted_trash_move(
                &dirs,
                &from_parent,
                &from_leaf,
                &metadata.id,
                &meta_file_name,
            );
            drop(lock);
            return Err(ZeexError::InvalidPath {
                path: from_relative,
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }
        if let Err(error) = ensure_target_slot_available(
            &dirs.items_dir,
            metadata.id.as_str(),
            metadata.id.as_str(),
            false,
        ) {
            cleanup_uncommitted_trash_move(
                &dirs,
                &from_parent,
                &from_leaf,
                &metadata.id,
                &meta_file_name,
            );
            drop(lock);
            return Err(error);
        }

        #[cfg(test)]
        let force_exdev = is_cross_device_move_forced();
        #[cfg(not(test))]
        let force_exdev = false;

        if !force_exdev {
            match from_parent.rename(&from_leaf, &dirs.items_dir, metadata.id.as_str()) {
                Ok(()) => {
                    sync_dir_handle(&dirs.items_dir, metadata.id.as_str())?;
                    sync_dir_handle(&from_parent, &from_relative)?;
                    drop(lock);
                    return Ok(metadata);
                }
                Err(error) if is_cross_device_error(&error) => {}
                Err(error) => {
                    cleanup_uncommitted_trash_move(
                        &dirs,
                        &from_parent,
                        &from_leaf,
                        &metadata.id,
                        &meta_file_name,
                    );
                    drop(lock);
                    return Err(map_io_error(metadata.id.as_str(), &error));
                }
            }
        }

        let _ = remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, metadata.id.as_str());
        let _ = sync_dir_handle(&dirs.meta_dir, metadata.id.as_str());
        drop(lock);

        let source = CrossDeviceTrashSource {
            from_parent: &from_parent,
            from_leaf: &from_leaf,
            from_owned: &from_owned,
            from_relative: &from_relative,
            source_meta: &source_meta,
            size_bytes: metadata.size_bytes,
            reason: metadata.reason,
        };
        self.dispatch_cross_device_trash_move(&source)
    }

    pub(super) fn move_validated_to_trash_locked(
        &self,
        lock: &TrashLockGuard<'_>,
        validated: &ValidatedPath,
        reason: TrashReason,
    ) -> Result<TrashItemMetadata, ZeexError> {
        let fresh = self.ensure_owned_non_root(validated)?;
        let from_segments = parse_non_root_segments(fresh.relative_path())?;
        self.ensure_writable_existing_entry(&from_segments, fresh.relative_path(), "delete")?;
        let (from_parent, from_leaf) =
            open_parent_for_segments(self.root_dir(), &from_segments, fresh.relative_path())?;
        let source_meta = from_parent
            .symlink_metadata(&from_leaf)
            .map_err(|error| map_io_error(fresh.relative_path(), &error))?;
        if is_symlink_or_reparse_point(&source_meta) {
            return Err(ZeexError::InvalidPath {
                path: fresh.relative_path().to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }
        let size_bytes = compute_entry_size_bytes_confined(
            &from_parent,
            &from_leaf,
            &source_meta,
            fresh.relative_path(),
        )?;

        let dirs = self.ensure_trash_directories()?;
        let (id, deleted_unix_secs) = reserve_trash_item_id(lock, &dirs)?;
        let meta_file_name = TrashDirectories::meta_file_name(&id);
        let from_owned = owned_segments(&from_segments);
        let metadata = TrashItemMetadata {
            id: id.clone(),
            volume_id: VolumeId::primary(),
            original_relative_path: fresh.relative_path().to_owned(),
            original_name: from_leaf.clone(),
            kind: kind_from_cap_metadata(&source_meta),
            size_bytes,
            deleted_unix_secs,
            reason,
        };

        if let Err(error) =
            self.write_trash_metadata_atomically(&dirs.meta_dir, &meta_file_name, &metadata)
        {
            let _ = remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, id.as_str());
            let _ = sync_dir_handle(&dirs.meta_dir, id.as_str());
            return Err(error);
        }

        let to_owned = TrashDirectories::item_segments(&metadata.id);
        let from_target = ConfinedEntryTarget {
            parent_dir: &from_parent,
            leaf: &from_leaf,
            segments: &from_owned,
            reported_path: fresh.relative_path(),
        };
        let to_target = ConfinedEntryTarget {
            parent_dir: &dirs.items_dir,
            leaf: metadata.id.as_str(),
            segments: &to_owned,
            reported_path: metadata.id.as_str(),
        };

        match self.move_entry_between_dirs(&from_target, &to_target) {
            Ok(()) => Ok(metadata),
            Err(ConfinedMoveError::SourceIntact(move_error)) => {
                cleanup_uncommitted_trash_move(
                    &dirs,
                    &from_parent,
                    &from_leaf,
                    &metadata.id,
                    &meta_file_name,
                );
                Err(move_error)
            }
            Err(ConfinedMoveError::DestinationPublished(move_error)) => Err(move_error),
        }
    }

    fn move_validated_to_trash(
        &self,
        validated: &ValidatedPath,
        reason: TrashReason,
    ) -> Result<TrashItemMetadata, ZeexError> {
        let prepared = self.prepare_trash_metadata(validated, reason)?;
        self.commit_trash_move(prepared)
    }

    pub(crate) fn rollback_trashed_entry(
        &self,
        trashed: &TrashItemMetadata,
    ) -> Result<(), ZeexError> {
        if self.existing_trash_directories()?.is_none() {
            return Err(ZeexError::NotFound {
                path: trashed.id.as_str().to_owned(),
            });
        }
        let lock = self.acquire_trash_lock()?;
        self.rollback_trashed_entry_locked(&lock, trashed)
    }

    pub(super) fn rollback_trashed_entry_locked(
        &self,
        _lock: &TrashLockGuard<'_>,
        trashed: &TrashItemMetadata,
    ) -> Result<(), ZeexError> {
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: trashed.id.as_str().to_owned(),
            });
        };
        let target = self.resolve_non_root(&trashed.original_relative_path)?;
        let to_segments = parse_non_root_segments(target.relative_path())?;
        let (to_parent, to_leaf) =
            open_parent_for_segments(self.root_dir(), &to_segments, target.relative_path())?;
        match to_parent.symlink_metadata(&to_leaf) {
            Ok(meta) => {
                if is_symlink_or_reparse_point(&meta) {
                    return Err(ZeexError::InvalidPath {
                        path: target.relative_path().to_owned(),
                        reason: String::from("path escapes storage root through symlink or mount"),
                    });
                }
                return Err(ZeexError::AlreadyExists {
                    path: target.relative_path().to_owned(),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(map_io_error(target.relative_path(), &error)),
        }

        let from_owned = TrashDirectories::item_segments(&trashed.id);
        let to_owned = owned_segments(&to_segments);
        let from_target = ConfinedEntryTarget {
            parent_dir: &dirs.items_dir,
            leaf: trashed.id.as_str(),
            segments: &from_owned,
            reported_path: trashed.id.as_str(),
        };
        let to_target = ConfinedEntryTarget {
            parent_dir: &to_parent,
            leaf: &to_leaf,
            segments: &to_owned,
            reported_path: target.relative_path(),
        };

        self.move_entry_between_dirs(&from_target, &to_target)
            .map_err(ConfinedMoveError::into_error)?;
        let _ = dirs
            .meta_dir
            .remove_file(TrashDirectories::meta_file_name(&trashed.id));
        sync_dir_handle(&dirs.meta_dir, trashed.id.as_str())?;
        Ok(())
    }

    pub fn move_to_trash(
        &self,
        relative_path: &str,
        reason: TrashReason,
    ) -> Result<TrashItemMetadata, ZeexError> {
        let validated = self.resolve_non_root(relative_path)?;
        self.move_validated_to_trash(&validated, reason)
    }

    pub fn move_many_to_trash(
        &self,
        relative_paths: &[&str],
        reason: TrashReason,
    ) -> Result<Vec<TrashItemMetadata>, ZeexError> {
        if relative_paths.is_empty() {
            return Ok(Vec::new());
        }

        let mut validated_items: Vec<(ValidatedPath, Vec<String>)> =
            Vec::with_capacity(relative_paths.len());
        let mut seen_relative: HashSet<String> = HashSet::with_capacity(relative_paths.len());

        for raw_path in relative_paths {
            let validated = self.resolve_non_root(raw_path)?;
            let segments = parse_non_root_segments(validated.relative_path())?;
            self.ensure_writable_existing_entry(&segments, validated.relative_path(), "delete")?;
            let (parent_dir, leaf) =
                open_parent_for_segments(self.root_dir(), &segments, validated.relative_path())?;
            let meta = parent_dir
                .symlink_metadata(&leaf)
                .map_err(|error| map_io_error(validated.relative_path(), &error))?;
            if is_symlink_or_reparse_point(&meta) {
                return Err(ZeexError::InvalidPath {
                    path: validated.relative_path().to_owned(),
                    reason: String::from("path escapes storage root through symlink or mount"),
                });
            }

            if !seen_relative.insert(validated.relative_path().to_owned()) {
                return Err(ZeexError::InvalidPath {
                    path: validated.relative_path().to_owned(),
                    reason: String::from("duplicate path in batch trash operation"),
                });
            }

            for (existing, existing_owned) in &validated_items {
                let existing_refs: Vec<&str> = existing_owned.iter().map(String::as_str).collect();
                let existing_is_ancestor = is_segment_path_same_or_descendant(
                    self.root_dir(),
                    &existing_refs,
                    &segments,
                    validated.relative_path(),
                )?;
                let candidate_is_ancestor = is_segment_path_same_or_descendant(
                    self.root_dir(),
                    &segments,
                    &existing_refs,
                    existing.relative_path(),
                )?;
                if existing_is_ancestor && candidate_is_ancestor {
                    return Err(ZeexError::InvalidPath {
                        path: validated.relative_path().to_owned(),
                        reason: String::from("duplicate path in batch trash operation"),
                    });
                }
                if existing_is_ancestor || candidate_is_ancestor {
                    return Err(ZeexError::InvalidPath {
                        path: validated.relative_path().to_owned(),
                        reason: String::from(
                            "overlapping ancestor and descendant paths in batch trash operation",
                        ),
                    });
                }
            }

            let candidate_owned = owned_segments(&segments);
            validated_items.push((validated, candidate_owned));
        }

        let mut trashed_items = Vec::with_capacity(validated_items.len());
        for (validated, _) in &validated_items {
            match self.move_validated_to_trash(validated, reason) {
                Ok(metadata) => trashed_items.push(metadata),
                Err(error) => {
                    for moved in trashed_items.iter().rev() {
                        let _ = self.rollback_trashed_entry(moved);
                    }
                    return Err(error);
                }
            }
        }

        Ok(trashed_items)
    }
}
