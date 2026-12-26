use std::collections::BTreeSet;
use std::mem;

use crate::contracts::{ConflictResolution, ContextAction, SessionId, ZeexError};
use crate::fs::cross_volume::{copy_entries_across_volumes, move_entries_across_volumes};
use crate::fs::{
    MountedVolumeSpec, StorageEntryMetadata, StorageRoot, VolumeId, VolumeSyncDiff,
    validate_entry_name,
};
use crate::session::manager::SessionManager;
use crate::session::state::{
    collect_parent_directories, join_relative_path, parent_of_relative_path,
};
use crate::session::types::{
    ClipboardMode, FsChangeEvent, FsChangeKind, SessionClipboard, SessionEvent,
};
use crate::session::validation::{
    heal_directory_path, is_existing_child_entry, is_existing_directory,
    validate_existing_directory,
};
use crate::trash::{
    BatchTransferOutcome, ConflictActionInput, RestoreOutcome, TransferEntryOutcome, TransferItem,
    TrashItemId, TrashItemMetadata, TrashReason,
};

struct TransferMutationPaths {
    source_paths: Vec<String>,
    source_parents: Vec<String>,
    destination_paths: Vec<String>,
    destination_parents: Vec<String>,
}

fn collect_transfer_mutation_paths_by_side(
    entries: &[TransferEntryOutcome],
) -> TransferMutationPaths {
    let mut source_paths = Vec::new();
    let mut source_parents = BTreeSet::new();
    let mut dest_paths = Vec::new();
    let mut dest_parents = BTreeSet::new();

    for entry in entries {
        match entry {
            TransferEntryOutcome::Copied { report, .. } => {
                dest_parents.insert(parent_of_relative_path(&report.destination_relative_path));
                dest_paths.push(report.destination_relative_path.clone());
            }
            TransferEntryOutcome::Moved { report, .. } => {
                source_parents.insert(parent_of_relative_path(&report.source_relative_path));
                source_paths.push(report.source_relative_path.clone());
                dest_parents.insert(parent_of_relative_path(&report.destination_relative_path));
                dest_paths.push(report.destination_relative_path.clone());
            }
            TransferEntryOutcome::Skipped { .. } => {}
        }
    }

    TransferMutationPaths {
        source_paths,
        source_parents: source_parents.into_iter().collect(),
        destination_paths: dest_paths,
        destination_parents: dest_parents.into_iter().collect(),
    }
}

fn collect_transfer_mutation_paths(entries: &[TransferEntryOutcome]) -> (Vec<String>, Vec<String>) {
    let mutations = collect_transfer_mutation_paths_by_side(entries);
    let mut affected_paths =
        Vec::with_capacity(mutations.source_paths.len() + mutations.destination_paths.len());
    affected_paths.extend(mutations.source_paths);
    affected_paths.extend(mutations.destination_paths);
    let mut parents = BTreeSet::new();
    parents.extend(mutations.source_parents);
    parents.extend(mutations.destination_parents);
    (affected_paths, parents.into_iter().collect())
}

fn missing_ancestor_parents_for_restore(
    root: &StorageRoot,
    original_relative_path: &str,
) -> Vec<String> {
    let mut extra_parents = Vec::new();
    let parent_part = parent_of_relative_path(original_relative_path);
    if parent_part.is_empty() {
        return extra_parents;
    }

    let mut progressive = String::new();
    for segment in parent_part.split('/') {
        let parent_of_segment = progressive.clone();
        if !progressive.is_empty() {
            progressive.push('/');
        }
        progressive.push_str(segment);
        if !is_existing_directory(root, &progressive) {
            extra_parents.push(parent_of_segment);
        }
    }
    extra_parents
}

fn stamp_trash_volume(mut item: TrashItemMetadata, volume_id: &VolumeId) -> TrashItemMetadata {
    item.volume_id = volume_id.clone();
    item
}

