use std::io::{self, Write};

use cap_std::fs::{Dir, OpenOptions as CapOpenOptions};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contracts::ZeexError;
use crate::fs::atomic::{PublishMode, StageDirGuard, TransferDurability, stream_copy_cancellable};
use crate::fs::confined::{
    is_case_only_same_entry, is_segment_path_same_or_descendant, is_symlink_or_reparse_point,
    open_confined_dir_owned, open_parent_for_segments, open_regular_file_read,
    open_regular_file_read_after_check, open_regular_subdir, remove_entry_in_dir, sync_dir_handle,
};
use crate::fs::error::{is_cross_device_error, map_io_error};
use crate::fs::metadata::{StorageEntryMetadata, metadata_for_entry_in_dir};
use crate::fs::path::{StorageRoot, ValidatedPath, parse_non_root_segments, validate_entry_name};
use crate::fs::{INTERNAL_TEMP_DIR_NAME, TRANSFER_COPY_BUFFER_BYTES};
use crate::transfer::{ActiveTransferHandle, TransferStepError};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CopyReport {
    pub source_relative_path: String,
    pub destination_relative_path: String,
    pub files_copied: u64,
    pub directories_created: u64,
    pub bytes_copied: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MoveReport {
    pub source_relative_path: String,
    pub destination_relative_path: String,
    pub used_streaming_fallback: bool,
    pub files_moved: u64,
    pub directories_created: u64,
    pub bytes_moved: u64,
}

struct CopyDirectoryProgress<'a> {
    files_copied: u64,
    directories_created: u64,
    bytes_copied: u64,
    work_stack: Vec<CopyWorkItem>,
    buffer: &'a mut [u8],
    durability: TransferDurability,
    progress: Option<&'a ActiveTransferHandle>,
}

struct CopyWorkItem {
    source_segments: Vec<String>,
    source_relative: String,
    stage_segments: Vec<String>,
    dest_segments: Vec<String>,
    dest_relative: String,
}

