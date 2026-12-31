use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cap_std::fs::Dir;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contracts::{ConflictPolicy, ConflictResolution, CoreEvent, SessionId, ZeexError};
use crate::fs::confined::{
    clone_dir, is_symlink_or_reparse_point, open_parent_for_segments, open_regular_subdir,
    remove_regular_entry_in_dir, sync_dir_handle,
};
use crate::fs::error::map_io_error;
use crate::fs::path::{StorageRoot, parse_non_root_segments};
use crate::trash::{ConflictOperation, ConflictPrompt, TransferEntryOutcome, TransferItem};

const MAX_RETAINED_FINISHED_TRANSFERS: usize = 32;
const MAX_SCAN_OPEN_DIRS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TransferStatus {
    Scanning,
    Running,
    PausedForConflict,
    Cancelling,
    Completed,
    Cancelled,
    Failed,
}

impl TransferStatus {
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Scanning | Self::Running | Self::Cancelling)
    }

    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Failed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TransferProgress {
    pub transfer_id: String,
    pub operation: ConflictOperation,
    pub status: TransferStatus,
    pub bytes_copied: u64,
    pub total_bytes: u64,
    pub completed_entries: u64,
    pub total_entries: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_item_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TransferSource {
    Clipboard,
    #[serde(rename_all = "camelCase")]
    CopyEntries {
        sources: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    MoveEntries {
        sources: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    ResumeConflict {
        conflict_id: String,
        resolution: ConflictResolution,
    },
}

#[derive(Debug)]
struct TransferMeta {
    status: TransferStatus,
    active_item_name: Option<String>,
    result: Option<CoreEvent>,
}

#[derive(Debug)]
struct TransferRecord {
    transfer_id: String,
    session_id: SessionId,
    operation: ConflictOperation,
    cancel_flag: Arc<AtomicBool>,
    bytes_copied: Arc<AtomicU64>,
    total_bytes: Arc<AtomicU64>,
    completed_entries: Arc<AtomicU64>,
    total_entries: Arc<AtomicU64>,
    meta: Arc<Mutex<TransferMeta>>,
}

impl TransferRecord {
    fn snapshot(&self) -> (TransferProgress, Option<CoreEvent>) {
        let meta = match self.meta.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let progress = TransferProgress {
            transfer_id: self.transfer_id.clone(),
            operation: self.operation,
            status: meta.status,
            bytes_copied: self.bytes_copied.load(Ordering::Relaxed),
            total_bytes: self.total_bytes.load(Ordering::Relaxed),
            completed_entries: self.completed_entries.load(Ordering::Relaxed),
            total_entries: self.total_entries.load(Ordering::Relaxed),
            active_item_name: meta.active_item_name.clone(),
        };
        (progress, meta.result.clone())
    }
}

#[derive(Debug, Clone)]
pub struct ActiveTransferHandle {
    record: Arc<TransferRecord>,
}

impl ActiveTransferHandle {
    #[must_use]
    pub fn transfer_id(&self) -> &str {
        &self.record.transfer_id
    }

    #[must_use]
    pub fn session_id(&self) -> &SessionId {
        &self.record.session_id
    }

    #[must_use]
    pub fn operation(&self) -> ConflictOperation {
        self.record.operation
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.record.cancel_flag.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn request_cancel(&self) -> bool {
        let mut meta = match self.record.meta.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if meta.status.is_terminal() || meta.status == TransferStatus::PausedForConflict {
            return false;
        }
        self.record.cancel_flag.store(true, Ordering::SeqCst);
        meta.status = TransferStatus::Cancelling;
        true
    }

    pub fn set_totals(&self, total_bytes: u64, total_entries: u64) {
        self.record
            .total_bytes
            .store(total_bytes, Ordering::Relaxed);
        self.record
            .total_entries
            .store(total_entries, Ordering::Relaxed);
    }

    pub fn set_initial_progress(
        &self,
        bytes_copied: u64,
        total_bytes: u64,
        completed_entries: u64,
        total_entries: u64,
    ) {
        self.record
            .bytes_copied
            .store(bytes_copied, Ordering::Relaxed);
        self.record
            .total_bytes
            .store(total_bytes, Ordering::Relaxed);
        self.record
            .completed_entries
            .store(completed_entries, Ordering::Relaxed);
        self.record
            .total_entries
            .store(total_entries, Ordering::Relaxed);
    }

    pub fn add_bytes_copied(&self, delta: u64) {
        self.record.bytes_copied.fetch_add(delta, Ordering::Relaxed);
    }

    pub fn set_bytes_copied(&self, bytes: u64) {
        self.record.bytes_copied.store(bytes, Ordering::Relaxed);
    }

    pub fn add_completed_entries(&self, delta: u64) {
        self.record
            .completed_entries
            .fetch_add(delta, Ordering::Relaxed);
    }

    pub fn set_active_item(&self, item_name: Option<String>) {
        let mut meta = match self.record.meta.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        meta.active_item_name = item_name;
    }

    pub fn set_status(&self, status: TransferStatus) {
        let mut meta = match self.record.meta.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if self.record.cancel_flag.load(Ordering::Relaxed)
            && matches!(status, TransferStatus::Scanning | TransferStatus::Running)
        {
            meta.status = TransferStatus::Cancelling;
            return;
        }
        meta.status = status;
    }

    pub fn finish(&self, status: TransferStatus, result: CoreEvent) {
        let mut meta = match self.record.meta.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        meta.status = status;
        if status.is_terminal() {
            meta.active_item_name = None;
        }
        meta.result = Some(result);
    }

    #[must_use]
    pub fn snapshot(&self) -> (TransferProgress, Option<CoreEvent>) {
        self.record.snapshot()
    }
}

#[derive(Debug, Default)]
struct RegistryState {
    next_sequence: u64,
    by_id: BTreeMap<String, Arc<TransferRecord>>,
    latest_by_session: HashMap<SessionId, String>,
    finished_order: VecDeque<String>,
}

#[derive(Debug, Default)]
pub struct ActiveTransferRegistry {
    state: Mutex<RegistryState>,
}

impl ActiveTransferRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &self,
        session_id: SessionId,
        operation: ConflictOperation,
    ) -> Result<ActiveTransferHandle, ZeexError> {
        let mut state = match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(existing_id) = state.latest_by_session.get(&session_id)
            && let Some(existing) = state.by_id.get(existing_id)
        {
            let (progress, _) = existing.snapshot();
            if progress.status.is_active() {
                return Err(ZeexError::Internal {
                    detail: format!(
                        "another transfer ({}) is already active for this session",
                        progress.transfer_id
                    ),
                });
            }
        }

        state.next_sequence = state.next_sequence.saturating_add(1);
        let transfer_id = format!("transfer-{}", state.next_sequence);
        let record = Arc::new(TransferRecord {
            transfer_id: transfer_id.clone(),
            session_id: session_id.clone(),
            operation,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            bytes_copied: Arc::new(AtomicU64::new(0)),
            total_bytes: Arc::new(AtomicU64::new(0)),
            completed_entries: Arc::new(AtomicU64::new(0)),
            total_entries: Arc::new(AtomicU64::new(0)),
            meta: Arc::new(Mutex::new(TransferMeta {
                status: TransferStatus::Scanning,
                active_item_name: None,
                result: None,
            })),
        });
        state.by_id.insert(transfer_id.clone(), Arc::clone(&record));
        state.latest_by_session.insert(session_id, transfer_id);
        Ok(ActiveTransferHandle { record })
    }

    pub fn mark_finished(&self, transfer_id: &str) {
        let mut state = match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if state.by_id.contains_key(transfer_id) {
            state.finished_order.push_back(transfer_id.to_owned());
        }
        while state.finished_order.len() > MAX_RETAINED_FINISHED_TRANSFERS {
            let Some(evict_id) = state.finished_order.pop_front() else {
                break;
            };
            let is_latest = state
                .latest_by_session
                .values()
                .any(|latest| latest == &evict_id);
            if !is_latest {
                state.by_id.remove(&evict_id);
            }
        }
    }

    fn resolve_record(
        state: &RegistryState,
        session_id: &SessionId,
        transfer_id: Option<&str>,
    ) -> Result<Option<Arc<TransferRecord>>, ZeexError> {
        if let Some(id) = transfer_id {
            if id.trim().is_empty() {
                return Err(ZeexError::InvalidIdentifier {
                    field: String::from("transferId"),
                    reason: String::from("identifier must not be empty"),
                });
            }
            let Some(record) = state.by_id.get(id) else {
                return Ok(None);
            };
            if record.session_id != *session_id {
                return Err(ZeexError::PermissionDenied {
                    path: id.to_owned(),
                });
            }
            return Ok(Some(Arc::clone(record)));
        }
        let Some(latest_id) = state.latest_by_session.get(session_id) else {
            return Ok(None);
        };
        Ok(state.by_id.get(latest_id).map(Arc::clone))
    }

    pub fn query(
        &self,
        session_id: &SessionId,
        transfer_id: Option<&str>,
    ) -> Result<(Option<TransferProgress>, Option<CoreEvent>), ZeexError> {
        let state = match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let Some(record) = Self::resolve_record(&state, session_id, transfer_id)? else {
            return Ok((None, None));
        };
        drop(state);
        let (progress, result) = record.snapshot();
        Ok((Some(progress), result))
    }

    pub fn request_cancel(
        &self,
        session_id: &SessionId,
        transfer_id: Option<&str>,
    ) -> Result<(Option<String>, bool), ZeexError> {
        let state = match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let Some(record) = Self::resolve_record(&state, session_id, transfer_id)? else {
            return Ok((transfer_id.map(str::to_owned), false));
        };
        drop(state);
        let handle = ActiveTransferHandle { record };
        let cancelled = handle.request_cancel();
        Ok((Some(handle.transfer_id().to_owned()), cancelled))
    }

    pub fn cancel_session_transfers(&self, session_id: &SessionId) {
        let targets: Vec<Arc<TransferRecord>> = {
            let state = match self.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            state
                .by_id
                .values()
                .filter(|record| record.session_id == *session_id)
                .cloned()
                .collect()
        };
        for record in targets {
            let handle = ActiveTransferHandle { record };
            let _ = handle.request_cancel();
        }
    }
}

#[derive(Debug)]
pub(crate) enum TransferStepError {
    Error(ZeexError),
    Cancelled,
}

impl From<ZeexError> for TransferStepError {
    fn from(error: ZeexError) -> Self {
        Self::Error(error)
    }
}

#[derive(Debug)]
pub(crate) enum BatchTransferExecution {
    Completed {
        entries: Vec<TransferEntryOutcome>,
        applied_to_all_policy: Option<ConflictPolicy>,
        deferred_source_removals: Vec<String>,
    },
    PendingConflict {
        completed: Vec<TransferEntryOutcome>,
        conflict: ConflictPrompt,
        remaining: Vec<TransferItem>,
        deferred_source_removals: Vec<String>,
    },
    Cancelled {
        completed: Vec<TransferEntryOutcome>,
        deferred_source_removals: Vec<String>,
        restored_in_flight_trash: u64,
    },
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TransferScanSummary {
    pub(crate) total_bytes: u64,
    pub(crate) total_entries: u64,
}

struct ScanFrame {
    dir: Option<Dir>,
    segments: Vec<String>,
    relative: String,
}

fn open_scan_dir(root: &Dir, segments: &[String], relative: &str) -> Result<Dir, ZeexError> {
    let mut current = clone_dir(root, relative)?;
    for segment in segments {
        current = open_regular_subdir(
            &current,
            segment,
            relative,
            "source path is not a directory",
        )?;
    }
    Ok(current)
}

pub(crate) fn scan_transfer_totals(
    source_root: &StorageRoot,
    items: &[TransferItem],
    handle: Option<&ActiveTransferHandle>,
) -> Result<TransferScanSummary, TransferStepError> {
    let mut summary = TransferScanSummary::default();
    for item in items {
        if handle.is_some_and(ActiveTransferHandle::is_cancelled) {
            return Err(TransferStepError::Cancelled);
        }
        let segments = parse_non_root_segments(&item.source_relative_path)?;
        let (parent, leaf) = open_parent_for_segments(
            source_root.root_dir(),
            &segments,
            &item.source_relative_path,
        )?;
        let meta = parent
            .symlink_metadata(&leaf)
            .map_err(|error| map_io_error(&item.source_relative_path, &error))?;
        if is_symlink_or_reparse_point(&meta) {
            return Err(ZeexError::InvalidPath {
                path: item.source_relative_path.clone(),
                reason: String::from("path escapes storage root through symlink or mount"),
            }
            .into());
        }
        if meta.is_file() {
            summary.total_entries = summary.total_entries.saturating_add(1);
            summary.total_bytes = summary.total_bytes.saturating_add(meta.len());
            continue;
        }
        if meta.is_dir() {
            let dir = open_regular_subdir(
                &parent,
                &leaf,
                &item.source_relative_path,
                "source path is not a directory",
            )?;
            drop(parent);
            let root_segments: Vec<String> = segments.iter().map(|s| (*s).to_owned()).collect();
            let mut stack = vec![ScanFrame {
                dir: Some(dir),
                segments: root_segments,
                relative: item.source_relative_path.clone(),
            }];
            while let Some(frame) = stack.pop() {
                if handle.is_some_and(ActiveTransferHandle::is_cancelled) {
                    return Err(TransferStepError::Cancelled);
                }
                let current_dir = match frame.dir {
                    Some(dir) => dir,
                    None => {
                        open_scan_dir(source_root.root_dir(), &frame.segments, &frame.relative)?
                    }
                };
                let entries = current_dir
                    .entries()
                    .map_err(|error| map_io_error(&frame.relative, &error))?;
                for entry_result in entries {
                    if handle.is_some_and(ActiveTransferHandle::is_cancelled) {
                        return Err(TransferStepError::Cancelled);
                    }
                    let entry =
                        entry_result.map_err(|error| map_io_error(&frame.relative, &error))?;
                    let Ok(name) = entry.file_name().into_string() else {
                        continue;
                    };
                    let child_relative = format!("{}/{name}", frame.relative);
                    let child_meta = current_dir
                        .symlink_metadata(&name)
                        .map_err(|error| map_io_error(&child_relative, &error))?;
                    if is_symlink_or_reparse_point(&child_meta) {
                        continue;
                    }
                    if child_meta.is_file() {
                        summary.total_entries = summary.total_entries.saturating_add(1);
                        summary.total_bytes = summary.total_bytes.saturating_add(child_meta.len());
                    } else if child_meta.is_dir() {
                        let mut child_segments = frame.segments.clone();
                        child_segments.push(name.clone());
                        let held_dir = if stack.len() < MAX_SCAN_OPEN_DIRS {
                            open_regular_subdir(
                                &current_dir,
                                &name,
                                &child_relative,
                                "source path is not a directory",
                            )
                            .ok()
                        } else {
                            None
                        };
                        stack.push(ScanFrame {
                            dir: held_dir,
                            segments: child_segments,
                            relative: child_relative,
                        });
                    }
                }
            }
        }
    }
    Ok(summary)
}

#[derive(Debug, Default)]
pub(crate) struct RollbackReport {
    pub(crate) rolled_back_entries: u64,
    pub(crate) restored_trash_entries: u64,
    pub(crate) destination_paths: Vec<String>,
    pub(crate) source_paths: Vec<String>,
}

fn remove_destination_path(
    dest_root: &StorageRoot,
    relative_path: &str,
) -> Result<bool, ZeexError> {
    let segments = parse_non_root_segments(relative_path)?;
    let (parent, leaf) = open_parent_for_segments(dest_root.root_dir(), &segments, relative_path)?;
    match parent.symlink_metadata(&leaf) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(map_io_error(relative_path, &error)),
        Ok(_) => {}
    }
    remove_regular_entry_in_dir(&parent, &leaf, relative_path)?;
    sync_dir_handle(&parent, relative_path)?;
    Ok(true)
}

pub(crate) fn rollback_transfer_entries(
    source_root: &StorageRoot,
    dest_root: &StorageRoot,
    same_volume: bool,
    entries: &[TransferEntryOutcome],
    deferred_source_removals: &[String],
) -> RollbackReport {
    let mut report = RollbackReport::default();
    for entry in entries.iter().rev() {
        match entry {
            TransferEntryOutcome::Copied {
                report: copy_report,
                overwritten_trash_item_id,
                ..
            } => {
                if remove_destination_path(dest_root, &copy_report.destination_relative_path)
                    .unwrap_or(false)
                {
                    report.rolled_back_entries = report.rolled_back_entries.saturating_add(1);
                    report
                        .destination_paths
                        .push(copy_report.destination_relative_path.clone());
                }
                if let Some(trash_id) = overwritten_trash_item_id
                    && dest_root.restore_from_trash(trash_id, None).is_ok()
                {
                    report.restored_trash_entries = report.restored_trash_entries.saturating_add(1);
                    report
                        .destination_paths
                        .push(copy_report.destination_relative_path.clone());
                }
            }
            TransferEntryOutcome::Moved {
                report: move_report,
                overwritten_trash_item_id,
                ..
            } => {
                let source_was_deferred = deferred_source_removals
                    .iter()
                    .any(|path| path == &move_report.source_relative_path);
                if !same_volume && source_was_deferred {
                    if remove_destination_path(dest_root, &move_report.destination_relative_path)
                        .unwrap_or(false)
                    {
                        report.rolled_back_entries = report.rolled_back_entries.saturating_add(1);
                        report
                            .destination_paths
                            .push(move_report.destination_relative_path.clone());
                    }
                } else if same_volume {
                    if dest_root
                        .rename_entry(
                            &move_report.destination_relative_path,
                            &move_report.source_relative_path,
                        )
                        .is_ok()
                    {
                        report.rolled_back_entries = report.rolled_back_entries.saturating_add(1);
                        report
                            .destination_paths
                            .push(move_report.destination_relative_path.clone());
                        report
                            .source_paths
                            .push(move_report.source_relative_path.clone());
                    }
                } else {
                    let source_exists = source_root
                        .resolve_non_root(&move_report.source_relative_path)
                        .is_ok_and(|validated| validated.resolved_path().exists());
                    if source_exists
                        && remove_destination_path(
                            dest_root,
                            &move_report.destination_relative_path,
                        )
                        .unwrap_or(false)
                    {
                        report.rolled_back_entries = report.rolled_back_entries.saturating_add(1);
                        report
                            .destination_paths
                            .push(move_report.destination_relative_path.clone());
                    }
                }
                if let Some(trash_id) = overwritten_trash_item_id
                    && dest_root.restore_from_trash(trash_id, None).is_ok()
                {
                    report.restored_trash_entries = report.restored_trash_entries.saturating_add(1);
                    report
                        .destination_paths
                        .push(move_report.destination_relative_path.clone());
                }
            }
            TransferEntryOutcome::Skipped { .. } => {}
        }
    }
    report
}
