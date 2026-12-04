use serde::{Deserialize, Serialize};

use crate::contracts::SessionId;
use crate::trash::{
    ConflictOperation, RestoreEntryOutcome, TransferEntryOutcome, TransferItem, TrashItemId,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingTransferBatch {
    pub(crate) operation: ConflictOperation,
    pub(crate) clear_clipboard_on_complete: bool,
    pub(crate) completed: Vec<TransferEntryOutcome>,
    pub(crate) remaining: Vec<TransferItem>,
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
}