pub(crate) fn ensure_target_slot_available(
    parent_dir: &Dir,
    leaf: &str,
    reported_path: &str,
    allow_existing_same_entry: bool,
) -> Result<(), ZeexError> {
    match parent_dir.symlink_metadata(leaf) {
        Ok(meta) => {
            if is_symlink_or_reparse_point(&meta) {
                return Err(ZeexError::InvalidPath {
                    path: reported_path.to_owned(),
                    reason: String::from("path escapes storage root through symlink or mount"),
                });
            }
            if !allow_existing_same_entry {
                return Err(ZeexError::AlreadyExists {
                    path: reported_path.to_owned(),
                });
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(map_io_error(reported_path, &error)),
    }
}

pub(crate) struct ConfinedEntryTarget<'a> {
    pub(crate) parent_dir: &'a Dir,
    pub(crate) leaf: &'a str,
    pub(crate) segments: &'a [String],
    pub(crate) reported_path: &'a str,
}

#[derive(Debug)]
pub(crate) enum ConfinedMoveError {
    SourceIntact(ZeexError),
    DestinationPublished(ZeexError),
}

impl ConfinedMoveError {
    pub(crate) fn into_error(self) -> ZeexError {
        match self {
            Self::SourceIntact(error) | Self::DestinationPublished(error) => error,
        }
    }
}

#[cfg(test)]
thread_local! {
    static FORCE_CROSS_DEVICE_MOVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
#[derive(Debug)]
pub(crate) struct ScopedForceCrossDeviceMoveGuard {
    previous: bool,
}

#[cfg(test)]
impl ScopedForceCrossDeviceMoveGuard {
    pub(crate) fn enable() -> Self {
        let previous = FORCE_CROSS_DEVICE_MOVE.with(|flag| flag.replace(true));
        Self { previous }
    }
}

#[cfg(test)]
impl Drop for ScopedForceCrossDeviceMoveGuard {
    fn drop(&mut self) {
        FORCE_CROSS_DEVICE_MOVE.with(|flag| flag.set(self.previous));
    }
}

#[cfg(test)]
pub(crate) fn is_cross_device_move_forced() -> bool {
    FORCE_CROSS_DEVICE_MOVE.with(std::cell::Cell::get)
}

impl StorageRoot {
    pub fn create_file(&self, relative_path: &str) -> Result<StorageEntryMetadata, ZeexError> {
        let segments = parse_non_root_segments(relative_path)?;
        let canonical_relative = segments.join("/");
        self.ensure_writable_target(&segments, &canonical_relative, "create file")?;
        let (parent_dir, leaf) =
            open_parent_for_segments(self.root_dir(), &segments, &canonical_relative)?;

        ensure_target_slot_available(&parent_dir, &leaf, &canonical_relative, false)?;

        let mut options = CapOpenOptions::new();
        options.write(true).create_new(true);
        let file = parent_dir
            .open_with(&leaf, &options)
            .map_err(|error| map_io_error(&canonical_relative, &error))?;
        drop(file);

        metadata_for_entry_in_dir(&parent_dir, &leaf, &canonical_relative)
    }

    pub fn create_directory(&self, relative_path: &str) -> Result<StorageEntryMetadata, ZeexError> {
        let segments = parse_non_root_segments(relative_path)?;
        let canonical_relative = segments.join("/");
        self.ensure_writable_target(&segments, &canonical_relative, "create directory")?;
        let (parent_dir, leaf) =
            open_parent_for_segments(self.root_dir(), &segments, &canonical_relative)?;

        ensure_target_slot_available(&parent_dir, &leaf, &canonical_relative, false)?;

        parent_dir
            .create_dir(&leaf)
            .map_err(|error| map_io_error(&canonical_relative, &error))?;

        metadata_for_entry_in_dir(&parent_dir, &leaf, &canonical_relative)
    }

    pub fn rename_entry(
        &self,
        from_relative: &str,
        to_relative: &str,
    ) -> Result<StorageEntryMetadata, ZeexError> {
        let from_segments = parse_non_root_segments(from_relative)?;
        let to_segments = parse_non_root_segments(to_relative)?;
        let from_canonical_rel = from_segments.join("/");
        let to_canonical_rel = to_segments.join("/");
        self.ensure_writable_existing_entry(&from_segments, &from_canonical_rel, "rename")?;
        self.ensure_writable_target(&to_segments, &to_canonical_rel, "rename")?;

        let (from_parent, from_leaf) =
            open_parent_for_segments(self.root_dir(), &from_segments, &from_canonical_rel)?;
        let from_meta = from_parent
            .symlink_metadata(&from_leaf)
            .map_err(|error| map_io_error(&from_canonical_rel, &error))?;
        if is_symlink_or_reparse_point(&from_meta) {
            return Err(ZeexError::InvalidPath {
                path: from_canonical_rel,
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }

        let (to_parent, to_leaf) =
            open_parent_for_segments(self.root_dir(), &to_segments, &to_canonical_rel)?;

        let case_only_same = is_case_only_same_entry(&from_segments, &to_segments, &from_parent);

        if from_meta.is_dir()
            && is_segment_path_same_or_descendant(
                self.root_dir(),
                &from_segments,
                &to_segments,
                &to_canonical_rel,
            )?
            && !case_only_same
        {
            return Err(ZeexError::InvalidPath {
                path: to_canonical_rel,
                reason: String::from("cannot rename a directory into itself or its descendant"),
            });
        }

        ensure_target_slot_available(&to_parent, &to_leaf, &to_canonical_rel, case_only_same)?;

        from_parent
            .rename(&from_leaf, &to_parent, &to_leaf)
            .map_err(|error| map_io_error(&to_canonical_rel, &error))?;
        sync_dir_handle(&to_parent, &to_canonical_rel)?;
        sync_dir_handle(&from_parent, &from_canonical_rel)?;

        metadata_for_entry_in_dir(&to_parent, &to_leaf, &to_canonical_rel)
    }

    pub fn copy_entry(
        &self,
        from_relative: &str,
        to_relative: &str,
    ) -> Result<CopyReport, ZeexError> {
        let from = self.resolve_non_root(from_relative)?;
        let to = self.resolve_non_root(to_relative)?;
        self.copy_validated_entry(&from, &to)
    }

    pub fn move_entry(
        &self,
        from_relative: &str,
        to_relative: &str,
    ) -> Result<MoveReport, ZeexError> {
        let from = self.resolve_non_root(from_relative)?;
        let to = self.resolve_non_root(to_relative)?;
        let from_segments = parse_non_root_segments(from.relative_path())?;
        let to_segments = parse_non_root_segments(to.relative_path())?;
        self.ensure_writable_existing_entry(&from_segments, from.relative_path(), "move")?;
        self.ensure_writable_target(&to_segments, to.relative_path(), "move")?;

        let (from_parent, from_leaf) =
            open_parent_for_segments(self.root_dir(), &from_segments, from.relative_path())?;
        let from_meta = from_parent
            .symlink_metadata(&from_leaf)
            .map_err(|error| map_io_error(from.relative_path(), &error))?;
        if is_symlink_or_reparse_point(&from_meta) {
            return Err(ZeexError::InvalidPath {
                path: from.relative_path().to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            });
        }

        let (to_parent, to_leaf) =
            open_parent_for_segments(self.root_dir(), &to_segments, to.relative_path())?;

        let case_only_same = is_case_only_same_entry(&from_segments, &to_segments, &from_parent);

        if from_meta.is_dir()
            && is_segment_path_same_or_descendant(
                self.root_dir(),
                &from_segments,
                &to_segments,
                to.relative_path(),
            )?
            && !case_only_same
        {
            return Err(ZeexError::InvalidPath {
                path: to.relative_path().to_owned(),
                reason: String::from("cannot move a directory into itself or its descendant"),
            });
        }

        ensure_target_slot_available(&to_parent, &to_leaf, to.relative_path(), case_only_same)?;

        #[cfg(test)]
        if is_cross_device_move_forced() {
            drop(from_parent);
            drop(to_parent);
            return self.move_via_streaming_fallback(&from, &to);
        }

        match from_parent.rename(&from_leaf, &to_parent, &to_leaf) {
            Ok(()) => {
                sync_dir_handle(&to_parent, to.relative_path())?;
                sync_dir_handle(&from_parent, from.relative_path())?;
                let (files_moved, bytes_moved) = if from_meta.is_file() {
                    (1, from_meta.len())
                } else {
                    (0, 0)
                };
                Ok(MoveReport {
                    source_relative_path: from.relative_path().to_owned(),
                    destination_relative_path: to.relative_path().to_owned(),
                    used_streaming_fallback: false,
                    files_moved,
                    directories_created: 0,
                    bytes_moved,
                })
            }
            Err(error) if is_cross_device_error(&error) => {
                drop(from_parent);
                drop(to_parent);
                self.move_via_streaming_fallback(&from, &to)
            }
            Err(error) => Err(map_io_error(to.relative_path(), &error)),
        }
    }

    pub(crate) fn copy_validated_entry(
        &self,
        from: &ValidatedPath,
        to: &ValidatedPath,
    ) -> Result<CopyReport, ZeexError> {
        let mut buffer = vec![0_u8; TRANSFER_COPY_BUFFER_BYTES];
        match self.copy_validated_entry_cancellable(
            from,
            to,
            &mut buffer,
            TransferDurability::BestEffortCopy,
            None,
        ) {
            Ok(report) => Ok(report),
            Err(TransferStepError::Error(error)) => Err(error),
            Err(TransferStepError::Cancelled) => Err(ZeexError::Internal {
                detail: String::from("copy unexpectedly cancelled without handle"),
            }),
        }
    }

    pub(crate) fn copy_validated_entry_cancellable(
        &self,
        from: &ValidatedPath,
        to: &ValidatedPath,
        buffer: &mut [u8],
        durability: TransferDurability,
        progress: Option<&ActiveTransferHandle>,
    ) -> Result<CopyReport, TransferStepError> {
        let fresh_from = self.ensure_owned_non_root(from)?;
        let fresh_to = self.ensure_owned_non_root(to)?;
        let from_segments = parse_non_root_segments(fresh_from.relative_path())?;
        let to_segments = parse_non_root_segments(fresh_to.relative_path())?;
        self.ensure_writable_target(&to_segments, fresh_to.relative_path(), "copy")?;

        let (from_parent, from_leaf) =
            open_parent_for_segments(self.root_dir(), &from_segments, fresh_from.relative_path())?;
        let from_meta = from_parent
            .symlink_metadata(&from_leaf)
            .map_err(|error| map_io_error(fresh_from.relative_path(), &error))?;
        if is_symlink_or_reparse_point(&from_meta) {
            return Err(ZeexError::InvalidPath {
                path: fresh_from.relative_path().to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            }
            .into());
        }

        let (to_parent, to_leaf) =
            open_parent_for_segments(self.root_dir(), &to_segments, fresh_to.relative_path())?;

        if from_meta.is_dir()
            && is_segment_path_same_or_descendant(
                self.root_dir(),
                &from_segments,
                &to_segments,
                fresh_to.relative_path(),
            )?
        {
            return Err(ZeexError::InvalidPath {
                path: fresh_to.relative_path().to_owned(),
                reason: String::from("cannot copy a directory into itself or its descendant"),
            }
            .into());
        }

        ensure_target_slot_available(&to_parent, &to_leaf, fresh_to.relative_path(), false)?;

        if from_meta.is_file() {
            let mut source_file = open_regular_file_read_after_check(
                &from_parent,
                &from_leaf,
                fresh_from.relative_path(),
            )?;
            let bytes_copied = self.copy_stream_into_dir_cancellable(
                &to_parent,
                &to_leaf,
                fresh_to.relative_path(),
                &mut source_file,
                Some(from_meta.len()),
                buffer,
                PublishMode::CreateNewOnly,
                durability,
                true,
                None,
                progress,
            )?;
            if let Some(handle) = progress {
                handle.add_completed_entries(1);
            }
            return Ok(CopyReport {
                source_relative_path: fresh_from.relative_path().to_owned(),
                destination_relative_path: fresh_to.relative_path().to_owned(),
                files_copied: 1,
                directories_created: 0,
                bytes_copied,
            });
        }

        if from_meta.is_dir() {
            let _ = open_regular_subdir(
                &from_parent,
                &from_leaf,
                fresh_from.relative_path(),
                "source path is not a directory",
            )?;
            drop(from_parent);
            drop(to_parent);
            let source_owned: Vec<String> = from_segments
                .iter()
                .map(|segment| (*segment).to_owned())
                .collect();
            let dest_owned: Vec<String> = to_segments
                .iter()
                .map(|segment| (*segment).to_owned())
                .collect();
            return self.copy_directory_staged_cancellable(
                &source_owned,
                fresh_from.relative_path(),
                &dest_owned,
                fresh_to.relative_path(),
                buffer,
                durability,
                progress,
            );
        }

        Err(ZeexError::InvalidPath {
            path: fresh_from.relative_path().to_owned(),
            reason: String::from("unsupported filesystem entry type for copy"),
        }
        .into())
    }

    pub(crate) fn stage_directory_tree(
        &self,
        source_segments: Vec<String>,
        source_relative: &str,
        dest_segments: Vec<String>,
        dest_relative: &str,
        buffer: &mut [u8],
    ) -> Result<(StageDirGuard, CopyReport), ZeexError> {
        match self.stage_directory_tree_cancellable(
            source_segments,
            source_relative,
            dest_segments,
            dest_relative,
            buffer,
            TransferDurability::DurableMove,
            None,
        ) {
            Ok(result) => Ok(result),
            Err(TransferStepError::Error(error)) => Err(error),
            Err(TransferStepError::Cancelled) => Err(ZeexError::Internal {
                detail: String::from("stage directory unexpectedly cancelled without handle"),
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn stage_directory_tree_cancellable(
        &self,
        source_segments: Vec<String>,
        source_relative: &str,
        dest_segments: Vec<String>,
        dest_relative: &str,
        buffer: &mut [u8],
        durability: TransferDurability,
        progress: Option<&ActiveTransferHandle>,
    ) -> Result<(StageDirGuard, CopyReport), TransferStepError> {
        let stage_guard = self.create_unique_staging_dir()?;
        let mut dir_progress = CopyDirectoryProgress {
            files_copied: 0,
            directories_created: 1,
            bytes_copied: 0,
            work_stack: vec![CopyWorkItem {
                source_segments,
                source_relative: source_relative.to_owned(),
                stage_segments: Vec::new(),
                dest_segments,
                dest_relative: dest_relative.to_owned(),
            }],
            buffer,
            durability,
            progress,
        };

        {
            let stage_root = stage_guard.open_dir()?;
            let skip_dir = stage_guard.dir_name().to_owned();
            let skip_lock = stage_guard.lock_file_name().to_owned();
            while let Some(item) = dir_progress.work_stack.pop() {
                if dir_progress
                    .progress
                    .is_some_and(ActiveTransferHandle::is_cancelled)
                {
                    return Err(TransferStepError::Cancelled);
                }
                self.copy_directory_children_into_stage(
                    &stage_root,
                    &item,
                    &skip_dir,
                    &skip_lock,
                    &mut dir_progress,
                )?;
            }
            sync_dir_handle(&stage_root, dest_relative)?;
        }
        sync_dir_handle(stage_guard.temp_dir(), INTERNAL_TEMP_DIR_NAME)?;

        Ok((
            stage_guard,
            CopyReport {
                source_relative_path: source_relative.to_owned(),
                destination_relative_path: dest_relative.to_owned(),
                files_copied: dir_progress.files_copied,
                directories_created: dir_progress.directories_created,
                bytes_copied: dir_progress.bytes_copied,
            },
        ))
    }

    fn publish_staged_directory(
        &self,
        stage_guard: &mut StageDirGuard,
        source_segments: &[String],
        dest_segments: &[String],
        dest_relative: &str,
    ) -> Result<(), ZeexError> {
        let source_refs: Vec<&str> = source_segments.iter().map(String::as_str).collect();
        let dest_refs: Vec<&str> = dest_segments.iter().map(String::as_str).collect();
        if is_segment_path_same_or_descendant(
            self.root_dir(),
            &source_refs,
            &dest_refs,
            dest_relative,
        )? {
            return Err(ZeexError::InvalidPath {
                path: dest_relative.to_owned(),
                reason: String::from("cannot copy a directory into itself or its descendant"),
            });
        }

        let (publish_parent, publish_leaf) =
            open_parent_for_segments(self.root_dir(), &dest_refs, dest_relative)?;
        stage_guard.publish_new(&publish_parent, &publish_leaf, dest_relative)
    }

    fn copy_directory_staged(
        &self,
        source_segments: &[String],
        source_relative: &str,
        dest_segments: &[String],
        dest_relative: &str,
        buffer: &mut [u8],
    ) -> Result<CopyReport, ZeexError> {
        match self.copy_directory_staged_cancellable(
            source_segments,
            source_relative,
            dest_segments,
            dest_relative,
            buffer,
            TransferDurability::DurableMove,
            None,
        ) {
            Ok(report) => Ok(report),
            Err(TransferStepError::Error(error)) => Err(error),
            Err(TransferStepError::Cancelled) => Err(ZeexError::Internal {
                detail: String::from("directory copy unexpectedly cancelled without handle"),
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn copy_directory_staged_cancellable(
        &self,
        source_segments: &[String],
        source_relative: &str,
        dest_segments: &[String],
        dest_relative: &str,
        buffer: &mut [u8],
        durability: TransferDurability,
        progress: Option<&ActiveTransferHandle>,
    ) -> Result<CopyReport, TransferStepError> {
        let (mut stage_guard, report) = self.stage_directory_tree_cancellable(
            source_segments.to_vec(),
            source_relative,
            dest_segments.to_vec(),
            dest_relative,
            buffer,
            durability,
            progress,
        )?;
        if progress.is_some_and(ActiveTransferHandle::is_cancelled) {
            return Err(TransferStepError::Cancelled);
        }
        self.publish_staged_directory(
            &mut stage_guard,
            source_segments,
            dest_segments,
            dest_relative,
        )?;
        Ok(report)
    }

    #[allow(clippy::too_many_arguments)]
    fn copy_regular_file_into_stage(
        source_dir: &Dir,
        stage_dir: &Dir,
        entry_name: &str,
        child_source_relative: &str,
        child_dest_relative: &str,
        buffer: &mut [u8],
        durability: TransferDurability,
        progress: Option<&ActiveTransferHandle>,
    ) -> Result<u64, TransferStepError> {
        let mut source_file =
            open_regular_file_read_after_check(source_dir, entry_name, child_source_relative)?;
        let mut options = CapOpenOptions::new();
        options.write(true).create_new(true);
        let mut staged_file = stage_dir
            .open_with(entry_name, &options)
            .map_err(|error| map_io_error(child_dest_relative, &error))?;
        let written = stream_copy_cancellable(
            &mut source_file,
            &mut staged_file,
            buffer,
            child_dest_relative,
            progress,
        )?;
        staged_file
            .flush()
            .map_err(|error| map_io_error(child_dest_relative, &error))?;
        if durability == TransferDurability::DurableMove {
            staged_file
                .sync_all()
                .map_err(|error| map_io_error(child_dest_relative, &error))?;
        }
        drop(staged_file);
        drop(source_file);
        Ok(written)
    }

    fn is_active_stage_entry(
        source_segments: &[String],
        entry_name: &str,
        active_stage_dir: &str,
        active_stage_lock: &str,
    ) -> bool {
        source_segments.len() == 1
            && source_segments
                .first()
                .is_some_and(|seg| seg.eq_ignore_ascii_case(INTERNAL_TEMP_DIR_NAME))
            && (entry_name == active_stage_dir || entry_name == active_stage_lock)
    }

    fn stage_child_directory(
        &self,
        stage_dir: &Dir,
        item: &CopyWorkItem,
        entry_name: &str,
        child_source_relative: String,
        child_dest_relative: String,
        progress: &mut CopyDirectoryProgress<'_>,
    ) -> Result<(), TransferStepError> {
        let mut child_source_segments = item.source_segments.clone();
        child_source_segments.push(entry_name.to_owned());
        let mut child_stage_segments = item.stage_segments.clone();
        child_stage_segments.push(entry_name.to_owned());
        let mut child_dest_segments = item.dest_segments.clone();
        child_dest_segments.push(entry_name.to_owned());

        let source_refs: Vec<&str> = child_source_segments.iter().map(String::as_str).collect();
        let dest_refs: Vec<&str> = child_dest_segments.iter().map(String::as_str).collect();
        if is_segment_path_same_or_descendant(
            self.root_dir(),
            &source_refs,
            &dest_refs,
            &child_source_relative,
        )? {
            return Err(ZeexError::InvalidPath {
                path: child_source_relative,
                reason: String::from("symlink cycle or recursive containment detected during copy"),
            }
            .into());
        }

        stage_dir
            .create_dir(entry_name)
            .map_err(|error| map_io_error(&child_dest_relative, &error))?;
        progress.directories_created = progress.directories_created.saturating_add(1);
        progress.work_stack.push(CopyWorkItem {
            source_segments: child_source_segments,
            source_relative: child_source_relative,
            stage_segments: child_stage_segments,
            dest_segments: child_dest_segments,
            dest_relative: child_dest_relative,
        });
        Ok(())
    }

    fn copy_directory_children_into_stage(
        &self,
        stage_root: &Dir,
        item: &CopyWorkItem,
        active_stage_dir: &str,
        active_stage_lock: &str,
        progress: &mut CopyDirectoryProgress<'_>,
    ) -> Result<(), TransferStepError> {
        let source_dir = open_confined_dir_owned(
            self.root_dir(),
            &item.source_segments,
            &item.source_relative,
            "source path is not a directory",
        )?;
        let stage_dir = open_confined_dir_owned(
            stage_root,
            &item.stage_segments,
            &item.dest_relative,
            "destination path is not a directory",
        )?;

        let entries = source_dir
            .entries()
            .map_err(|error| map_io_error(&item.source_relative, &error))?;
        for entry_result in entries {
            if progress
                .progress
                .is_some_and(ActiveTransferHandle::is_cancelled)
            {
                return Err(TransferStepError::Cancelled);
            }
            let entry =
                entry_result.map_err(|error| map_io_error(&item.source_relative, &error))?;
            let entry_name =
                entry
                    .file_name()
                    .into_string()
                    .map_err(|_| ZeexError::InvalidPath {
                        path: item.source_relative.clone(),
                        reason: String::from("directory contains an entry with a non-UTF-8 name"),
                    })?;
            validate_entry_name(&entry_name)?;
            if Self::is_active_stage_entry(
                &item.source_segments,
                &entry_name,
                active_stage_dir,
                active_stage_lock,
            ) {
                continue;
            }

            let child_source_relative = format!("{}/{entry_name}", item.source_relative);
            let child_dest_relative = format!("{}/{entry_name}", item.dest_relative);

            let child_meta = source_dir
                .symlink_metadata(&entry_name)
                .map_err(|error| map_io_error(&child_source_relative, &error))?;
            if is_symlink_or_reparse_point(&child_meta) {
                return Err(ZeexError::InvalidPath {
                    path: child_source_relative,
                    reason: String::from("path escapes storage root through symlink or mount"),
                }
                .into());
            }

            if child_meta.is_file() {
                if let Some(handle) = progress.progress {
                    handle.set_active_item(Some(entry_name.clone()));
                }
                let written = Self::copy_regular_file_into_stage(
                    &source_dir,
                    &stage_dir,
                    &entry_name,
                    &child_source_relative,
                    &child_dest_relative,
                    progress.buffer,
                    progress.durability,
                    progress.progress,
                )?;
                progress.files_copied = progress.files_copied.saturating_add(1);
                progress.bytes_copied = progress.bytes_copied.saturating_add(written);
                if let Some(handle) = progress.progress {
                    handle.add_completed_entries(1);
                }
            } else if child_meta.is_dir() {
                self.stage_child_directory(
                    &stage_dir,
                    item,
                    &entry_name,
                    child_source_relative,
                    child_dest_relative,
                    progress,
                )?;
            } else {
                return Err(ZeexError::InvalidPath {
                    path: child_source_relative,
                    reason: String::from("unsupported filesystem entry type for copy"),
                }
                .into());
            }
        }
        sync_dir_handle(&stage_dir, &item.dest_relative)?;
        Ok(())
    }

    pub(crate) fn move_via_streaming_fallback(
        &self,
        from: &ValidatedPath,
        to: &ValidatedPath,
    ) -> Result<MoveReport, ZeexError> {
        let mut buffer = vec![0_u8; TRANSFER_COPY_BUFFER_BYTES];
        match self.move_via_streaming_fallback_cancellable(from, to, &mut buffer, None) {
            Ok(report) => Ok(report),
            Err(TransferStepError::Error(error)) => Err(error),
            Err(TransferStepError::Cancelled) => Err(ZeexError::Internal {
                detail: String::from("move unexpectedly cancelled without handle"),
            }),
        }
    }

    pub(crate) fn move_via_streaming_fallback_cancellable(
        &self,
        from: &ValidatedPath,
        to: &ValidatedPath,
        buffer: &mut [u8],
        progress: Option<&ActiveTransferHandle>,
    ) -> Result<MoveReport, TransferStepError> {
        let fresh_from = self.ensure_owned_non_root(from)?;
        let fresh_to = self.ensure_owned_non_root(to)?;
        let from_segments = parse_non_root_segments(fresh_from.relative_path())?;
        let to_segments = parse_non_root_segments(fresh_to.relative_path())?;
        self.ensure_writable_existing_entry(&from_segments, fresh_from.relative_path(), "move")?;
        self.ensure_writable_target(&to_segments, fresh_to.relative_path(), "move")?;

        let (from_parent, from_leaf) =
            open_parent_for_segments(self.root_dir(), &from_segments, fresh_from.relative_path())?;
        let from_meta = from_parent
            .symlink_metadata(&from_leaf)
            .map_err(|error| map_io_error(fresh_from.relative_path(), &error))?;
        if is_symlink_or_reparse_point(&from_meta) {
            return Err(ZeexError::InvalidPath {
                path: fresh_from.relative_path().to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            }
            .into());
        }
        let from_is_file = from_meta.is_file();
        drop(from_parent);

        let report = self.copy_validated_entry_cancellable(
            &fresh_from,
            &fresh_to,
            buffer,
            TransferDurability::DurableMove,
            progress,
        )?;

        let (to_parent, to_leaf) =
            open_parent_for_segments(self.root_dir(), &to_segments, fresh_to.relative_path())?;
        let dest_meta = to_parent
            .symlink_metadata(&to_leaf)
            .map_err(|error| map_io_error(fresh_to.relative_path(), &error))?;
        if from_is_file && dest_meta.len() != report.bytes_copied {
            return Err(ZeexError::Internal {
                detail: format!(
                    "destination size verification failed after streaming move of {}",
                    fresh_to.relative_path()
                ),
            }
            .into());
        }
        drop(to_parent);

        let (remove_parent, remove_leaf) =
            open_parent_for_segments(self.root_dir(), &from_segments, fresh_from.relative_path())?;
        remove_entry_in_dir(&remove_parent, &remove_leaf, fresh_from.relative_path())?;
        sync_dir_handle(&remove_parent, fresh_from.relative_path())?;

        Ok(MoveReport {
            source_relative_path: report.source_relative_path,
            destination_relative_path: report.destination_relative_path,
            used_streaming_fallback: true,
            files_moved: report.files_copied,
            directories_created: report.directories_created,
            bytes_moved: report.bytes_copied,
        })
    }

    fn move_entry_between_dirs_fallback(
        &self,
        from: &ConfinedEntryTarget<'_>,
        to: &ConfinedEntryTarget<'_>,
        from_meta: &cap_std::fs::Metadata,
    ) -> Result<(), ConfinedMoveError> {
        let mut buffer = vec![0_u8; TRANSFER_COPY_BUFFER_BYTES];
        if from_meta.is_file() {
            let mut source_file =
                open_regular_file_read(from.parent_dir, from.leaf, from.reported_path)
                    .map_err(ConfinedMoveError::SourceIntact)?;
            let bytes_copied = self
                .atomic_write_into_dir(
                    to.parent_dir,
                    to.leaf,
                    to.reported_path,
                    &mut source_file,
                    &mut buffer,
                    PublishMode::CreateNewOnly,
                )
                .map_err(ConfinedMoveError::SourceIntact)?;
            drop(source_file);
            let dest_meta = to
                .parent_dir
                .symlink_metadata(to.leaf)
                .map_err(|meta_error| {
                    ConfinedMoveError::SourceIntact(map_io_error(to.reported_path, &meta_error))
                })?;
            if dest_meta.len() != bytes_copied {
                return Err(ConfinedMoveError::SourceIntact(ZeexError::Internal {
                    detail: format!(
                        "destination size verification failed after cross-device move to {}",
                        to.reported_path
                    ),
                }));
            }
            remove_entry_in_dir(from.parent_dir, from.leaf, from.reported_path)
                .map_err(ConfinedMoveError::DestinationPublished)?;
            sync_dir_handle(from.parent_dir, from.reported_path)
                .map_err(ConfinedMoveError::DestinationPublished)?;
            Ok(())
        } else if from_meta.is_dir() {
            let _ = open_regular_subdir(
                from.parent_dir,
                from.leaf,
                from.reported_path,
                "source path is not a directory",
            )
            .map_err(ConfinedMoveError::SourceIntact)?;
            let _ = self
                .copy_directory_staged(
                    from.segments,
                    from.reported_path,
                    to.segments,
                    to.reported_path,
                    &mut buffer,
                )
                .map_err(ConfinedMoveError::SourceIntact)?;
            remove_entry_in_dir(from.parent_dir, from.leaf, from.reported_path)
                .map_err(ConfinedMoveError::DestinationPublished)?;
            sync_dir_handle(from.parent_dir, from.reported_path)
                .map_err(ConfinedMoveError::DestinationPublished)?;
            Ok(())
        } else {
            Err(ConfinedMoveError::SourceIntact(ZeexError::InvalidPath {
                path: from.reported_path.to_owned(),
                reason: String::from("unsupported filesystem entry type for cross-device move"),
            }))
        }
    }

    pub(crate) fn move_entry_between_dirs(
        &self,
        from: &ConfinedEntryTarget<'_>,
        to: &ConfinedEntryTarget<'_>,
    ) -> Result<(), ConfinedMoveError> {
        let from_meta = from
            .parent_dir
            .symlink_metadata(from.leaf)
            .map_err(|error| {
                ConfinedMoveError::SourceIntact(map_io_error(from.reported_path, &error))
            })?;
        if is_symlink_or_reparse_point(&from_meta) {
            return Err(ConfinedMoveError::SourceIntact(ZeexError::InvalidPath {
                path: from.reported_path.to_owned(),
                reason: String::from("path escapes storage root through symlink or mount"),
            }));
        }

        ensure_target_slot_available(to.parent_dir, to.leaf, to.reported_path, false)
            .map_err(ConfinedMoveError::SourceIntact)?;

        #[cfg(test)]
        if is_cross_device_move_forced() {
            return self.move_entry_between_dirs_fallback(from, to, &from_meta);
        }

        match from.parent_dir.rename(from.leaf, to.parent_dir, to.leaf) {
            Ok(()) => {
                sync_dir_handle(to.parent_dir, to.reported_path)
                    .map_err(ConfinedMoveError::DestinationPublished)?;
                sync_dir_handle(from.parent_dir, from.reported_path)
                    .map_err(ConfinedMoveError::DestinationPublished)?;
                Ok(())
            }
            Err(error) if is_cross_device_error(&error) => {
                self.move_entry_between_dirs_fallback(from, to, &from_meta)
            }
            Err(error) => Err(ConfinedMoveError::SourceIntact(map_io_error(
                to.reported_path,
                &error,
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::fs::STREAM_COPY_BUFFER_BYTES;

    use super::*;

    type TestResult = Result<(), Box<dyn Error>>;
    static UNIT_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct UnitTempDir {
        path: PathBuf,
    }

    impl UnitTempDir {
        fn create(label: &str) -> Result<Self, Box<dyn Error>> {
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let repo_root = manifest_dir
                .parent()
                .and_then(Path::parent)
                .ok_or("failed to resolve workspace root")?;
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let seq = UNIT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = repo_root.join("temp").join(format!(
                "zeex-fs-unit-{label}-{}-{nanos}-{seq}",
                process::id()
            ));
            fs::create_dir_all(&path)?;
            Ok(Self { path })
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for UnitTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn streaming_move_fallback_moves_files_and_nested_directories_and_removes_source() -> TestResult
    {
        let temp_dir = UnitTempDir::create("streaming-move-fallback")?;
        let root = StorageRoot::new(temp_dir.path())?;

        let file_src = root.resolve_non_root("source.bin")?;
        let payload = vec![0x5A_u8; STREAM_COPY_BUFFER_BYTES * 3 + 137];
        root.atomic_write_bytes(&file_src, &payload)?;

        let file_dst = root.resolve_non_root("moved.bin")?;
        let file_report = root.move_via_streaming_fallback(&file_src, &file_dst)?;
        assert!(file_report.used_streaming_fallback);
        assert_eq!(file_report.files_moved, 1);
        assert_eq!(file_report.bytes_moved, u64::try_from(payload.len())?);
        assert!(!file_src.resolved_path().exists());
        assert_eq!(fs::read(file_dst.resolved_path())?, payload);

        root.create_directory("tree")?;
        root.create_directory("tree/nested")?;
        let leaf = root.resolve_non_root("tree/nested/note.txt")?;
        root.atomic_write_bytes(&leaf, b"cross-device-payload")?;

        let dir_src = root.resolve_non_root("tree")?;
        let dir_dst = root.resolve_non_root("tree_moved")?;
        let dir_report = root.move_via_streaming_fallback(&dir_src, &dir_dst)?;
        assert!(dir_report.used_streaming_fallback);
        assert_eq!(dir_report.files_moved, 1);
        assert_eq!(dir_report.directories_created, 2);
        assert_eq!(dir_report.bytes_moved, 20);
        assert!(!dir_src.resolved_path().exists());
        let moved_leaf = root.resolve_non_root("tree_moved/nested/note.txt")?;
        assert_eq!(
            fs::read(moved_leaf.resolved_path())?,
            b"cross-device-payload"
        );

        Ok(())
    }

    #[test]
    fn cross_device_error_classifier_recognizes_standard_and_os_errors() {
        let err = io::Error::from(io::ErrorKind::CrossesDevices);
        assert!(is_cross_device_error(&err));
        let other = io::Error::from(io::ErrorKind::NotFound);
        assert!(!is_cross_device_error(&other));
        #[cfg(unix)]
        {
            assert!(is_cross_device_error(&io::Error::from_raw_os_error(18)));
            assert!(!is_cross_device_error(&io::Error::from_raw_os_error(2)));
        }
        #[cfg(windows)]
        {
            assert!(is_cross_device_error(&io::Error::from_raw_os_error(17)));
            assert!(!is_cross_device_error(&io::Error::from_raw_os_error(2)));
        }
    }

    fn create_unit_escape_dir_link(
        link_path: &Path,
        target_dir: &Path,
    ) -> Result<(), Box<dyn Error>> {
        #[cfg(windows)]
        {
            let output = process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(link_path)
                .arg(target_dir)
                .output()?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(format!("failed to create NTFS junction: {stderr}").into());
            }
            Ok(())
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(target_dir, link_path)?;
            Ok(())
        }
    }

    struct RemoveUnitLinkOnDrop(PathBuf);

    impl Drop for RemoveUnitLinkOnDrop {
        fn drop(&mut self) {
            if fs::remove_dir(&self.0).is_err() {
                let _ = fs::remove_file(&self.0);
            }
        }
    }

    fn count_entries(dir: &Path) -> Result<usize, Box<dyn Error>> {
        if !dir.exists() {
            return Ok(0);
        }
        let mut count = 0;
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_name() == crate::fs::STAGING_COORD_LOCK_FILE_NAME {
                continue;
            }
            count += 1;
        }
        Ok(count)
    }

    #[test]
    fn staged_directory_copy_keeps_destination_absent_until_publish_and_protects_active_stage()
    -> TestResult {
        let temp_dir = UnitTempDir::create("staged-dir-publish")?;
        let root = StorageRoot::new(temp_dir.path())?;

        root.create_directory("src_dir")?;
        root.create_directory("src_dir/sub")?;
        let large_payload = vec![0x3C_u8; STREAM_COPY_BUFFER_BYTES * 2 + 73];
        let payload_path = root.resolve_non_root("src_dir/sub/payload.bin")?;
        root.atomic_write_bytes(&payload_path, &large_payload)?;
        let readme_path = root.resolve_non_root("src_dir/readme.txt")?;
        root.atomic_write_bytes(&readme_path, b"staged-copy-readme")?;

        let source_segments = vec![String::from("src_dir")];
        let dest_segments = vec![String::from("dst_dir")];
        let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];

        let (mut stage_guard, report) = root.stage_directory_tree(
            source_segments.clone(),
            "src_dir",
            dest_segments.clone(),
            "dst_dir",
            &mut buffer,
        )?;

        assert_eq!(report.files_copied, 2);
        assert_eq!(report.directories_created, 2);
        assert_eq!(
            report.bytes_copied,
            u64::try_from(large_payload.len() + b"staged-copy-readme".len())?
        );

        let dst_abs = temp_dir.path().join("dst_dir");
        assert!(!dst_abs.exists());
        let staged_abs = root.internal_temp_dir().join(stage_guard.dir_name());
        assert!(staged_abs.is_dir());
        assert_eq!(
            fs::read(staged_abs.join("sub").join("payload.bin"))?,
            large_payload
        );
        assert_eq!(root.cleanup_stale_staging()?, 0);
        assert!(staged_abs.is_dir());

        root.publish_staged_directory(
            &mut stage_guard,
            &source_segments,
            &dest_segments,
            "dst_dir",
        )?;
        drop(stage_guard);

        assert!(dst_abs.is_dir());
        assert_eq!(
            fs::read(dst_abs.join("sub").join("payload.bin"))?,
            large_payload
        );
        assert_eq!(fs::read(dst_abs.join("readme.txt"))?, b"staged-copy-readme");
        assert_eq!(count_entries(&root.internal_temp_dir())?, 0);
        Ok(())
    }

    #[test]
    fn staged_directory_publish_rejects_parent_swap_and_cleans_up_stage_dir() -> TestResult {
        let temp_dir = UnitTempDir::create("staged-parent-swap")?;
        let storage_dir = temp_dir.path().join("storage");
        let outside_dir = temp_dir.path().join("outside");
        fs::create_dir_all(&storage_dir)?;
        fs::create_dir_all(&outside_dir)?;

        let root = StorageRoot::new(&storage_dir)?;
        root.create_directory("src_tree")?;
        let leaf = root.resolve_non_root("src_tree/item.txt")?;
        root.atomic_write_bytes(&leaf, b"confined-content")?;
        root.create_directory("safe")?;

        let source_segments = vec![String::from("src_tree")];
        let dest_segments = vec![String::from("safe"), String::from("published")];
        let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];

        let (mut stage_guard, _) = root.stage_directory_tree(
            source_segments.clone(),
            "src_tree",
            dest_segments.clone(),
            "safe/published",
            &mut buffer,
        )?;

        let safe_path = storage_dir.join("safe");
        let saved_path = storage_dir.join("saved");
        fs::rename(&safe_path, &saved_path)?;
        create_unit_escape_dir_link(&safe_path, &outside_dir)?;
        let _link_guard = RemoveUnitLinkOnDrop(safe_path);

        let publish_result = root.publish_staged_directory(
            &mut stage_guard,
            &source_segments,
            &dest_segments,
            "safe/published",
        );
        drop(stage_guard);

        assert!(matches!(publish_result, Err(ZeexError::InvalidPath { .. })));
        assert!(!outside_dir.join("published").exists());
        assert!(!saved_path.join("published").exists());
        assert_eq!(count_entries(&root.internal_temp_dir())?, 0);
        Ok(())
    }

    #[test]
    fn streaming_move_fallback_leaves_destination_absent_and_source_intact_on_mid_tree_failure()
    -> TestResult {
        let temp_dir = UnitTempDir::create("streaming-move-mid-failure")?;
        let storage_dir = temp_dir.path().join("storage");
        let outside_dir = temp_dir.path().join("outside");
        fs::create_dir_all(&storage_dir)?;
        fs::create_dir_all(&outside_dir)?;

        let root = StorageRoot::new(&storage_dir)?;
        root.create_directory("src_move")?;
        root.create_directory("src_move/good")?;
        root.create_directory("src_move/bad")?;
        let payload = vec![0x6D_u8; STREAM_COPY_BUFFER_BYTES + 19];
        let good_file = root.resolve_non_root("src_move/good/keep.bin")?;
        root.atomic_write_bytes(&good_file, &payload)?;

        let link_path = storage_dir.join("src_move").join("bad").join("escape");
        create_unit_escape_dir_link(&link_path, &outside_dir)?;
        let _link_guard = RemoveUnitLinkOnDrop(link_path);

        let src = root.resolve_non_root("src_move")?;
        let dst = root.resolve_non_root("dst_move")?;
        let move_result = root.move_via_streaming_fallback(&src, &dst);

        assert!(matches!(move_result, Err(ZeexError::InvalidPath { .. })));
        assert!(!storage_dir.join("dst_move").exists());
        assert_eq!(fs::read(good_file.resolved_path())?, payload);
        assert_eq!(count_entries(&root.internal_temp_dir())?, 0);
        Ok(())
    }

    #[test]
    fn directory_sync_failure_during_stage_prevents_publish_and_cleans_stage_dir() -> TestResult {
        use crate::fs::confined::ScopedDirSyncFaultGuard;

        let temp_dir = UnitTempDir::create("stage-dir-sync-failure")?;
        let root = StorageRoot::new(temp_dir.path())?;

        root.create_directory("src_dir")?;
        root.create_directory("src_dir/nested")?;
        let leaf = root.resolve_non_root("src_dir/nested/data.bin")?;
        root.atomic_write_bytes(&leaf, b"staged-sync-payload")?;

        let sync_fault = ScopedDirSyncFaultGuard::install(|reported_path| {
            if reported_path == "dst_dir/nested" {
                Some(io::Error::other("simulated staged directory sync failure"))
            } else {
                None
            }
        });

        let copy_result = root.copy_entry("src_dir", "dst_dir");
        drop(sync_fault);

        assert!(matches!(copy_result, Err(ZeexError::Internal { .. })));
        assert!(!temp_dir.path().join("dst_dir").exists());
        assert_eq!(count_entries(&root.internal_temp_dir())?, 0);
        assert_eq!(fs::read(leaf.resolved_path())?, b"staged-sync-payload");
        Ok(())
    }

    #[test]
    fn destination_dir_sync_failure_prevents_fallback_source_deletion_for_file_and_directory()
    -> TestResult {
        use crate::fs::confined::ScopedDirSyncFaultGuard;

        let temp_dir = UnitTempDir::create("fallback-dest-sync-failure")?;
        let root = StorageRoot::new(temp_dir.path())?;

        let src_file = root.resolve_non_root("src_file.bin")?;
        root.atomic_write_bytes(&src_file, b"keep-file-source")?;
        let dst_file = root.resolve_non_root("dst_file.bin")?;

        let file_sync_fault = ScopedDirSyncFaultGuard::install(|reported_path| {
            if reported_path == "dst_file.bin" {
                Some(io::Error::other("simulated file destination sync failure"))
            } else {
                None
            }
        });
        let file_move_result = root.move_via_streaming_fallback(&src_file, &dst_file);
        drop(file_sync_fault);

        assert!(matches!(file_move_result, Err(ZeexError::Internal { .. })));
        assert_eq!(fs::read(src_file.resolved_path())?, b"keep-file-source");

        root.create_directory("src_tree")?;
        root.create_directory("src_tree/sub")?;
        let tree_leaf = root.resolve_non_root("src_tree/sub/payload.bin")?;
        root.atomic_write_bytes(&tree_leaf, b"keep-dir-source")?;

        let src_tree = root.resolve_non_root("src_tree")?;
        let dst_tree = root.resolve_non_root("dst_tree")?;
        let dst_tree_abs = temp_dir.path().join("dst_tree");

        let dir_sync_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
            if reported_path == "dst_tree" && dst_tree_abs.exists() {
                Some(io::Error::other(
                    "simulated directory publish parent sync failure",
                ))
            } else {
                None
            }
        });
        let dir_move_result = root.move_via_streaming_fallback(&src_tree, &dst_tree);
        drop(dir_sync_fault);

        assert!(matches!(dir_move_result, Err(ZeexError::Internal { .. })));
        assert_eq!(fs::read(tree_leaf.resolved_path())?, b"keep-dir-source");
        Ok(())
    }

    #[test]
    fn partial_source_removal_failure_preserves_published_destination_in_fallback_move()
    -> TestResult {
        use crate::fs::confined::ScopedRemoveEntryFaultGuard;

        let temp_dir = UnitTempDir::create("fallback-partial-source-removal")?;
        let root = StorageRoot::new(temp_dir.path())?;

        root.create_directory("src_partial")?;
        root.create_directory("src_partial/a")?;
        root.create_directory("src_partial/b")?;
        let first = root.resolve_non_root("src_partial/a/first.txt")?;
        let second = root.resolve_non_root("src_partial/b/second.txt")?;
        root.atomic_write_bytes(&first, b"first-bytes")?;
        root.atomic_write_bytes(&second, b"second-bytes")?;

        let force_exdev = ScopedForceCrossDeviceMoveGuard::enable();
        let mut removed_files = 0_usize;
        let remove_fault = ScopedRemoveEntryFaultGuard::install(move |entry_name| {
            if entry_name == "first.txt" || entry_name == "second.txt" {
                if removed_files >= 1 {
                    return Some(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "simulated mid-cleanup permission denied",
                    ));
                }
                removed_files = removed_files.saturating_add(1);
            }
            None
        });

        let move_result = root.move_entry("src_partial", "dst_partial");
        drop(remove_fault);
        drop(force_exdev);

        assert!(move_result.is_err());
        assert!(temp_dir.path().join("src_partial").is_dir());
        let remaining_source_files = usize::from(first.resolved_path().exists())
            + usize::from(second.resolved_path().exists());
        assert_eq!(remaining_source_files, 1);

        let dst_first = root.resolve_non_root("dst_partial/a/first.txt")?;
        let dst_second = root.resolve_non_root("dst_partial/b/second.txt")?;
        assert_eq!(fs::read(dst_first.resolved_path())?, b"first-bytes");
        assert_eq!(fs::read(dst_second.resolved_path())?, b"second-bytes");
        Ok(())
    }
}
