use std::collections::HashSet;
use std::io::{self, Read};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use cap_std::fs::{Dir, Metadata as CapMetadata};

use crate::contracts::{ConflictPolicy, ConflictResolution, ZeexError};
use crate::fs::atomic::PublishMode;
use crate::fs::confined::{
    clone_dir, ensure_regular_subdir, inspect_regular_subdir, is_segment_path_same_or_descendant,
    is_symlink_or_reparse_point, open_confined_dir, open_confined_dir_owned,
    open_parent_for_segments, open_regular_file_read, open_regular_subdir,
    remove_regular_entry_in_dir, sync_dir_handle,
};
use crate::fs::error::map_io_error;
use crate::fs::metadata::kind_from_cap_metadata;
use crate::fs::operations::ConfinedEntryTarget;
use crate::fs::path::{StorageRoot, ValidatedPath, parse_non_root_segments};
use crate::fs::{INTERNAL_TRASH_DIR_NAME, STREAM_COPY_BUFFER_BYTES};
use crate::trash::types::{
    ConflictOperation, ConflictPrompt, RestoreOutcome, TrashItemId, TrashItemMetadata, TrashReason,
};

const TRASH_ITEMS_SUBDIR: &str = "items";
const TRASH_META_SUBDIR: &str = "meta";
const MAX_TRASH_ID_ATTEMPTS: usize = 64;
const MAX_TRASH_METADATA_BYTES: u64 = 1024 * 1024;

static TRASH_ITEM_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static ACTIVE_TRASH_TRANSACTIONS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn active_trash_transactions() -> &'static Mutex<HashSet<String>> {
    ACTIVE_TRASH_TRANSACTIONS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn is_active_trash_transaction(item_id: &str) -> bool {
    let guard = match active_trash_transactions().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.contains(item_id)
}

#[derive(Debug)]
struct ActiveTrashTransaction {
    item_id: String,
}

impl ActiveTrashTransaction {
    fn enter(item_id: &str) -> Self {
        let mut guard = match active_trash_transactions().lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.insert(item_id.to_owned());
        Self {
            item_id: item_id.to_owned(),
        }
    }
}

impl Drop for ActiveTrashTransaction {
    fn drop(&mut self) {
        let mut guard = match active_trash_transactions().lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.remove(&self.item_id);
    }
}

struct PreparedTrashMove {
    _tx_guard: ActiveTrashTransaction,
    dirs: TrashDirectories,
    from_parent: Dir,
    from_leaf: String,
    from_owned: Vec<String>,
    from_relative: String,
    meta_file_name: String,
    metadata: TrashItemMetadata,
}

fn cleanup_failed_trash_move(
    dirs: &TrashDirectories,
    from_parent: &Dir,
    from_leaf: &str,
    id: &TrashItemId,
    meta_file_name: &str,
) {
    match dirs.items_dir.symlink_metadata(id.as_str()) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let _ = remove_regular_entry_in_dir(&dirs.meta_dir, meta_file_name, id.as_str());
            sync_dir_handle(&dirs.meta_dir);
        }
        Ok(_) => {
            if from_parent.symlink_metadata(from_leaf).is_ok()
                && remove_regular_entry_in_dir(&dirs.items_dir, id.as_str(), id.as_str()).is_ok()
            {
                sync_dir_handle(&dirs.items_dir);
                let _ = remove_regular_entry_in_dir(&dirs.meta_dir, meta_file_name, id.as_str());
                sync_dir_handle(&dirs.meta_dir);
            }
        }
        Err(_) => {}
    }
}

#[derive(Debug)]
pub(crate) struct TrashDirectories {
    items_dir: Dir,
    meta_dir: Dir,
}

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

impl TrashDirectories {
    fn meta_file_name(id: &TrashItemId) -> String {
        format!("{}.json", id.as_str())
    }

    fn item_segments(id: &TrashItemId) -> Vec<String> {
        vec![
            INTERNAL_TRASH_DIR_NAME.to_owned(),
            TRASH_ITEMS_SUBDIR.to_owned(),
            id.as_str().to_owned(),
        ]
    }
}

