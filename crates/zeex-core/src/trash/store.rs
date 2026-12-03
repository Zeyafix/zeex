use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::contracts::{ConflictPolicy, ConflictResolution, ZeexError};
use crate::fs::atomic::PublishMode;
use crate::fs::error::map_io_error;
use crate::fs::metadata::kind_from_metadata;
use crate::fs::path::{StorageRoot, ValidatedPath};
use crate::fs::{INTERNAL_TRASH_DIR_NAME, STREAM_COPY_BUFFER_BYTES};
use crate::trash::types::{
    ConflictOperation, ConflictPrompt, RestoreOutcome, TrashItemId, TrashItemMetadata, TrashReason,
};

const TRASH_ITEMS_SUBDIR: &str = "items";
const TRASH_META_SUBDIR: &str = "meta";
const MAX_TRASH_ID_ATTEMPTS: usize = 64;

static TRASH_ITEM_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub(crate) struct TrashDirectories {
    items_dir: PathBuf,
    meta_dir: PathBuf,
}

struct RestoreConflictContext<'a> {
    meta_path: &'a Path,
    payload_path: &'a Path,
    payload_meta: &'a fs::Metadata,
    target: &'a ValidatedPath,
    target_name: &'a str,
    existing_meta: &'a fs::Metadata,
}

impl TrashDirectories {
    fn item_path(&self, id: &TrashItemId) -> PathBuf {
        self.items_dir.join(id.as_str())
    }

    fn meta_path(&self, id: &TrashItemId) -> PathBuf {
        self.meta_dir.join(format!("{}.json", id.as_str()))
    }
}

fn compute_entry_size_bytes(
    root_path: &Path,
    metadata: &fs::Metadata,
    reported_path: &str,
) -> Result<u64, ZeexError> {
    if !metadata.file_type().is_dir() {
        return Ok(metadata.len());
    }

    let mut total_bytes: u64 = 0;
    let mut stack = vec![root_path.to_path_buf()];

    while let Some(current_dir) = stack.pop() {
        let entries =
            fs::read_dir(&current_dir).map_err(|error| map_io_error(reported_path, &error))?;
        for entry_result in entries {
            let entry = entry_result.map_err(|error| map_io_error(reported_path, &error))?;
            let entry_path = entry.path();
            let entry_meta = fs::symlink_metadata(&entry_path)
                .map_err(|error| map_io_error(reported_path, &error))?;
            let file_type = entry_meta.file_type();
            if file_type.is_dir() {
                stack.push(entry_path);
            } else if file_type.is_file() {
                total_bytes = total_bytes.saturating_add(entry_meta.len());
            }
        }
    }

    Ok(total_bytes)
}

fn remove_filesystem_entry(path: &Path, reported_path: &str) -> Result<(), ZeexError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(map_io_error(reported_path, &error)),
    };

    let file_type = meta.file_type();
    if file_type.is_symlink() {
        if let Err(file_error) = fs::remove_file(path)
            && fs::remove_dir(path).is_err()
        {
            return Err(map_io_error(reported_path, &file_error));
        }
        return Ok(());
    }
    if file_type.is_dir() {
        return fs::remove_dir_all(path).map_err(|error| map_io_error(reported_path, &error));
    }
    fs::remove_file(path).map_err(|error| map_io_error(reported_path, &error))
}

fn read_trash_metadata_file(
    meta_path: &Path,
    expected_id: &str,
) -> Result<TrashItemMetadata, ZeexError> {
    let raw_bytes = fs::read(meta_path).map_err(|error| map_io_error(expected_id, &error))?;
    let metadata: TrashItemMetadata =
        serde_json::from_slice(&raw_bytes).map_err(|error| ZeexError::Internal {
            detail: format!("failed to parse trash metadata for {expected_id}: {error}"),
        })?;
    TrashItemId::validate_str(metadata.id.as_str())?;
    if metadata.id.as_str() != expected_id {
        return Err(ZeexError::Internal {
            detail: format!(
                "trash metadata identifier mismatch: expected {expected_id}, found {}",
                metadata.id
            ),
        });
    }
    Ok(metadata)
}

