mod conflict;
mod naming;
mod store;
mod types;

pub use naming::generate_non_conflicting_name;
pub(crate) use store::TrashStoreCoordinator;
pub use types::{
    BatchTransferOutcome, BatchTransferReport, ConflictActionInput, ConflictOperation,
    ConflictPrompt, RestoreEntryOutcome, RestoreOutcome, SingleTransferOutcome,
    TransferEntryOutcome, TransferItem, TrashItemId, TrashItemMetadata, TrashReason,
};