fn owned_segments(segments: &[&str]) -> Vec<String> {
    segments
        .iter()
        .map(|segment| (*segment).to_owned())
        .collect()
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

fn read_trash_metadata_file(
    meta_dir: &Dir,
    file_name: &str,
    expected_id: &str,
) -> Result<TrashItemMetadata, ZeexError> {
    let file = open_regular_file_read(meta_dir, file_name, expected_id)?;
    let mut raw_bytes = Vec::new();
    file.take(MAX_TRASH_METADATA_BYTES.saturating_add(1))
        .read_to_end(&mut raw_bytes)
        .map_err(|error| map_io_error(expected_id, &error))?;
    if u64::try_from(raw_bytes.len()).is_ok_and(|len| len > MAX_TRASH_METADATA_BYTES) {
        return Err(ZeexError::Internal {
            detail: format!("trash metadata file exceeds size limit for {expected_id}"),
        });
    }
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

fn cleanup_created_parents(created_parents: &[CreatedParentDir]) {
    for created in created_parents.iter().rev() {
        let _ = created.parent_dir.remove_dir(&created.name);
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
            dirs.items_dir.symlink_metadata(id.as_str()),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        );
        let meta_file_name = TrashDirectories::meta_file_name(&id);
        let meta_missing = matches!(
            dirs.meta_dir.symlink_metadata(&meta_file_name),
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
    fn ensure_trash_directories(&self) -> Result<TrashDirectories, ZeexError> {
        let trash_root = ensure_regular_subdir(
            self.root_dir(),
            INTERNAL_TRASH_DIR_NAME,
            INTERNAL_TRASH_DIR_NAME,
            "internal trash path is not a regular directory",
        )?;
        let items_reported = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_ITEMS_SUBDIR}");
        let meta_reported = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_META_SUBDIR}");
        let items_dir = ensure_regular_subdir(
            &trash_root,
            TRASH_ITEMS_SUBDIR,
            &items_reported,
            "internal trash path is not a regular directory",
        )?;
        let meta_dir = ensure_regular_subdir(
            &trash_root,
            TRASH_META_SUBDIR,
            &meta_reported,
            "internal trash path is not a regular directory",
        )?;
        Ok(TrashDirectories {
            items_dir,
            meta_dir,
        })
    }

    fn existing_trash_directories(&self) -> Result<Option<TrashDirectories>, ZeexError> {
        let Some(trash_root) = inspect_regular_subdir(
            self.root_dir(),
            INTERNAL_TRASH_DIR_NAME,
            INTERNAL_TRASH_DIR_NAME,
            "internal trash path is not a regular directory",
        )?
        else {
            return Ok(None);
        };
        let items_reported = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_ITEMS_SUBDIR}");
        let meta_reported = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_META_SUBDIR}");
        let Some(items_dir) = inspect_regular_subdir(
            &trash_root,
            TRASH_ITEMS_SUBDIR,
            &items_reported,
            "internal trash path is not a regular directory",
        )?
        else {
            return Ok(None);
        };
        let Some(meta_dir) = inspect_regular_subdir(
            &trash_root,
            TRASH_META_SUBDIR,
            &meta_reported,
            "internal trash path is not a regular directory",
        )?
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
        meta_dir: &Dir,
        meta_file_name: &str,
        metadata: &TrashItemMetadata,
    ) -> Result<(), ZeexError> {
        let encoded = serde_json::to_vec_pretty(metadata).map_err(|error| ZeexError::Internal {
            detail: format!("failed to serialize trash metadata: {error}"),
        })?;
        let mut cursor = encoded.as_slice();
        let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];
        let _ = self.atomic_write_into_dir(
            meta_dir,
            meta_file_name,
            metadata.id.as_str(),
            &mut cursor,
            &mut buffer,
            PublishMode::CreateNewOnly,
        )?;
        Ok(())
    }

    fn prepare_trash_metadata(
        &self,
        validated: &ValidatedPath,
        reason: TrashReason,
    ) -> Result<PreparedTrashMove, ZeexError> {
        let fresh = self.ensure_owned_non_root(validated)?;
        let from_segments = parse_non_root_segments(fresh.relative_path())?;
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

        let dirs = self.ensure_trash_directories()?;
        let (id, deleted_unix_secs) = allocate_trash_item_id(&dirs)?;
        let meta_file_name = TrashDirectories::meta_file_name(&id);
        let from_owned = owned_segments(&from_segments);

        let metadata = TrashItemMetadata {
            id: id.clone(),
            original_relative_path: fresh.relative_path().to_owned(),
            original_name,
            kind,
            size_bytes,
            deleted_unix_secs,
            reason,
        };

        let tx_guard = ActiveTrashTransaction::enter(id.as_str());
        self.write_trash_metadata_atomically(&dirs.meta_dir, &meta_file_name, &metadata)?;

        Ok(PreparedTrashMove {
            _tx_guard: tx_guard,
            dirs,
            from_parent,
            from_leaf,
            from_owned,
            from_relative: fresh.relative_path().to_owned(),
            meta_file_name,
            metadata,
        })
    }

    fn commit_trash_move(
        &self,
        prepared: PreparedTrashMove,
    ) -> Result<TrashItemMetadata, ZeexError> {
        let to_owned = TrashDirectories::item_segments(&prepared.metadata.id);
        let from_target = ConfinedEntryTarget {
            parent_dir: &prepared.from_parent,
            leaf: &prepared.from_leaf,
            segments: &prepared.from_owned,
            reported_path: &prepared.from_relative,
        };
        let to_target = ConfinedEntryTarget {
            parent_dir: &prepared.dirs.items_dir,
            leaf: prepared.metadata.id.as_str(),
            segments: &to_owned,
            reported_path: prepared.metadata.id.as_str(),
        };

        if let Err(move_error) = self.move_entry_between_dirs(&from_target, &to_target) {
            cleanup_failed_trash_move(
                &prepared.dirs,
                &prepared.from_parent,
                &prepared.from_leaf,
                &prepared.metadata.id,
                &prepared.meta_file_name,
            );
            return Err(move_error);
        }

        Ok(prepared.metadata)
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

        self.move_entry_between_dirs(&from_target, &to_target)?;
        let _ = dirs
            .meta_dir
            .remove_file(TrashDirectories::meta_file_name(&trashed.id));
        sync_dir_handle(&dirs.meta_dir);
        Ok(())
    }

    fn ensure_missing_parents_for_restore(
        &self,
        parent_segments: &[&str],
        reported_target: &str,
    ) -> Result<(Dir, Vec<CreatedParentDir>), ZeexError> {
        let mut current_dir = clone_dir(self.root_dir(), reported_target)?;
        let mut created_parents = Vec::new();

        for segment in parent_segments {
            match current_dir.symlink_metadata(segment) {
                Ok(meta) => {
                    if is_symlink_or_reparse_point(&meta) {
                        cleanup_created_parents(&created_parents);
                        return Err(ZeexError::InvalidPath {
                            path: reported_target.to_owned(),
                            reason: String::from(
                                "path escapes storage root through symlink or mount",
                            ),
                        });
                    }
                    if !meta.is_dir() {
                        cleanup_created_parents(&created_parents);
                        return Err(ZeexError::InvalidPath {
                            path: reported_target.to_owned(),
                            reason: String::from("parent path component is not a directory"),
                        });
                    }
                    current_dir = match open_regular_subdir(
                        &current_dir,
                        segment,
                        reported_target,
                        "parent path component is not a directory",
                    ) {
                        Ok(dir) => dir,
                        Err(error) => {
                            cleanup_created_parents(&created_parents);
                            return Err(error);
                        }
                    };
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    if let Err(create_error) = current_dir.create_dir(segment) {
                        cleanup_created_parents(&created_parents);
                        return Err(map_io_error(reported_target, &create_error));
                    }
                    let cleanup_parent = match clone_dir(&current_dir, reported_target) {
                        Ok(dir) => dir,
                        Err(clone_error) => {
                            let _ = current_dir.remove_dir(segment);
                            cleanup_created_parents(&created_parents);
                            return Err(clone_error);
                        }
                    };
                    let next_dir = match open_regular_subdir(
                        &current_dir,
                        segment,
                        reported_target,
                        "parent path component is not a directory",
                    ) {
                        Ok(dir) => dir,
                        Err(open_error) => {
                            let _ = current_dir.remove_dir(segment);
                            cleanup_created_parents(&created_parents);
                            return Err(open_error);
                        }
                    };
                    created_parents.push(CreatedParentDir {
                        parent_dir: cleanup_parent,
                        name: (*segment).to_owned(),
                    });
                    current_dir = next_dir;
                }
                Err(error) => {
                    cleanup_created_parents(&created_parents);
                    return Err(map_io_error(reported_target, &error));
                }
            }
        }

        Ok((current_dir, created_parents))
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

    pub fn get_trash_item(&self, item_id: &TrashItemId) -> Result<TrashItemMetadata, ZeexError> {
        TrashItemId::validate_str(item_id.as_str())?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        };
        let meta_file_name = TrashDirectories::meta_file_name(item_id);
        let metadata = read_trash_metadata_file(&dirs.meta_dir, &meta_file_name, item_id.as_str())?;
        match dirs.items_dir.symlink_metadata(item_id.as_str()) {
            Ok(payload_meta) => {
                if is_symlink_or_reparse_point(&payload_meta) {
                    return Err(ZeexError::InvalidPath {
                        path: item_id.as_str().to_owned(),
                        reason: String::from("path escapes storage root through symlink or mount"),
                    });
                }
                Ok(metadata)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !is_active_trash_transaction(item_id.as_str()) {
                    let _ = remove_regular_entry_in_dir(
                        &dirs.meta_dir,
                        &meta_file_name,
                        item_id.as_str(),
                    );
                    sync_dir_handle(&dirs.meta_dir);
                }
                Err(ZeexError::NotFound {
                    path: item_id.as_str().to_owned(),
                })
            }
            Err(error) => Err(map_io_error(item_id.as_str(), &error)),
        }
    }

    pub fn list_trash(&self) -> Result<Vec<TrashItemMetadata>, ZeexError> {
        let Some(dirs) = self.existing_trash_directories()? else {
            return Ok(Vec::new());
        };

        let mut items = Vec::new();
        let mut orphan_meta_files: Vec<(String, String)> = Vec::new();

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
                let entry_meta = dirs
                    .meta_dir
                    .symlink_metadata(&file_name)
                    .map_err(|error| map_io_error(INTERNAL_TRASH_DIR_NAME, &error))?;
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
                let metadata = read_trash_metadata_file(&dirs.meta_dir, &file_name, expected_id)?;
                match dirs.items_dir.symlink_metadata(expected_id) {
                    Ok(payload_meta) => {
                        if is_symlink_or_reparse_point(&payload_meta) {
                            return Err(ZeexError::InvalidPath {
                                path: format!(
                                    "{INTERNAL_TRASH_DIR_NAME}/{TRASH_ITEMS_SUBDIR}/{expected_id}"
                                ),
                                reason: String::from(
                                    "internal trash path escapes storage root through symlink or mount",
                                ),
                            });
                        }
                        items.push(metadata);
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        if !is_active_trash_transaction(expected_id) {
                            let orphan_id = expected_id.to_owned();
                            orphan_meta_files.push((file_name, orphan_id));
                        }
                    }
                    Err(error) => return Err(map_io_error(expected_id, &error)),
                }
            }
        }

        if !orphan_meta_files.is_empty() {
            for (file_name, item_id) in orphan_meta_files {
                let _ = remove_regular_entry_in_dir(&dirs.meta_dir, &file_name, &item_id);
            }
            sync_dir_handle(&dirs.meta_dir);
        }

        items.sort_by(|left, right| {
            right
                .deleted_unix_secs
                .cmp(&left.deleted_unix_secs)
                .then_with(|| right.id.as_str().cmp(left.id.as_str()))
        });

        Ok(items)
    }

    fn move_trash_payload_and_delete_meta(
        &self,
        dirs: &TrashDirectories,
        item_id: &TrashItemId,
        meta_file_name: &str,
        to_target: &ConfinedEntryTarget<'_>,
    ) -> Result<(), ZeexError> {
        let from_owned = TrashDirectories::item_segments(item_id);
        let from_target = ConfinedEntryTarget {
            parent_dir: &dirs.items_dir,
            leaf: item_id.as_str(),
            segments: &from_owned,
            reported_path: item_id.as_str(),
        };
        self.move_entry_between_dirs(&from_target, to_target)?;
        match dirs.meta_dir.remove_file(meta_file_name) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(meta_error) => return Err(map_io_error(item_id.as_str(), &meta_error)),
        }
        sync_dir_handle(&dirs.meta_dir);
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
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        };

        let meta_file_name = TrashDirectories::meta_file_name(item_id);
        let item = read_trash_metadata_file(&dirs.meta_dir, &meta_file_name, item_id.as_str())?;
        let payload_meta = match dirs.items_dir.symlink_metadata(item_id.as_str()) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !is_active_trash_transaction(item_id.as_str()) {
                    let _ = remove_regular_entry_in_dir(
                        &dirs.meta_dir,
                        &meta_file_name,
                        item_id.as_str(),
                    );
                    sync_dir_handle(&dirs.meta_dir);
                }
                return Err(ZeexError::NotFound {
                    path: item_id.as_str().to_owned(),
                });
            }
            Err(error) => return Err(map_io_error(item_id.as_str(), &error)),
        };
        if is_symlink_or_reparse_point(&payload_meta) {
            return Err(ZeexError::InvalidPath {
                path: item_id.as_str().to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }

        let target = self.resolve_non_root(&item.original_relative_path)?;
        let target_segments = parse_non_root_segments(target.relative_path())?;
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
                    self.restore_conflicting_trash_item(item, &context, resolution)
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
                let replaced = self.move_to_trash(
                    context.target.relative_path(),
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
                        let _ = self.rollback_trashed_entry(&replaced);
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
                    let _ = self.rollback_trashed_entry(&replaced);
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

    pub fn delete_trash_item_permanently(&self, item_id: &TrashItemId) -> Result<(), ZeexError> {
        TrashItemId::validate_str(item_id.as_str())?;
        let Some(dirs) = self.existing_trash_directories()? else {
            return Err(ZeexError::NotFound {
                path: item_id.as_str().to_owned(),
            });
        };

        let meta_file_name = TrashDirectories::meta_file_name(item_id);
        let _ = read_trash_metadata_file(&dirs.meta_dir, &meta_file_name, item_id.as_str())?;

        match dirs.items_dir.symlink_metadata(item_id.as_str()) {
            Ok(_) => {
                remove_regular_entry_in_dir(&dirs.items_dir, item_id.as_str(), item_id.as_str())?;
                sync_dir_handle(&dirs.items_dir);
                remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, item_id.as_str())?;
                sync_dir_handle(&dirs.meta_dir);
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if is_active_trash_transaction(item_id.as_str()) {
                    return Err(ZeexError::NotFound {
                        path: item_id.as_str().to_owned(),
                    });
                }
                remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, item_id.as_str())?;
                sync_dir_handle(&dirs.meta_dir);
                Ok(())
            }
            Err(error) => Err(map_io_error(item_id.as_str(), &error)),
        }
    }

    pub fn empty_trash(&self) -> Result<u64, ZeexError> {
        let Some(dirs) = self.existing_trash_directories()? else {
            return Ok(0);
        };

        let items = self.list_trash()?;
        let mut removed_count: u64 = 0;

        for item in items {
            let meta_file_name = TrashDirectories::meta_file_name(&item.id);
            remove_regular_entry_in_dir(&dirs.items_dir, item.id.as_str(), item.id.as_str())?;
            sync_dir_handle(&dirs.items_dir);
            remove_regular_entry_in_dir(&dirs.meta_dir, &meta_file_name, item.id.as_str())?;
            sync_dir_handle(&dirs.meta_dir);
            removed_count = removed_count.saturating_add(1);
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

        let removed_extra_payloads = !remaining_payload_names.is_empty();
        for entry_name in remaining_payload_names {
            remove_regular_entry_in_dir(&dirs.items_dir, &entry_name, INTERNAL_TRASH_DIR_NAME)?;
        }
        if removed_extra_payloads {
            sync_dir_handle(&dirs.items_dir);
        }

        Ok(removed_count)
    }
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
    static TRASH_UNIT_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TrashUnitTempDir {
        path: PathBuf,
    }

    impl TrashUnitTempDir {
        fn create(label: &str) -> Result<Self, Box<dyn Error>> {
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let repo_root = manifest_dir
                .parent()
                .and_then(Path::parent)
                .ok_or("failed to resolve workspace root")?;
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let seq = TRASH_UNIT_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = repo_root.join("temp").join(format!(
                "zeex-trash-unit-{label}-{}-{nanos}-{seq}",
                process::id()
            ));
            fs::create_dir_all(&path)?;
            Ok(Self { path })
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TrashUnitTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn write_ahead_trash_transaction_persists_metadata_before_payload_move_and_cleans_up_on_failure()
    -> TestResult {
        let temp = TrashUnitTempDir::create("write-ahead-tx")?;
        let root = StorageRoot::new(temp.path())?;

        let alpha = root.resolve_non_root("alpha.txt")?;
        root.atomic_write_bytes(&alpha, b"write-ahead-payload")?;

        let prepared = root.prepare_trash_metadata(&alpha, TrashReason::Deleted)?;
        let item_id = prepared.metadata.id.clone();
        let meta_path = root
            .internal_trash_dir()
            .join(TRASH_META_SUBDIR)
            .join(TrashDirectories::meta_file_name(&item_id));
        let payload_path = root
            .internal_trash_dir()
            .join(TRASH_ITEMS_SUBDIR)
            .join(item_id.as_str());

        assert!(meta_path.is_file());
        assert!(!payload_path.exists());
        assert_eq!(fs::read(alpha.resolved_path())?, b"write-ahead-payload");
        let parsed_meta: TrashItemMetadata = serde_json::from_slice(&fs::read(&meta_path)?)?;
        assert_eq!(parsed_meta, prepared.metadata);

        assert_eq!(root.list_trash()?, Vec::new());
        assert!(meta_path.is_file());
        assert!(matches!(
            root.get_trash_item(&item_id),
            Err(ZeexError::NotFound { .. })
        ));
        assert!(meta_path.is_file());

        let committed = root.commit_trash_move(prepared)?;
        assert_eq!(committed.id, item_id);
        assert!(meta_path.is_file());
        assert!(payload_path.is_file());
        assert!(!alpha.resolved_path().exists());
        assert_eq!(root.list_trash()?, vec![committed]);

        let vanish = root.resolve_non_root("vanish.txt")?;
        root.atomic_write_bytes(&vanish, b"gone-before-move")?;
        let prepared_vanish = root.prepare_trash_metadata(&vanish, TrashReason::Deleted)?;
        let vanish_id = prepared_vanish.metadata.id.clone();
        let vanish_meta_path = root
            .internal_trash_dir()
            .join(TRASH_META_SUBDIR)
            .join(TrashDirectories::meta_file_name(&vanish_id));
        assert!(vanish_meta_path.is_file());

        fs::remove_file(vanish.resolved_path())?;
        let commit_result = root.commit_trash_move(prepared_vanish);
        assert!(matches!(commit_result, Err(ZeexError::NotFound { .. })));
        assert!(!vanish_meta_path.exists());
        assert!(
            !root
                .internal_trash_dir()
                .join(TRASH_ITEMS_SUBDIR)
                .join(vanish_id.as_str())
                .exists()
        );
        Ok(())
    }
}
