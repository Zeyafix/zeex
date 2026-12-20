pub(crate) mod atomic;
pub(crate) mod confined;
pub(crate) mod error;
pub(crate) mod listing;
pub(crate) mod metadata;
pub(crate) mod operations;
pub(crate) mod path;

pub const STREAM_COPY_BUFFER_BYTES: usize = 64 * 1024;
pub const INTERNAL_TEMP_DIR_NAME: &str = ".zeex-temp";
pub const INTERNAL_TRASH_DIR_NAME: &str = ".zeex-trash";
pub const STAGING_COORD_LOCK_FILE_NAME: &str = "staging-coord.lock";
pub const TEXT_SAVE_LOCK_FILE_NAME: &str = "text-save.lock";

pub use metadata::StorageEntryMetadata;
pub use operations::{CopyReport, MoveReport};
pub use path::{StorageRoot, ValidatedPath, validate_entry_name};
