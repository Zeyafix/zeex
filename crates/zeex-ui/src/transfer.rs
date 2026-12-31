use serde::{Deserialize, Serialize};
use zeex_core::{
    ConflictOperation, ConflictResolution, CoreCommand, SessionId, TransferProgress,
    TransferSource, TransferStatus,
};

use crate::format_byte_size;

pub const TRANSFER_PROGRESS_POLL_INTERVAL_MS: u64 = 100;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TransferProgressView {
    pub transfer_id: String,
    pub operation: ConflictOperation,
    pub status: TransferStatus,
    pub headline: String,
    pub detail: String,
    pub percent: Option<u8>,
    pub indeterminate: bool,
    pub can_cancel: bool,
    pub bytes_copied: u64,
    pub total_bytes: u64,
    pub completed_entries: u64,
    pub total_entries: u64,
    pub accessible_status: String,
}

fn operation_gerund(operation: ConflictOperation) -> &'static str {
    match operation {
        ConflictOperation::Copy => "Copying",
        ConflictOperation::Move => "Moving",
        ConflictOperation::Restore => "Restoring",
    }
}

fn operation_noun(operation: ConflictOperation) -> &'static str {
    match operation {
        ConflictOperation::Copy => "copy",
        ConflictOperation::Move => "move",
        ConflictOperation::Restore => "restore",
    }
}

fn compute_percent(progress: &TransferProgress) -> Option<u8> {
    if !matches!(
        progress.status,
        TransferStatus::Running | TransferStatus::Completed | TransferStatus::PausedForConflict
    ) {
        return None;
    }
    if progress.total_bytes > 0 {
        let clamped = progress.bytes_copied.min(progress.total_bytes);
        let pct = u128::from(clamped)
            .saturating_mul(100)
            .checked_div(u128::from(progress.total_bytes))
            .unwrap_or(0);
        return Some(u8::try_from(pct.min(100)).unwrap_or(100));
    }
    if progress.total_entries > 0 {
        let clamped = progress.completed_entries.min(progress.total_entries);
        let pct = u128::from(clamped)
            .saturating_mul(100)
            .checked_div(u128::from(progress.total_entries))
            .unwrap_or(0);
        return Some(u8::try_from(pct.min(100)).unwrap_or(100));
    }
    None
}

impl TransferProgressView {
    #[must_use]
    pub fn from_progress(progress: &TransferProgress) -> Self {
        let gerund = operation_gerund(progress.operation);
        let noun = operation_noun(progress.operation);
        let percent = compute_percent(progress);
        let indeterminate = matches!(
            progress.status,
            TransferStatus::Scanning | TransferStatus::Cancelling
        ) || (progress.status == TransferStatus::Running && percent.is_none());
        let can_cancel = matches!(
            progress.status,
            TransferStatus::Scanning | TransferStatus::Running
        );

        let headline = match progress.status {
            TransferStatus::Scanning => format!("Preparing {noun}..."),
            TransferStatus::Cancelling => format!("Cancelling {noun}..."),
            TransferStatus::PausedForConflict => String::from("Waiting for conflict decision"),
            TransferStatus::Cancelled => format!("{gerund} cancelled"),
            TransferStatus::Failed => format!("{gerund} failed"),
            TransferStatus::Running | TransferStatus::Completed => {
                match progress.active_item_name.as_deref() {
                    Some(name) if !name.is_empty() => format!("{gerund} {name}"),
                    _ => format!("{gerund}..."),
                }
            }
        };

        let detail = match progress.status {
            TransferStatus::Scanning => String::from("Calculating size..."),
            TransferStatus::Cancelling => String::from("Restoring destination..."),
            _ => {
                let mut parts = Vec::with_capacity(3);
                if progress.total_bytes > 0 {
                    let copied = format_byte_size(progress.bytes_copied.min(progress.total_bytes));
                    let total = format_byte_size(progress.total_bytes);
                    parts.push(format!("{copied} / {total}"));
                }
                if let Some(pct) = percent {
                    parts.push(format!("{pct}%"));
                }
                if progress.total_entries > 1 {
                    let done = progress.completed_entries.min(progress.total_entries);
                    parts.push(format!("{done} / {} items", progress.total_entries));
                }
                if parts.is_empty() {
                    format!("{gerund}...")
                } else {
                    parts.join(" · ")
                }
            }
        };

        let accessible_status = format!("{headline}. {detail}");

        Self {
            transfer_id: progress.transfer_id.clone(),
            operation: progress.operation,
            status: progress.status,
            headline,
            detail,
            percent,
            indeterminate,
            can_cancel,
            bytes_copied: progress.bytes_copied,
            total_bytes: progress.total_bytes,
            completed_entries: progress.completed_entries,
            total_entries: progress.total_entries,
            accessible_status,
        }
    }
}