impl SessionManager {
    pub fn sync_volumes(
        &mut self,
        specs: Vec<MountedVolumeSpec>,
    ) -> Result<VolumeSyncDiff, ZeexError> {
        let diff = self.volumes.sync_specs(specs)?;
        for removed_id in &diff.removed_ids {
            self.listings.forget_volume(removed_id);
        }
        if !diff.removed_ids.is_empty() {
            let primary_id = self.volumes.primary_id().clone();
            for session in self.sessions.values_mut() {
                let clear_clip = session.clipboard.as_ref().is_some_and(|clip| {
                    let clip_volume = clip.effective_volume_id(&primary_id);
                    !self.volumes.contains(&clip_volume)
                });
                if clear_clip {
                    session.clipboard = None;
                }
            }
        }
        self.reconcile_all_sessions();
        if diff.changed {
            let volumes = self.volumes.list_infos();
            for session in self.sessions.values_mut() {
                session.push_event(SessionEvent::VolumesChanged {
                    volumes: volumes.clone(),
                });
            }
        }
        Ok(diff)
    }

    pub(crate) fn publish_fs_change_in_volume(
        &mut self,
        origin_session_id: &SessionId,
        volume_id: &VolumeId,
        kind: FsChangeKind,
        affected_paths: Vec<String>,
        parent_directories: Vec<String>,
    ) {
        if affected_paths.is_empty() {
            return;
        }
        self.broadcast_fs_change_in_volume(
            origin_session_id,
            volume_id,
            kind,
            affected_paths,
            parent_directories,
        );
        self.reconcile_all_sessions();
    }

    fn execute_clipboard_transfer(
        source_volume_id: &VolumeId,
        dest_volume_id: &VolumeId,
        source_root: &StorageRoot,
        dest_root: &StorageRoot,
        mode: ClipboardMode,
        items: &[TransferItem],
        conflict_input: ConflictActionInput,
    ) -> Result<BatchTransferOutcome, ZeexError> {
        if source_volume_id == dest_volume_id {
            match mode {
                ClipboardMode::Copy => dest_root.copy_entries_with_conflicts(items, conflict_input),
                ClipboardMode::Cut => dest_root.move_entries_with_conflicts(items, conflict_input),
            }
        } else {
            match mode {
                ClipboardMode::Copy => {
                    copy_entries_across_volumes(source_root, dest_root, items, conflict_input)
                }
                ClipboardMode::Cut => {
                    move_entries_across_volumes(source_root, dest_root, items, conflict_input)
                }
            }
        }
    }

    fn publish_clipboard_transfer_effects(
        &mut self,
        session_id: &SessionId,
        source_volume_id: &VolumeId,
        dest_volume_id: &VolumeId,
        mode: ClipboardMode,
        completed_entries: &[TransferEntryOutcome],
    ) {
        let change_kind = match mode {
            ClipboardMode::Copy => FsChangeKind::Copied,
            ClipboardMode::Cut => FsChangeKind::Moved,
        };
        if source_volume_id == dest_volume_id {
            let (affected_paths, parent_directories) =
                collect_transfer_mutation_paths(completed_entries);
            self.publish_fs_change_in_volume(
                session_id,
                dest_volume_id,
                change_kind,
                affected_paths,
                parent_directories,
            );
        } else {
            let mutations = collect_transfer_mutation_paths_by_side(completed_entries);
            self.publish_fs_change_in_volume(
                session_id,
                dest_volume_id,
                change_kind,
                mutations.destination_paths,
                mutations.destination_parents,
            );
            self.publish_fs_change_in_volume(
                session_id,
                source_volume_id,
                change_kind,
                mutations.source_paths,
                mutations.source_parents,
            );
        }
    }

