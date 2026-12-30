mod buffer;
mod document;
mod error;
mod format;
mod revision;
mod search;

pub(crate) use buffer::PersistedTextEditorBuffer;
pub use buffer::{
    DEFAULT_MAX_UNDO_MEMORY_BYTES, MAX_UNDO_HISTORY, TextBufferLimits, TextEditorBuffer,
    TextEditorSnapshot,
};
pub use document::{
    DEFAULT_MAX_EDITABLE_TEXT_BYTES, DEFAULT_TEXT_WINDOW_BYTES, MAX_EDITABLE_TEXT_BYTES_LIMIT,
    MAX_TEXT_WINDOW_BYTES, OpenedTextDocument, ReadOnlyTextDocument, TextDocument,
    TextDocumentSaveMode, TextOpenOptions, TextOpenOutcome, TextSaveMode, TextSaveReport,
    TextSaveRequest, TextWindow, check_text_revision, open_text_document,
    open_text_document_with_options, read_text_window, save_text_document,
};
pub use error::{ConflictActualState, TextError};
pub use format::{BINARY_PROBE_BYTES, LineEndingStyle, UTF8_BOM, is_txt_file_name};
pub(crate) use format::{
    check_control_byte_ratio, check_no_nul_bytes, normalize_line_endings_to_lf,
};
pub use revision::TextRevision;
pub(crate) use revision::hash_bytes_hex;
pub use search::{
    DEFAULT_MAX_TEXT_SEARCH_MATCHES, MAX_TEXT_SEARCH_MATCHES, MAX_TEXT_SEARCH_QUERY_BYTES,
    TextSearchMatch, TextSearchMatches, TextSearchResult, TextSearchScope, TextSearchTarget,
    search_text_case_insensitive,
};
