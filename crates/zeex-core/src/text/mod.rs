mod buffer;
mod document;
mod error;
mod format;
mod revision;

pub use buffer::{
    DEFAULT_MAX_UNDO_MEMORY_BYTES, MAX_UNDO_HISTORY, TextBufferLimits, TextEditorBuffer,
    TextEditorSnapshot,
};
pub use document::{
    DEFAULT_MAX_EDITABLE_TEXT_BYTES, DEFAULT_TEXT_WINDOW_BYTES, MAX_TEXT_WINDOW_BYTES,
    ReadOnlyTextDocument, TextDocument, TextOpenOptions, TextOpenOutcome, TextSaveMode,
    TextSaveReport, TextSaveRequest, TextWindow, open_text_document,
    open_text_document_with_options, read_text_window, save_text_document,
};
pub use error::{ConflictActualState, TextError};
pub use format::{BINARY_PROBE_BYTES, LineEndingStyle, UTF8_BOM, is_txt_file_name};
pub use revision::TextRevision;