    pub fn paste_into_active_tab(
        &mut self,
        session_id: &SessionId,
        conflict_input: ConflictActionInput,
    ) -> Result<BatchTransferOutcome, ZeexError> {
        let (dest_volume_id, dest_dir, clipboard) = {
            let session = self.session(session_id)?;
            let active_tab = session.active_tab()?;
            let clipboard = session
                .clipboard
                .clone()
                .filter(|clip| !clip.is_empty())
                .ok_or_else(|| ZeexError::NotFound {
                    path: String::from("clipboard"),
                })?;
            (
                active_tab.volume_id.clone(),
                active_tab.current_path.clone(),
                clipboard,
            )
        };

        let source_volume_id = clipboard.effective_volume_id(self.volumes.primary_id());
        let source_root = self.volumes.require_root(&source_volume_id)?.clone();
        let dest_root = self.volumes.require_root(&dest_volume_id)?.clone();
        let validated_dest_dir = validate_existing_directory(&dest_root, &dest_dir)?;
        let mut items = Vec::with_capacity(clipboard.entries.len());
        for source_path in &clipboard.entries {
            let validated_source = source_root.resolve_non_root(source_path)?;
            let entry_name =
                validated_source
                    .file_name()
                    .ok_or_else(|| ZeexError::InvalidPath {
                        path: source_path.clone(),
                        reason: String::from("clipboard entry does not have an entry name"),
                    })?;
            let destination_relative = join_relative_path(&validated_dest_dir, entry_name);
            items.push(TransferItem::new(
                validated_source.relative_path().to_owned(),
                destination_relative,
            ));
        }

        let outcome = Self::execute_clipboard_transfer(
            &source_volume_id,
            &dest_volume_id,
            &source_root,
            &dest_root,
            clipboard.mode,
            &items,
            conflict_input,
        )?;

        let completed_entries = match &outcome {
            BatchTransferOutcome::Completed(report) => {
                if clipboard.mode == ClipboardMode::Cut {
                    self.session_mut(session_id)?.clipboard = None;
                }
                report.entries.as_slice()
            }
            BatchTransferOutcome::PendingConflict {
                completed,
                remaining,
                ..
            } => {
                let remaining_sources: Vec<String> = remaining
                    .iter()
                    .map(|item| item.source_relative_path.clone())
                    .collect();
                let clip_vol = self.volumes.persisted_volume_id(&source_volume_id);
                self.session_mut(session_id)?.clipboard = if remaining_sources.is_empty() {
                    None
                } else {
                    Some(SessionClipboard {
                        mode: clipboard.mode,
                        volume_id: clip_vol,
                        entries: remaining_sources,
                    })
                };
                completed.as_slice()
            }
        };

        self.publish_clipboard_transfer_effects(
            session_id,
            &source_volume_id,
            &dest_volume_id,
            clipboard.mode,
            completed_entries,
        );

        Ok(outcome)
    }

    pub fn create_file_in_active_tab(
        &mut self,
        session_id: &SessionId,
        name: &str,
    ) -> Result<StorageEntryMetadata, ZeexError> {
        validate_entry_name(name)?;
        let (volume_id, current_dir) = {
            let active = self.session(session_id)?.active_tab()?;
            (active.volume_id.clone(), active.current_path.clone())
        };
        let target_relative = join_relative_path(&current_dir, name);
        let metadata = self
            .volumes
            .require_root(&volume_id)?
            .create_file(&target_relative)?;
        let affected_paths = vec![metadata.relative_path.clone()];
        let parent_directories = collect_parent_directories(&affected_paths);
        self.broadcast_fs_change_in_volume(
            session_id,
            &volume_id,
            FsChangeKind::Created,
            affected_paths,
            parent_directories,
        );
        Ok(metadata)
    }

    pub fn create_directory_in_active_tab(
        &mut self,
        session_id: &SessionId,
        name: &str,
    ) -> Result<StorageEntryMetadata, ZeexError> {
        validate_entry_name(name)?;
        let (volume_id, current_dir) = {
            let active = self.session(session_id)?.active_tab()?;
            (active.volume_id.clone(), active.current_path.clone())
        };
        let target_relative = join_relative_path(&current_dir, name);
        let metadata = self
            .volumes
            .require_root(&volume_id)?
            .create_directory(&target_relative)?;
        let affected_paths = vec![metadata.relative_path.clone()];
        let parent_directories = collect_parent_directories(&affected_paths);
        self.broadcast_fs_change_in_volume(
            session_id,
            &volume_id,
            FsChangeKind::Created,
            affected_paths,
            parent_directories,
        );
        Ok(metadata)
    }

