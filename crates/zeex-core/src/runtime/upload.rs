use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{CoreRuntime, collect_parent_directories};
use crate::fs::PreparedEntry;
use crate::fs::path::parse_non_root_segments;
use crate::{ConflictPolicy, FsChangeKind, SessionId, TrashItemId, TrashReason, ZeexError};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "status",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum UploadOutcome {
    Stored {
        path: String,
        overwritten_trash_item_id: Option<TrashItemId>,
    },
    Skipped {
        path: String,
    },
}

impl CoreRuntime {
    pub fn publish_upload(
        &mut self,
        session: &SessionId,
        mut upload: PreparedEntry,
        on_conflict: Option<ConflictPolicy>,
    ) -> Result<UploadOutcome, ZeexError> {
        self.sessions.client_kind(session)?;
        let Some(volume_id) = self.sessions.volumes().find_by_root(&upload.root).cloned() else {
            return Err(ZeexError::InvalidPath {
                path: upload.path,
                reason: "upload belongs to another storage root".into(),
            });
        };
        let root = self.sessions.root_for_volume(&volume_id)?.clone();
        let segments = parse_non_root_segments(&upload.path)?;
        root.ensure_writable_target(&segments, &upload.path, "upload")?;
        let mut replaced = None;
        match root.entry_metadata(&upload.path) {
            Err(ZeexError::NotFound { .. }) => {}
            Err(error) => return Err(error),
            Ok(entry) => match on_conflict {
                None => return Err(ZeexError::AlreadyExists { path: upload.path }),
                Some(ConflictPolicy::Skip) => {
                    return Ok(UploadOutcome::Skipped { path: upload.path });
                }
                Some(ConflictPolicy::Rename) => {
                    let parent = upload.path.rsplit_once('/').map_or("", |(dir, _)| dir);
                    upload.path = root.generate_non_conflicting_relative_path(
                        parent,
                        &entry.name,
                        upload.kind(),
                    )?;
                }
                Some(ConflictPolicy::Overwrite) => {
                    if entry.kind != upload.kind() {
                        return Err(ZeexError::InvalidPath {
                            path: upload.path,
                            reason: "upload cannot replace a different entry kind".into(),
                        });
                    }
                    replaced =
                        Some(root.move_to_trash(&upload.path, TrashReason::OverwrittenByCopy)?);
                }
            },
        }
        let path = upload.path.clone();
        if let Err(error) = upload.publish_new() {
            if let Some(previous) = &replaced {
                root.rollback_trashed_entry(previous)?;
            }
            return Err(error);
        }
        let kind = if replaced.is_some() {
            FsChangeKind::Modified
        } else {
            FsChangeKind::Created
        };
        let paths = vec![path.clone()];
        self.invalidate_image_cache_for_paths_in_volume(&volume_id, &paths);
        let parents = collect_parent_directories(&paths);
        self.sessions
            .publish_fs_change_in_volume(session, &volume_id, kind, paths, parents);
        Ok(UploadOutcome::Stored {
            path,
            overwritten_trash_item_id: replaced.map(|item| item.id),
        })
    }
}
