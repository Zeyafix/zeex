#![forbid(unsafe_code)]

pub mod contract_export;
pub mod contracts;
pub mod fs;
pub mod session;
pub mod trash;

pub use contracts::{
    CURRENT_CONTRACT_VERSION, ConflictPolicy, ConflictResolution, ContextAction, ContractVersion,
    CoreCommand, CoreEvent, PcAccessTransportSettings, SessionId, StorageEntryKind, TabId,
    TransportSecurityMode, ZeexError, execute_seed_command,
};
pub use fs::{
    CopyReport, INTERNAL_TEMP_DIR_NAME, INTERNAL_TRASH_DIR_NAME, MoveReport,
    STREAM_COPY_BUFFER_BYTES, StorageEntryMetadata, StorageRoot, ValidatedPath,
    validate_entry_name,
};
pub use session::{
    BackActionOutcome, BreadcrumbSegment, ClientKind, ClipboardMode, ClosedTabRecord,
    FolderContextAction, FsChangeEvent, FsChangeKind, MAX_CLOSED_TABS, MAX_QUEUED_EVENTS,
    NavigateUpOutcome, SelectionContextAction, SelectionState, SessionClipboard,
    SessionContextActions, SessionEvent, SessionManager, SessionSnapshot, TabSnapshot,
};
pub use trash::{
    BatchTransferOutcome, BatchTransferReport, ConflictActionInput, ConflictOperation,
    ConflictPrompt, RestoreOutcome, SingleTransferOutcome, TransferEntryOutcome, TransferItem,
    TrashItemId, TrashItemMetadata, TrashReason, generate_non_conflicting_name,
};
