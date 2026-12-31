use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::contracts::{ConflictPolicy, ConflictResolution, CoreEvent, SessionId, ZeexError};
use crate::fs::{StorageRoot, VolumeId};
use crate::runtime::pending::{PendingConflict, PendingConflictKind, PendingRestoreBatch};
use crate::runtime::{
    CoreRuntime, collect_parent_directories, count_as_u64, missing_ancestor_parents_for_restore,
    parent_of_relative_path,
};
use crate::session::FsChangeKind;
use crate::trash::{
    RestoreEntryOutcome, RestoreOutcome, TrashItemId, TrashItemMetadata, TrashReason,
};

#[derive(Debug)]
pub struct EmptyTrashJob {
    session_id: SessionId,
    volumes: Vec<(VolumeId, StorageRoot)>,
}

#[derive(Debug)]
pub struct EmptyTrashCompletion {
    session_id: SessionId,
    removed_count: u64,
    invalidated_by_volume: Vec<(VolumeId, Vec<String>)>,
}

impl EmptyTrashJob {
    pub fn run(self) -> Result<EmptyTrashCompletion, ZeexError> {
        let mut removed_count: u64 = 0;
        let mut invalidated_by_volume = Vec::new();
        for (volume_id, root) in self.volumes {
            let report = root.empty_trash_with_report()?;
            removed_count = removed_count.saturating_add(report.removed_count);
            if !report.invalidated_paths.is_empty() {
                invalidated_by_volume.push((volume_id, report.invalidated_paths));
            }
        }
        Ok(EmptyTrashCompletion {
            session_id: self.session_id,
            removed_count,
            invalidated_by_volume,
        })
    }
}

impl CoreRuntime {
    pub fn begin_empty_trash(&mut self, session_id: SessionId) -> Result<EmptyTrashJob, ZeexError> {
        self.ensure_session(&session_id)?;
        let mut volumes = Vec::new();
        for volume_id in self.sessions.volumes().volume_ids() {
            let root = self.sessions.root_for_volume(&volume_id)?;
            if root.is_path_read_only("") {
                continue;
            }
            volumes.push((volume_id, root.clone()));
        }
        Ok(EmptyTrashJob {
            session_id,
            volumes,
        })
    }

    pub fn finish_empty_trash(
        &mut self,
        completion: EmptyTrashCompletion,
    ) -> Result<CoreEvent, ZeexError> {
        for (volume_id, paths) in completion.invalidated_by_volume {
            self.invalidate_image_cache_for_paths_in_volume(&volume_id, &paths);
        }
        Ok(CoreEvent::TrashEmptied {
            session_id: completion.session_id,
            removed_count: completion.removed_count,
        })
    }

    pub(super) fn handle_move_to_trash(
        &mut self,
        session_id: SessionId,
        paths: &[String],
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let volume_id = self.sessions.active_volume_id(&session_id)?;
        let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        let items: Vec<TrashItemMetadata> = self
            .sessions
            .root_for_volume(&volume_id)?
            .move_many_to_trash(&path_refs, TrashReason::Deleted)?
            .into_iter()
            .map(|mut item| {
                item.volume_id = volume_id.clone();
                item
            })
            .collect();
        let affected_paths: Vec<String> = items
            .iter()
            .map(|item| item.original_relative_path.clone())
            .collect();
        self.invalidate_image_cache_for_paths_in_volume(&volume_id, &affected_paths);
        let parent_dirs = collect_parent_directories(&affected_paths);
        self.sessions.publish_fs_change_in_volume(
            &session_id,
            &volume_id,
            FsChangeKind::MovedToTrash,
            affected_paths,
            parent_dirs,
        );
        Ok(CoreEvent::TrashItemsMoved { session_id, items })
    }

