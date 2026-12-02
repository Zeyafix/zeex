mod atomic;
mod error;
mod metadata;
mod operations;
mod path;

pub const STREAM_COPY_BUFFER_BYTES: usize = 64 * 1024;
pub const INTERNAL_TEMP_DIR_NAME: &str = ".zeex-temp";

pub use metadata::StorageEntryMetadata;
pub use operations::{CopyReport, MoveReport};
pub use path::{StorageRoot, ValidatedPath, validate_entry_name};