#[must_use]
pub fn start_clipboard_transfer_command(
    session_id: SessionId,
    destination_dir: impl Into<String>,
    conflict_resolution: Option<ConflictResolution>,
) -> CoreCommand {
    CoreCommand::StartTransfer {
        session_id,
        source: TransferSource::Clipboard,
        destination_dir: destination_dir.into(),
        conflict_resolution,
    }
}

#[must_use]
pub fn resume_transfer_conflict_command(
    session_id: SessionId,
    conflict_id: impl Into<String>,
    resolution: ConflictResolution,
) -> CoreCommand {
    CoreCommand::StartTransfer {
        session_id,
        source: TransferSource::ResumeConflict {
            conflict_id: conflict_id.into(),
            resolution,
        },
        destination_dir: String::new(),
        conflict_resolution: None,
    }
}

#[must_use]
pub fn get_transfer_progress_command(
    session_id: SessionId,
    transfer_id: Option<String>,
) -> CoreCommand {
    CoreCommand::GetTransferProgress {
        session_id,
        transfer_id,
    }
}

#[must_use]
pub fn cancel_transfer_command(session_id: SessionId, transfer_id: Option<String>) -> CoreCommand {
    CoreCommand::CancelTransfer {
        session_id,
        transfer_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_scanning_running_and_cancelling_transfer_progress_views() {
        let scanning = TransferProgressView::from_progress(&TransferProgress {
            transfer_id: String::from("transfer-1"),
            operation: ConflictOperation::Copy,
            status: TransferStatus::Scanning,
            bytes_copied: 0,
            total_bytes: 0,
            completed_entries: 0,
            total_entries: 0,
            active_item_name: None,
        });
        assert!(scanning.indeterminate);
        assert!(scanning.can_cancel);
        assert_eq!(scanning.percent, None);
        assert_eq!(scanning.headline, "Preparing copy...");

        let running = TransferProgressView::from_progress(&TransferProgress {
            transfer_id: String::from("transfer-1"),
            operation: ConflictOperation::Copy,
            status: TransferStatus::Running,
            bytes_copied: 128 * 1024 * 1024,
            total_bytes: 256 * 1024 * 1024,
            completed_entries: 1,
            total_entries: 3,
            active_item_name: Some(String::from("clip.mp4")),
        });
        assert!(!running.indeterminate);
        assert!(running.can_cancel);
        assert_eq!(running.percent, Some(50));
        assert_eq!(running.headline, "Copying clip.mp4");
        assert!(running.detail.contains("50%"));
        assert!(running.detail.contains("1 / 3 items"));

        let cancelling = TransferProgressView::from_progress(&TransferProgress {
            transfer_id: String::from("transfer-1"),
            operation: ConflictOperation::Move,
            status: TransferStatus::Cancelling,
            bytes_copied: 128 * 1024 * 1024,
            total_bytes: 256 * 1024 * 1024,
            completed_entries: 1,
            total_entries: 3,
            active_item_name: None,
        });
        assert!(cancelling.indeterminate);
        assert!(!cancelling.can_cancel);
        assert_eq!(cancelling.headline, "Cancelling move...");
        assert_eq!(cancelling.detail, "Restoring destination...");
    }
}