    pub fn rename_selected_in_active_tab(
        &mut self,
        session_id: &SessionId,
        new_name: &str,
    ) -> Result<StorageEntryMetadata, ZeexError> {
        let (volume_id, current_dir, from_relative) = {
            let active_tab = self.session(session_id)?.active_tab()?;
            if active_tab.selected_paths.len() != 1 {
                return Err(ZeexError::UnsupportedAction {
                    action: ContextAction::Rename,
                });
            }
            let selected = active_tab.selected_paths.iter().next().cloned().ok_or(
                ZeexError::UnsupportedAction {
                    action: ContextAction::Rename,
                },
            )?;
            (
                active_tab.volume_id.clone(),
                active_tab.current_path.clone(),
                selected,
            )
        };

        validate_entry_name(new_name)?;
        let to_relative = join_relative_path(&current_dir, new_name);
        let metadata = self
            .volumes
            .require_root(&volume_id)?
            .rename_entry(&from_relative, &to_relative)?;

        let affected_paths = vec![from_relative, metadata.relative_path.clone()];
        let parent_directories = collect_parent_directories(&affected_paths);
        self.publish_fs_change_in_volume(
            session_id,
            &volume_id,
            FsChangeKind::Renamed,
            affected_paths,
            parent_directories,
        );
        Ok(metadata)
    }

    pub fn delete_selected_to_trash(
        &mut self,
        session_id: &SessionId,
    ) -> Result<Vec<TrashItemMetadata>, ZeexError> {
        let (volume_id, selected): (VolumeId, Vec<String>) = {
            let active_tab = self.session(session_id)?.active_tab()?;
            if active_tab.selected_paths.is_empty() {
                return Err(ZeexError::UnsupportedAction {
                    action: ContextAction::Delete,
                });
            }
            (
                active_tab.volume_id.clone(),
                active_tab.selected_paths.iter().cloned().collect(),
            )
        };

        let selected_refs: Vec<&str> = selected.iter().map(String::as_str).collect();
        let trashed_items: Vec<TrashItemMetadata> = self
            .volumes
            .require_root(&volume_id)?
            .move_many_to_trash(&selected_refs, TrashReason::Deleted)?
            .into_iter()
            .map(|item| stamp_trash_volume(item, &volume_id))
            .collect();

        self.session_mut(session_id)?
            .active_tab_mut()?
            .selected_paths
            .clear();

        let affected_paths: Vec<String> = trashed_items
            .iter()
            .map(|item| item.original_relative_path.clone())
            .collect();
        let parent_directories = collect_parent_directories(&affected_paths);
        self.publish_fs_change_in_volume(
            session_id,
            &volume_id,
            FsChangeKind::MovedToTrash,
            affected_paths,
            parent_directories,
        );
        Ok(trashed_items)
    }

