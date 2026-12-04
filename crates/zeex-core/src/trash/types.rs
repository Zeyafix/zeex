use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::contracts::{ConflictPolicy, ConflictResolution, StorageEntryKind, ZeexError};
use crate::fs::{CopyReport, MoveReport};

const MAX_TRASH_ITEM_ID_LEN: usize = 128;

#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, TS,
)]
pub struct TrashItemId(String);

#[cfg(feature = "uniffi")]
uniffi::custom_newtype!(TrashItemId, String);

impl TrashItemId {
    pub fn new(value: impl Into<String>) -> Result<Self, ZeexError> {
        let candidate = value.into();
        Self::validate_str(&candidate)?;
        Ok(Self(candidate))
    }

    pub(crate) fn validate_str(value: &str) -> Result<(), ZeexError> {
        if value.trim().is_empty() {
            return Err(ZeexError::InvalidIdentifier {
                field: String::from("trashItemId"),
                reason: String::from("identifier must not be empty"),
            });
        }
        if value.len() > MAX_TRASH_ITEM_ID_LEN {
            return Err(ZeexError::InvalidIdentifier {
                field: String::from("trashItemId"),
                reason: String::from("identifier exceeds maximum length"),
            });
        }
        if !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(ZeexError::InvalidIdentifier {
                field: String::from("trashItemId"),
                reason: String::from(
                    "identifier may only contain ASCII alphanumeric characters, hyphens, and underscores",
                ),
            });
        }
        Ok(())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl fmt::Display for TrashItemId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum TrashReason {
    Deleted,
    OverwrittenByCopy,
    OverwrittenByMove,
    OverwrittenByRestore,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct TrashItemMetadata {
    pub id: TrashItemId,
    pub original_relative_path: String,
    pub original_name: String,
    pub kind: StorageEntryKind,
    #[ts(type = "number")]
    pub size_bytes: u64,
    #[ts(type = "number")]
    pub deleted_unix_secs: u64,
    pub reason: TrashReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum ConflictOperation {
    Copy,
    Move,
    Restore,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct ConflictPrompt {
    pub operation: ConflictOperation,
    pub source_relative_path: String,
    pub destination_relative_path: String,
    pub source_kind: StorageEntryKind,
    pub existing_kind: StorageEntryKind,
    pub suggested_rename_relative_path: String,
    pub trash_item_id: Option<TrashItemId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "mode", content = "value", rename_all = "snake_case")]
pub enum ConflictActionInput {
    Prompt,
    Single(ConflictResolution),
    PerConflict(Vec<ConflictResolution>),
}

impl ConflictActionInput {
    #[must_use]
    pub const fn apply_to_all(policy: ConflictPolicy) -> Self {
        Self::Single(ConflictResolution {
            policy,
            apply_to_all: true,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RestoreEntryOutcome {
    #[serde(rename_all = "camelCase")]
    Restored {
        item: TrashItemMetadata,
        restored_relative_path: String,
        applied_policy: Option<ConflictPolicy>,
        overwritten_trash_item_id: Option<TrashItemId>,
    },
    #[serde(rename_all = "camelCase")]
    Skipped {
        item: TrashItemMetadata,
        existing_relative_path: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RestoreOutcome {
    #[serde(rename_all = "camelCase")]
    Restored {
        item: TrashItemMetadata,
        restored_relative_path: String,
        applied_policy: Option<ConflictPolicy>,
        overwritten_trash_item_id: Option<TrashItemId>,
    },
    #[serde(rename_all = "camelCase")]
    Skipped {
        item: TrashItemMetadata,
        existing_relative_path: String,
    },
    #[serde(rename_all = "camelCase")]
    Conflict { prompt: ConflictPrompt },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferItem {
    pub source_relative_path: String,
    pub destination_relative_path: String,
}

impl TransferItem {
    #[must_use]
    pub fn new(
        source_relative_path: impl Into<String>,
        destination_relative_path: impl Into<String>,
    ) -> Self {
        Self {
            source_relative_path: source_relative_path.into(),
            destination_relative_path: destination_relative_path.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TransferEntryOutcome {
    #[serde(rename_all = "camelCase")]
    Copied {
        report: CopyReport,
        applied_policy: Option<ConflictPolicy>,
        overwritten_trash_item_id: Option<TrashItemId>,
    },
    #[serde(rename_all = "camelCase")]
    Moved {
        report: MoveReport,
        applied_policy: Option<ConflictPolicy>,
        overwritten_trash_item_id: Option<TrashItemId>,
    },
    #[serde(rename_all = "camelCase")]
    Skipped {
        source_relative_path: String,
        destination_relative_path: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SingleTransferOutcome {
    #[serde(rename_all = "camelCase")]
    Completed { entry: TransferEntryOutcome },
    #[serde(rename_all = "camelCase")]
    Conflict { prompt: ConflictPrompt },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchTransferReport {
    pub entries: Vec<TransferEntryOutcome>,
    pub applied_to_all_policy: Option<ConflictPolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BatchTransferOutcome {
    #[serde(rename_all = "camelCase")]
    Completed(BatchTransferReport),
    #[serde(rename_all = "camelCase")]
    PendingConflict {
        completed: Vec<TransferEntryOutcome>,
        conflict: ConflictPrompt,
        remaining: Vec<TransferItem>,
    },
}
