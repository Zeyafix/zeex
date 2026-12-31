use serde::{Deserialize, Serialize};

use crate::contracts::SessionId;
use crate::fs::VolumeId;
use crate::trash::{
    ConflictOperation, RestoreEntryOutcome, TransferEntryOutcome, TransferItem, TrashItemId,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingTransferBatch {
    pub(crate) operation: ConflictOperation,
    pub(crate) clear_clipboard_on_complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source_volume_id: Option<VolumeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) destination_volume_id: Option<VolumeId>,
    pub(crate) completed: Vec<TransferEntryOutcome>,
    pub(crate) remaining: Vec<TransferItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) deferred_source_removals: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingRestoreBatch {
    pub(crate) completed: Vec<RestoreEntryOutcome>,
    pub(crate) remaining_item_ids: Vec<TrashItemId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "batch", rename_all = "snake_case")]
pub(crate) enum PendingConflictKind {
    Transfer(PendingTransferBatch),
    Restore(PendingRestoreBatch),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingConflict {
    pub(crate) session_id: SessionId,
    pub(crate) kind: PendingConflictKind,
}

impl PendingConflict {
    #[must_use]
    pub(crate) fn operation(&self) -> ConflictOperation {
        match &self.kind {
            PendingConflictKind::Transfer(batch) => batch.operation,
            PendingConflictKind::Restore(_) => ConflictOperation::Restore,
        }
    }

    #[must_use]
    pub(crate) fn completed_count(&self) -> u64 {
        let len = match &self.kind {
            PendingConflictKind::Transfer(batch) => batch.completed.len(),
            PendingConflictKind::Restore(batch) => batch.completed.len(),
        };
        u64::try_from(len).unwrap_or(u64::MAX)
    }

    #[must_use]
    pub(crate) fn remaining_count(&self) -> u64 {
        let len = match &self.kind {
            PendingConflictKind::Transfer(batch) => batch.remaining.len(),
            PendingConflictKind::Restore(batch) => batch.remaining_item_ids.len(),
        };
        u64::try_from(len).unwrap_or(u64::MAX)
    }

    #[must_use]
    pub(crate) fn references_volume(&self, primary_id: &VolumeId, volume_id: &VolumeId) -> bool {
        match &self.kind {
            PendingConflictKind::Transfer(batch) => {
                let src = batch.source_volume_id.as_ref().unwrap_or(primary_id);
                let dst = batch.destination_volume_id.as_ref().unwrap_or(primary_id);
                src == volume_id || dst == volume_id
            }
            PendingConflictKind::Restore(_) => false,
        }
    }
}