    pub fn find_trash_item_volume(&self, item_id: &TrashItemId) -> Result<VolumeId, ZeexError> {
        for volume_id in self.volumes.volume_ids() {
            let root = self.volumes.require_root(&volume_id)?;
            match root.get_trash_item(item_id) {
                Ok(_) => return Ok(volume_id),
                Err(ZeexError::NotFound { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        Err(ZeexError::NotFound {
            path: item_id.as_str().to_owned(),
        })
    }

    pub fn restore_from_trash(
        &mut self,
        session_id: &SessionId,
        item_id: &TrashItemId,
        resolution: Option<ConflictResolution>,
    ) -> Result<RestoreOutcome, ZeexError> {
        let _ = self.session(session_id)?;
        let volume_id = self.find_trash_item_volume(item_id)?;
        let root = self.volumes.require_root(&volume_id)?;
        let extra_parents = root.get_trash_item(item_id).map_or_else(
            |_| Vec::new(),
            |item| missing_ancestor_parents_for_restore(root, &item.original_relative_path),
        );

        let outcome = match root.restore_from_trash(item_id, resolution)? {
            RestoreOutcome::Restored {
                item,
                restored_relative_path,
                applied_policy,
                overwritten_trash_item_id,
            } => RestoreOutcome::Restored {
                item: stamp_trash_volume(item, &volume_id),
                restored_relative_path,
                applied_policy,
                overwritten_trash_item_id,
            },
            RestoreOutcome::Skipped {
                item,
                existing_relative_path,
            } => RestoreOutcome::Skipped {
                item: stamp_trash_volume(item, &volume_id),
                existing_relative_path,
            },
            RestoreOutcome::Conflict { prompt } => RestoreOutcome::Conflict { prompt },
        };

        if let RestoreOutcome::Restored {
            restored_relative_path,
            ..
        } = &outcome
        {
            let affected_paths = vec![restored_relative_path.clone()];
            let mut parent_dirs: BTreeSet<String> = collect_parent_directories(&affected_paths)
                .into_iter()
                .collect();
            for parent in extra_parents {
                parent_dirs.insert(parent);
            }
            self.publish_fs_change_in_volume(
                session_id,
                &volume_id,
                FsChangeKind::RestoredFromTrash,
                affected_paths,
                parent_dirs.into_iter().collect(),
            );
        }
        Ok(outcome)
    }

    fn broadcast_fs_change_in_volume(
        &mut self,
        origin_session_id: &SessionId,
        volume_id: &VolumeId,
        kind: FsChangeKind,
        affected_paths: Vec<String>,
        parent_directories: Vec<String>,
    ) {
        self.listings
            .invalidate(volume_id, &affected_paths, &parent_directories);
        self.next_event_sequence = self.next_event_sequence.saturating_add(1);
        let event = FsChangeEvent {
            sequence: self.next_event_sequence,
            origin_session_id: origin_session_id.clone(),
            volume_id: self.volumes.persisted_volume_id(volume_id),
            kind,
            affected_paths,
            parent_directories,
        };
        for session in self.sessions.values_mut() {
            if let (FsChangeKind::Renamed, [from, to]) =
                (event.kind, event.affected_paths.as_slice())
            {
                for tab in &mut session.tabs {
                    if tab.volume_id == *volume_id && tab.selected_paths.remove(from) {
                        tab.selected_paths.insert(to.clone());
                    }
                }
            }
            if matches!(
                event.kind,
                FsChangeKind::Copied | FsChangeKind::Moved | FsChangeKind::RestoredFromTrash
            ) {
                for tab in &mut session.tabs {
                    if tab.volume_id == *volume_id {
                        for path in &event.affected_paths {
                            tab.selected_paths.remove(path);
                        }
                    }
                }
            }
            session.push_event(SessionEvent::FsChanged(event.clone()));
        }
    }

    pub(super) fn reconcile_all_sessions(&mut self) {
        let volumes = &self.volumes;
        let primary_id = volumes.primary_id().clone();
        for session in self.sessions.values_mut() {
            let mut healed_events = Vec::new();
            for tab in &mut session.tabs {
                if let Ok(root) = volumes.require_root(&tab.volume_id) {
                    let healed_path = heal_directory_path(root, &tab.current_path);
                    if healed_path == tab.current_path {
                        let current_dir = tab.current_path.as_str();
                        tab.selected_paths
                            .retain(|path| is_existing_child_entry(root, current_dir, path));
                    } else {
                        self.listings.forget(&session.session_id, Some(&tab.tab_id));
                        let previous_path =
                            mem::replace(&mut tab.current_path, healed_path.clone());
                        tab.selected_paths.clear();
                        let persisted_vol = volumes.persisted_volume_id(&tab.volume_id);
                        healed_events.push(SessionEvent::TabPathHealed {
                            tab_id: tab.tab_id.clone(),
                            previous_path,
                            current_path: healed_path,
                            previous_volume_id: persisted_vol.clone(),
                            current_volume_id: persisted_vol,
                        });
                    }
                    let view_missing = match &tab.active_view {
                        crate::session::TabActiveView::ImageViewer { path }
                        | crate::session::TabActiveView::TextEditor {
                            path,
                            document_id: None,
                            ..
                        } => root.entry_metadata(path).is_err(),
                        crate::session::TabActiveView::Folder
                        | crate::session::TabActiveView::TextEditor {
                            document_id: Some(_),
                            ..
                        } => false,
                    };
                    if view_missing {
                        tab.active_view = crate::session::TabActiveView::Folder;
                    }
                } else {
                    self.listings.forget(&session.session_id, Some(&tab.tab_id));
                    let previous_volume = mem::replace(&mut tab.volume_id, primary_id.clone());
                    let previous_path = mem::take(&mut tab.current_path);
                    tab.selected_paths.clear();
                    tab.active_view = crate::session::TabActiveView::Folder;
                    healed_events.push(SessionEvent::TabPathHealed {
                        tab_id: tab.tab_id.clone(),
                        previous_path,
                        current_path: String::new(),
                        previous_volume_id: Some(previous_volume),
                        current_volume_id: None,
                    });
                }
            }
            for event in healed_events {
                session.push_event(event);
            }
        }
    }
}