    pub(super) fn handle_list_trash(
        &mut self,
        session_id: SessionId,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let mut all_items = Vec::new();
        for volume_id in self.sessions.volumes().volume_ids() {
            let root = self.sessions.root_for_volume(&volume_id)?;
            for mut item in root.list_trash()? {
                item.volume_id = volume_id.clone();
                all_items.push(item);
            }
        }
        all_items.sort_by(|left, right| {
            Reverse(left.deleted_unix_secs)
                .cmp(&Reverse(right.deleted_unix_secs))
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(CoreEvent::TrashListed {
            session_id,
            items: all_items,
        })
    }

    pub(super) fn handle_restore_from_trash(
        &mut self,
        session_id: SessionId,
        item_ids: &[TrashItemId],
        conflict_resolution: Option<ConflictResolution>,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let mut seen = BTreeSet::new();
        for item_id in item_ids {
            let _ = TrashItemId::new(item_id.as_str())?;
            if !seen.insert(item_id.as_str()) {
                return Err(ZeexError::InvalidIdentifier {
                    field: String::from("itemIds"),
                    reason: format!("duplicate trash item identifier: {}", item_id.as_str()),
                });
            }
        }
        self.run_restore_batch(session_id, Vec::new(), item_ids, conflict_resolution)
    }

    fn flush_restore_effects(
        &mut self,
        session_id: &SessionId,
        restored_by_volume: BTreeMap<VolumeId, (Vec<String>, BTreeSet<String>)>,
    ) {
        for (volume_id, (paths, parents)) in restored_by_volume {
            self.invalidate_image_cache_for_paths_in_volume(&volume_id, &paths);
            self.sessions.publish_fs_change_in_volume(
                session_id,
                &volume_id,
                FsChangeKind::RestoredFromTrash,
                paths,
                parents.into_iter().collect(),
            );
        }
    }

    pub(super) fn run_restore_batch(
        &mut self,
        session_id: SessionId,
        mut prior_completed: Vec<RestoreEntryOutcome>,
        item_ids: &[TrashItemId],
        initial_resolution: Option<ConflictResolution>,
    ) -> Result<CoreEvent, ZeexError> {
        let mut sticky_policy: Option<ConflictPolicy> = None;
        let mut next_resolution = initial_resolution;
        let mut restored_by_volume: BTreeMap<VolumeId, (Vec<String>, BTreeSet<String>)> =
            BTreeMap::new();

        for (index, item_id) in item_ids.iter().enumerate() {
            let active_resolution = sticky_policy.map_or(next_resolution, |policy| {
                Some(ConflictResolution {
                    policy,
                    apply_to_all: true,
                })
            });

            let volume_id = self.sessions.find_trash_item_volume(item_id)?;
            let root = self.sessions.root_for_volume(&volume_id)?.clone();
            let extra_parents = root.get_trash_item(item_id).map_or_else(
                |_| Vec::new(),
                |item| missing_ancestor_parents_for_restore(&root, &item.original_relative_path),
            );

            match root.restore_from_trash(item_id, active_resolution)? {
                RestoreOutcome::Restored {
                    mut item,
                    restored_relative_path,
                    applied_policy,
                    overwritten_trash_item_id,
                } => {
                    item.volume_id = volume_id.clone();
                    if applied_policy.is_some()
                        && let Some(consumed) = next_resolution.take()
                        && consumed.apply_to_all
                    {
                        sticky_policy = Some(consumed.policy);
                    }
                    let entry = restored_by_volume.entry(volume_id).or_default();
                    entry
                        .1
                        .insert(parent_of_relative_path(&restored_relative_path));
                    for extra_parent in extra_parents {
                        entry.1.insert(extra_parent);
                    }
                    entry.0.push(restored_relative_path.clone());
                    prior_completed.push(RestoreEntryOutcome::Restored {
                        item,
                        restored_relative_path,
                        applied_policy,
                        overwritten_trash_item_id,
                    });
                }
                RestoreOutcome::Skipped {
                    mut item,
                    existing_relative_path,
                } => {
                    item.volume_id = volume_id;
                    if let Some(consumed) = next_resolution.take()
                        && consumed.apply_to_all
                    {
                        sticky_policy = Some(consumed.policy);
                    }
                    prior_completed.push(RestoreEntryOutcome::Skipped {
                        item,
                        existing_relative_path,
                    });
                }
                RestoreOutcome::Conflict { prompt } => {
                    self.flush_restore_effects(&session_id, restored_by_volume);
                    let remaining_item_ids = item_ids
                        .get(index..)
                        .map_or_else(Vec::new, <[TrashItemId]>::to_vec);
                    return Ok(self.pause_restore_batch(
                        session_id,
                        prior_completed,
                        remaining_item_ids,
                        prompt,
                    ));
                }
            }
        }

        self.flush_restore_effects(&session_id, restored_by_volume);
        Ok(CoreEvent::TrashRestored {
            session_id,
            entries: prior_completed,
            applied_to_all_policy: sticky_policy,
        })
    }

    fn pause_restore_batch(
        &mut self,
        session_id: SessionId,
        completed: Vec<RestoreEntryOutcome>,
        remaining_item_ids: Vec<TrashItemId>,
        prompt: crate::trash::ConflictPrompt,
    ) -> CoreEvent {
        let completed_count = count_as_u64(completed.len());
        let remaining_items = count_as_u64(remaining_item_ids.len());
        let conflict_id = self.allocate_conflict_id();
        self.pending_conflicts.insert(
            conflict_id.clone(),
            PendingConflict {
                session_id: session_id.clone(),
                kind: PendingConflictKind::Restore(PendingRestoreBatch {
                    completed,
                    remaining_item_ids,
                }),
            },
        );
        CoreEvent::ConflictRequired {
            session_id,
            conflict_id,
            prompt,
            completed_count,
            remaining_items,
        }
    }

    pub(super) fn handle_delete_trash_item_permanently(
        &mut self,
        session_id: SessionId,
        item_id: TrashItemId,
    ) -> Result<CoreEvent, ZeexError> {
        self.ensure_session(&session_id)?;
        let volume_id = self.sessions.find_trash_item_volume(&item_id)?;
        let original_path = self
            .sessions
            .root_for_volume(&volume_id)?
            .get_trash_item(&item_id)
            .ok()
            .map(|item| item.original_relative_path);
        self.sessions
            .root_for_volume(&volume_id)?
            .delete_trash_item_permanently(&item_id)?;
        if let Some(path) = original_path {
            self.invalidate_image_cache_for_paths_in_volume(&volume_id, &[path]);
        }
        Ok(CoreEvent::TrashItemDeletedPermanently {
            session_id,
            item_id,
        })
    }

    pub(super) fn handle_empty_trash(
        &mut self,
        session_id: SessionId,
    ) -> Result<CoreEvent, ZeexError> {
        let job = self.begin_empty_trash(session_id)?;
        let completion = job.run()?;
        self.finish_empty_trash(completion)
    }
}
