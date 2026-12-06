use std::io;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use ts_rs::TS;

use crate::contracts::ZeexError;
use crate::text::revision::TextRevision;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConflictActualState {
    Deleted,

    #[serde(rename_all = "camelCase")]
    Modified {
        revision: TextRevision,
    },

    #[serde(rename_all = "camelCase")]
    ModifiedTooLarge {
        #[ts(type = "number")]
        size_bytes: u64,
        #[ts(type = "number | null")]
        modified_unix_secs: Option<u64>,
        modified_subsec_nanos: Option<u32>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum TextError {
    #[error(transparent)]
    #[serde(rename_all = "camelCase")]
    Storage {
        #[from]
        source: ZeexError,
    },

    #[error("unsupported text file extension at {path}: only .txt files are supported")]
    #[serde(rename_all = "camelCase")]
    UnsupportedExtension { path: String },

    #[error("binary content detected in {path}: {reason}")]
    #[serde(rename_all = "camelCase")]
    BinaryContent { path: String, reason: String },

    #[error("invalid UTF-8 encoding in {path} at byte offset {valid_up_to}")]
    #[serde(rename_all = "camelCase")]
    InvalidUtf8 { path: String, valid_up_to: usize },

    #[error("external modification conflict detected for {path}")]
    #[serde(rename_all = "camelCase")]
    RevisionConflict {
        path: String,
        expected: Box<TextRevision>,
        actual: Box<ConflictActualState>,
    },

    #[error("invalid text window request for {path}: {reason}")]
    #[serde(rename_all = "camelCase")]
    InvalidWindowRequest { path: String, reason: String },

    #[error("text limit exceeded for {path}: {reason}")]
    #[serde(rename_all = "camelCase")]
    LimitExceeded {
        path: String,
        limit_bytes: usize,
        reason: String,
    },
}

pub(crate) fn map_io_error(path: &str, error: &io::Error) -> ZeexError {
    match error.kind() {
        io::ErrorKind::NotFound => ZeexError::NotFound {
            path: path.to_owned(),
        },
        io::ErrorKind::AlreadyExists => ZeexError::AlreadyExists {
            path: path.to_owned(),
        },
        io::ErrorKind::PermissionDenied => ZeexError::PermissionDenied {
            path: path.to_owned(),
        },
        io::ErrorKind::InvalidInput
        | io::ErrorKind::NotADirectory
        | io::ErrorKind::IsADirectory => ZeexError::InvalidPath {
            path: path.to_owned(),
            reason: error.to_string(),
        },
        _ => ZeexError::Internal {
            detail: format!("{path}: {error}"),
        },
    }
}