fn cleanup_created_parents(created_parents: &[PathBuf]) {
    for parent in created_parents.iter().rev() {
        let _ = fs::remove_dir(parent);
    }
}

fn allocate_trash_item_id(dirs: &TrashDirectories) -> Result<(TrashItemId, u64), ZeexError> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = duration.as_secs();
    let nanos = duration.subsec_nanos();
    let pid = process::id();

    for _ in 0..MAX_TRASH_ID_ATTEMPTS {
        let sequence = TRASH_ITEM_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let raw_id = format!("trash-{secs:016x}-{nanos:08x}-{sequence:016x}-{pid:08x}");
        let id = TrashItemId::new(raw_id)?;
        let item_missing = matches!(
            fs::symlink_metadata(dirs.item_path(&id)),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        );
        let meta_missing = matches!(
            fs::symlink_metadata(dirs.meta_path(&id)),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        );
        if item_missing && meta_missing {
            return Ok((id, secs));
        }
    }

    Err(ZeexError::Internal {
        detail: String::from("exhausted attempts to allocate unique trash item identifier"),
    })
}

impl StorageRoot {
    fn ensure_regular_internal_dir(
        &self,
        dir_path: &Path,
        reported_path: &str,
    ) -> Result<PathBuf, ZeexError> {
        match fs::symlink_metadata(dir_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(ZeexError::InvalidPath {
                        path: reported_path.to_owned(),
                        reason: String::from("internal trash path is not a regular directory"),
                    });
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match fs::create_dir(dir_path) {
                    Ok(()) => {}
                    Err(create_error) if create_error.kind() == io::ErrorKind::AlreadyExists => {
                        let meta = fs::symlink_metadata(dir_path)
                            .map_err(|meta_error| map_io_error(reported_path, &meta_error))?;
                        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                            return Err(ZeexError::InvalidPath {
                                path: reported_path.to_owned(),
                                reason: String::from(
                                    "internal trash path is not a regular directory",
                                ),
                            });
                        }
                    }
                    Err(create_error) => return Err(map_io_error(reported_path, &create_error)),
                }
            }
            Err(error) => return Err(map_io_error(reported_path, &error)),
        }

        self.canonicalize_within_root(dir_path, reported_path)
    }

    fn inspect_regular_internal_dir(
        &self,
        dir_path: &Path,
        reported_path: &str,
    ) -> Result<Option<PathBuf>, ZeexError> {
        match fs::symlink_metadata(dir_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(ZeexError::InvalidPath {
                        path: reported_path.to_owned(),
                        reason: String::from("internal trash path is not a regular directory"),
                    });
                }
                let canonical = self.canonicalize_within_root(dir_path, reported_path)?;
                Ok(Some(canonical))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(map_io_error(reported_path, &error)),
        }
    }

    fn ensure_trash_directories(&self) -> Result<TrashDirectories, ZeexError> {
        let trash_root =
            self.ensure_regular_internal_dir(&self.internal_trash_dir(), INTERNAL_TRASH_DIR_NAME)?;
        let items_reported = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_ITEMS_SUBDIR}");
        let meta_reported = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_META_SUBDIR}");
        let items_dir = self
            .ensure_regular_internal_dir(&trash_root.join(TRASH_ITEMS_SUBDIR), &items_reported)?;
        let meta_dir =
            self.ensure_regular_internal_dir(&trash_root.join(TRASH_META_SUBDIR), &meta_reported)?;
        Ok(TrashDirectories {
            items_dir,
            meta_dir,
        })
    }

    fn existing_trash_directories(&self) -> Result<Option<TrashDirectories>, ZeexError> {
        let Some(trash_root) =
            self.inspect_regular_internal_dir(&self.internal_trash_dir(), INTERNAL_TRASH_DIR_NAME)?
        else {
            return Ok(None);
        };
        let items_reported = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_ITEMS_SUBDIR}");
        let meta_reported = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_META_SUBDIR}");
        let Some(items_dir) = self
            .inspect_regular_internal_dir(&trash_root.join(TRASH_ITEMS_SUBDIR), &items_reported)?
        else {
            return Ok(None);
        };
        let Some(meta_dir) =
            self.inspect_regular_internal_dir(&trash_root.join(TRASH_META_SUBDIR), &meta_reported)?
        else {
            return Ok(None);
        };
        Ok(Some(TrashDirectories {
            items_dir,
            meta_dir,
        }))
    }

    fn write_trash_metadata_atomically(
        &self,
        meta_path: &Path,
        metadata: &TrashItemMetadata,
    ) -> Result<(), ZeexError> {
        let encoded = serde_json::to_vec_pretty(metadata).map_err(|error| ZeexError::Internal {
            detail: format!("failed to serialize trash metadata: {error}"),
        })?;
        let mut cursor = encoded.as_slice();
        let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];
        let _ = self.atomic_write_to_resolved_path(
            meta_path,
            metadata.id.as_str(),
            &mut cursor,
            &mut buffer,
            PublishMode::CreateNewOnly,
        )?;
        Ok(())
    }

    fn move_validated_to_trash(
        &self,
        validated: &ValidatedPath,
        reason: TrashReason,
    ) -> Result<TrashItemMetadata, ZeexError> {
        let source_meta = fs::symlink_metadata(validated.resolved_path())
            .map_err(|error| map_io_error(validated.relative_path(), &error))?;
        let _ =
            self.canonicalize_within_root(validated.resolved_path(), validated.relative_path())?;
        let original_name = validated
            .file_name()
            .ok_or_else(|| ZeexError::InvalidPath {
                path: validated.relative_path().to_owned(),
                reason: String::from("path does not have an entry name"),
            })?
            .to_owned();
        let kind = kind_from_metadata(&source_meta);
        let size_bytes = compute_entry_size_bytes(
            validated.resolved_path(),
            &source_meta,
            validated.relative_path(),
        )?;

        let dirs = self.ensure_trash_directories()?;
        let (id, deleted_unix_secs) = allocate_trash_item_id(&dirs)?;
        let item_path = dirs.item_path(&id);
        let meta_path = dirs.meta_path(&id);

        let metadata = TrashItemMetadata {
            id: id.clone(),
            original_relative_path: validated.relative_path().to_owned(),
            original_name,
            kind,
            size_bytes,
            deleted_unix_secs,
            reason,
        };

        self.move_existing_path_within_root(
            validated.resolved_path(),
            validated.relative_path(),
            &item_path,
            id.as_str(),
        )?;

        if let Err(meta_error) = self.write_trash_metadata_atomically(&meta_path, &metadata) {
            let _ = self.move_existing_path_within_root(
                &item_path,
                id.as_str(),
                validated.resolved_path(),
                validated.relative_path(),
            );
            return Err(meta_error);
        }

        Ok(metadata)
    }

    pub(crate) fn rollback_trashed_entry(
        &self,
        trashed: &TrashItemMetadata,
    ) -> Result<(), ZeexError> {
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: trashed.id.as_str().to_owned(),
            });
        };
        let item_path = dirs.item_path(&trashed.id);
        let meta_path = dirs.meta_path(&trashed.id);
        let target = self.resolve_non_root(&trashed.original_relative_path)?;
        if fs::symlink_metadata(target.resolved_path()).is_ok() {
            return Err(ZeexError::AlreadyExists {
                path: target.relative_path().to_owned(),
            });
        }
        self.move_existing_path_within_root(
            &item_path,
            trashed.id.as_str(),
            target.resolved_path(),
            target.relative_path(),
        )?;
        let _ = fs::remove_file(&meta_path);
        Ok(())
    }

    fn ensure_missing_parents_for_restore(
        &self,
        target: &ValidatedPath,
    ) -> Result<Vec<PathBuf>, ZeexError> {
        let Some(parent_relative) = target.parent_relative_path() else {
            return Ok(Vec::new());
        };
        if parent_relative.is_empty() {
            return Ok(Vec::new());
        }

        let mut created_parents = Vec::new();
        let mut progressive_path = String::new();

        for segment in parent_relative.split('/') {
            if !progressive_path.is_empty() {
                progressive_path.push('/');
            }
            progressive_path.push_str(segment);

            let resolved_parent = match self.resolve_non_root(&progressive_path) {
                Ok(resolved) => resolved,
                Err(error) => {
                    cleanup_created_parents(&created_parents);
                    return Err(error);
                }
            };

            match fs::symlink_metadata(resolved_parent.resolved_path()) {
                Ok(_) => match fs::metadata(resolved_parent.resolved_path()) {
                    Ok(meta) if meta.is_dir() => {}
                    Ok(_) => {
                        cleanup_created_parents(&created_parents);
                        return Err(ZeexError::InvalidPath {
                            path: target.relative_path().to_owned(),
                            reason: String::from("parent path component is not a directory"),
                        });
                    }
                    Err(error) => {
                        cleanup_created_parents(&created_parents);
                        return Err(map_io_error(resolved_parent.relative_path(), &error));
                    }
                },
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    if let Err(create_error) = fs::create_dir(resolved_parent.resolved_path()) {
                        cleanup_created_parents(&created_parents);
                        return Err(map_io_error(resolved_parent.relative_path(), &create_error));
                    }
                    if let Err(verify_error) = self.canonicalize_within_root(
                        resolved_parent.resolved_path(),
                        resolved_parent.relative_path(),
                    ) {
                        let _ = fs::remove_dir(resolved_parent.resolved_path());
                        cleanup_created_parents(&created_parents);
                        return Err(verify_error);
                    }
                    created_parents.push(resolved_parent.resolved_path().to_path_buf());
                }
                Err(error) => {
                    cleanup_created_parents(&created_parents);
                    return Err(map_io_error(resolved_parent.relative_path(), &error));
                }
            }
        }

        Ok(created_parents)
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

        let mut validated_items: Vec<ValidatedPath> = Vec::with_capacity(relative_paths.len());
        let mut seen_relative: HashSet<String> = HashSet::with_capacity(relative_paths.len());
        let mut seen_identity: HashSet<PathBuf> = HashSet::with_capacity(relative_paths.len());

        for raw_path in relative_paths {
            let validated = self.resolve_non_root(raw_path)?;
            let meta = fs::symlink_metadata(validated.resolved_path())
                .map_err(|error| map_io_error(validated.relative_path(), &error))?;
            let canonical = self
                .canonicalize_within_root(validated.resolved_path(), validated.relative_path())?;
            let identity = if meta.file_type().is_symlink() {
                validated.resolved_path().to_path_buf()
            } else {
                canonical
            };

            if !seen_relative.insert(validated.relative_path().to_owned())
                || !seen_identity.insert(identity)
            {
                return Err(ZeexError::InvalidPath {
                    path: validated.relative_path().to_owned(),
                    reason: String::from("duplicate path in batch trash operation"),
                });
            }

            if validated_items.iter().any(|existing| {
                validated.is_same_or_descendant_of(existing)
                    || existing.is_same_or_descendant_of(&validated)
            }) {
                return Err(ZeexError::InvalidPath {
                    path: validated.relative_path().to_owned(),
                    reason: String::from(
                        "overlapping ancestor and descendant paths in batch trash operation",
                    ),
                });
            }

            validated_items.push(validated);
        }

        let mut trashed_items = Vec::with_capacity(validated_items.len());
        for validated in &validated_items {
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

    pub fn get_trash_item(&self, item_id: &TrashItemId) -> Result<TrashItemMetadata, ZeexError> {
        TrashItemId::validate_str(item_id.as_str())?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        };
        read_trash_metadata_file(&dirs.meta_path(item_id), item_id.as_str())
    }

    pub fn list_trash(&self) -> Result<Vec<TrashItemMetadata>, ZeexError> {
        let Some(dirs) = self.existing_trash_directories()? else {
            return Ok(Vec::new());
        };

        let meta_entries = fs::read_dir(&dirs.meta_dir)
            .map_err(|error| map_io_error(INTERNAL_TRASH_DIR_NAME, &error))?;
        let mut items = Vec::new();

        for entry_result in meta_entries {
            let entry =
                entry_result.map_err(|error| map_io_error(INTERNAL_TRASH_DIR_NAME, &error))?;
            let entry_path = entry.path();
            let entry_meta = fs::symlink_metadata(&entry_path)
                .map_err(|error| map_io_error(INTERNAL_TRASH_DIR_NAME, &error))?;
            if !entry_meta.file_type().is_file() {
                continue;
            }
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
            let Some(expected_id) = file_name.strip_suffix(".json") else {
                continue;
            };
            TrashItemId::validate_str(expected_id)?;
            let metadata = read_trash_metadata_file(&entry_path, expected_id)?;
            items.push(metadata);
        }

        items.sort_by(|left, right| {
            right
                .deleted_unix_secs
                .cmp(&left.deleted_unix_secs)
                .then_with(|| right.id.as_str().cmp(left.id.as_str()))
        });

        Ok(items)
    }

    pub fn restore_from_trash(
        &self,
        item_id: &TrashItemId,
        resolution: Option<ConflictResolution>,
    ) -> Result<RestoreOutcome, ZeexError> {
        TrashItemId::validate_str(item_id.as_str())?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        };

        let meta_path = dirs.meta_path(item_id);
        let payload_path = dirs.item_path(item_id);
        let item = read_trash_metadata_file(&meta_path, item_id.as_str())?;
        let payload_meta = fs::symlink_metadata(&payload_path)
            .map_err(|error| map_io_error(item_id.as_str(), &error))?;

        let target = self.resolve_non_root(&item.original_relative_path)?;
        let target_name = target
            .file_name()
            .ok_or_else(|| ZeexError::InvalidPath {
                path: target.relative_path().to_owned(),
                reason: String::from("restore target path does not have an entry name"),
            })?
            .to_owned();

        match fs::symlink_metadata(target.resolved_path()) {
            Ok(existing_meta) => {
                let context = RestoreConflictContext {
                    meta_path: &meta_path,
                    payload_path: &payload_path,
                    payload_meta: &payload_meta,
                    target: &target,
                    target_name: &target_name,
                    existing_meta: &existing_meta,
                };
                self.restore_conflicting_trash_item(item, &context, resolution)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let created_parents = self.ensure_missing_parents_for_restore(&target)?;
                let fresh_target = match self.resolve_non_root(target.relative_path()) {
                    Ok(resolved) => resolved,
                    Err(resolve_error) => {
                        cleanup_created_parents(&created_parents);
                        return Err(resolve_error);
                    }
                };
                if let Err(move_error) = self.move_existing_path_within_root(
                    &payload_path,
                    item.id.as_str(),
                    fresh_target.resolved_path(),
                    fresh_target.relative_path(),
                ) {
                    cleanup_created_parents(&created_parents);
                    return Err(move_error);
                }
                fs::remove_file(&meta_path)
                    .map_err(|meta_error| map_io_error(item.id.as_str(), &meta_error))?;
                Ok(RestoreOutcome::Restored {
                    restored_relative_path: fresh_target.relative_path().to_owned(),
                    item,
                    applied_policy: None,
                    overwritten_trash_item_id: None,
                })
            }
            Err(error) => Err(map_io_error(target.relative_path(), &error)),
        }
    }

    fn restore_conflicting_trash_item(
        &self,
        item: TrashItemMetadata,
        context: &RestoreConflictContext<'_>,
        resolution: Option<ConflictResolution>,
    ) -> Result<RestoreOutcome, ZeexError> {
        let source_kind = kind_from_metadata(context.payload_meta);
        let existing_kind = kind_from_metadata(context.existing_meta);
        let parent_relative = context.target.parent_relative_path().unwrap_or_default();

        let Some(chosen) = resolution else {
            let suggested_rename_relative_path = self.generate_non_conflicting_relative_path(
                parent_relative,
                context.target_name,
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
                let replaced = self.move_to_trash(
                    context.target.relative_path(),
                    TrashReason::OverwrittenByRestore,
                )?;
                let fresh_target = self.resolve_non_root(context.target.relative_path())?;
                if let Err(move_error) = self.move_existing_path_within_root(
                    context.payload_path,
                    item.id.as_str(),
                    fresh_target.resolved_path(),
                    fresh_target.relative_path(),
                ) {
                    let _ = self.rollback_trashed_entry(&replaced);
                    return Err(move_error);
                }
                fs::remove_file(context.meta_path)
                    .map_err(|meta_error| map_io_error(item.id.as_str(), &meta_error))?;
                Ok(RestoreOutcome::Restored {
                    restored_relative_path: fresh_target.relative_path().to_owned(),
                    item,
                    applied_policy: Some(ConflictPolicy::Overwrite),
                    overwritten_trash_item_id: Some(replaced.id),
                })
            }
            ConflictPolicy::Rename => {
                let renamed_relative = self.generate_non_conflicting_relative_path(
                    parent_relative,
                    context.target_name,
                    source_kind,
                )?;
                let renamed_target = self.resolve_non_root(&renamed_relative)?;
                self.move_existing_path_within_root(
                    context.payload_path,
                    item.id.as_str(),
                    renamed_target.resolved_path(),
                    renamed_target.relative_path(),
                )?;
                fs::remove_file(context.meta_path)
                    .map_err(|meta_error| map_io_error(item.id.as_str(), &meta_error))?;
                Ok(RestoreOutcome::Restored {
                    restored_relative_path: renamed_target.relative_path().to_owned(),
                    item,
                    applied_policy: Some(ConflictPolicy::Rename),
                    overwritten_trash_item_id: None,
                })
            }
        }
    }

    pub fn delete_trash_item_permanently(&self, item_id: &TrashItemId) -> Result<(), ZeexError> {
        TrashItemId::validate_str(item_id.as_str())?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        };

        let meta_path = dirs.meta_path(item_id);
        let payload_path = dirs.item_path(item_id);
        let _ = read_trash_metadata_file(&meta_path, item_id.as_str())?;

        remove_filesystem_entry(&payload_path, item_id.as_str())?;
        remove_filesystem_entry(&meta_path, item_id.as_str())?;
        Ok(())
    }

    pub fn empty_trash(&self) -> Result<u64, ZeexError> {
        let Some(dirs) = self.existing_trash_directories()? else {
            return Ok(0);
        };

        let items = self.list_trash()?;
        let mut removed_count: u64 = 0;

        for item in items {
            let payload_path = dirs.item_path(&item.id);
            let meta_path = dirs.meta_path(&item.id);
            remove_filesystem_entry(&payload_path, item.id.as_str())?;
            remove_filesystem_entry(&meta_path, item.id.as_str())?;
            removed_count = removed_count.saturating_add(1);
        }

        let remaining_payloads = fs::read_dir(&dirs.items_dir)
            .map_err(|error| map_io_error(INTERNAL_TRASH_DIR_NAME, &error))?;
        for entry_result in remaining_payloads {
            let entry =
                entry_result.map_err(|error| map_io_error(INTERNAL_TRASH_DIR_NAME, &error))?;
            remove_filesystem_entry(&entry.path(), INTERNAL_TRASH_DIR_NAME)?;
        }

        Ok(removed_count)
    }
}
