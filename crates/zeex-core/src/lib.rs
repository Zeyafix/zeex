#![forbid(unsafe_code)]

pub mod contract_export;
pub mod contracts;
pub mod fs;
pub mod image;
pub mod runtime;
pub mod session;
pub mod text;
pub mod transfer;
pub mod trash;
pub mod update;

pub use contracts::{
    CURRENT_CONTRACT_VERSION, ConflictPolicy, ConflictResolution, ContextAction, ContractVersion,
    CoreCommand, CoreEvent, DirectoryPage, DirectoryRange, MAX_DIRECTORY_ROWS,
    PcAccessTransportSettings, PcSessionInfo, PendingPcPairingInfo, SessionAction, SessionId,
    StorageEntryKind, TabId, TransportSecurityMode, ZeexError,
};
pub use fs::listing::{
    DirectoryListingStats, DirectoryRead, DirectoryReadResult, DirectoryReadTimings,
    MAX_DIRECTORY_INDEX_BYTES,
};
pub use fs::{
    AudioDetails, CopyReport, DEFAULT_IMAGE_DIMENSIONS_CACHE_CAPACITY,
    DEFAULT_PRIMARY_VOLUME_LABEL, DirectoryChildCounts, DirectoryEntryDetails, EntryDetailsCache,
    EntryInspectionJob, EntryInspectionResult, INTERNAL_TEMP_DIR_NAME, INTERNAL_TRASH_DIR_NAME,
    ImageDimensions, ImageDimensionsCache, MAX_INSPECT_ENTRIES_BATCH, MountedVolumeSpec,
    MoveReport, PRIMARY_VOLUME_ID, PathProtection, STAGING_COORD_LOCK_FILE_NAME,
    STREAM_COPY_BUFFER_BYTES, SourcePresence, StorageEntryMetadata, StorageRoot, StorageVolumeInfo,
    TEXT_SAVE_LOCK_FILE_NAME, TRANSFER_COPY_BUFFER_BYTES, ValidatedPath, VideoDetails,
    VolumeCapacity, VolumeId, VolumeRegistry, VolumeSyncDiff, default_primary_volume_label,
    is_protected_internal_path, validate_entry_name,
};
pub use image::{
    AudioFormat, DEFAULT_ANIMATION_FRAME_DELAY_MS, DEFAULT_ORPHAN_CHECK_BATCH_SIZE,
    DEFAULT_PREVIEW_CACHE_MAX_BYTES, DEFAULT_THUMBNAIL_CACHE_MAX_BYTES,
    DEFAULT_THUMBNAIL_DISK_CACHE_MAX_BYTES, DEFAULT_THUMBNAIL_MAX_DIMENSION,
    DEFAULT_THUMBNAIL_WEBP_QUALITY, DecodedVideoThumbnail, ElementaryVideoFrame, EntryThumbnail,
    EntryThumbnailJob, ExifOrientation, ImageAnimation, ImageAnimationFrame, ImageAnimationJob,
    ImageChangeEvent, ImageEngine, ImageEngineConfig, ImageFormat, ImageMetadata,
    ImageNavigationDirection, ImagePreview, ImagePreviewCache, ImagePreviewJob,
    ImageRotationReport, ImageSiblings, JpegRotationMode, MAX_ANIMATION_FRAME_DELAY_MS,
    MAX_ANIMATION_FRAMES, MAX_ANIMATION_PREVIEW_DIMENSION, MAX_ANIMATION_TOTAL_RGBA_BYTES,
    MAX_GIF_DECODE_BYTES, MAX_HEIF_CANVAS_PIXELS, MAX_HEIF_DECODE_BYTES,
    MAX_HEIF_SINGLE_DECODE_PIXELS, MAX_JPEG_DCT_ROTATION_MEMORY_BYTES,
    MAX_JPEG_PREVIEW_DECODE_BYTES, MAX_PNG_ROTATION_RGBA_BYTES, MAX_PREVIEW_DIMENSION,
    MAX_PREVIEW_RGBA_BYTES, MAX_SVG_ELEMENTS, MAX_SVG_FILE_BYTES, MAX_SVG_FILTER_ELEMENTS,
    MAX_SVG_USE_ELEMENTS, MAX_SVG_XML_DEPTH, MAX_THUMBNAIL_DIMENSION,
    MAX_THUMBNAIL_DISK_CACHE_MAX_BYTES, MAX_THUMBNAIL_RGBA_BYTES, MAX_WEBP_DECODE_BYTES,
    MIN_ANIMATION_FRAME_DELAY_MS, MIN_PREVIEW_DIMENSION, MIN_THUMBNAIL_DIMENSION,
    MIN_THUMBNAIL_DISK_CACHE_MAX_BYTES, OrphanPruneReport, PreviewCacheKey, PreviewCacheStats,
    PreviewRequest, RotationDirection, SourceFingerprint, ThumbnailCache, ThumbnailCacheKey,
    ThumbnailCacheStats, ThumbnailDiskCache, ThumbnailDiskCacheDiagnostics,
    ThumbnailDiskCacheSettings, ThumbnailDiskCacheStatus, ThumbnailDiskFormat,
    ThumbnailEncoderProvider, ThumbnailMediaKind, VideoElementaryCodec, VideoFormat,
    VideoThumbnailProvider, step_image_siblings, step_image_siblings_by,
};
pub use runtime::{
    CoreRuntime, EmptyTrashCompletion, EmptyTrashJob, LOCAL_RUNTIME_STATE_FILE_NAME,
    MAX_OPEN_TEXT_DOCUMENTS, MAX_OPEN_TEXT_MEMORY_BYTES, MAX_RUNTIME_STATE_BYTES,
    PersistedStateWrite, TransferJob, TransferJobOutcome, UploadOutcome,
};
pub use session::{
    BackActionOutcome, BreadcrumbSegment, ClientKind, ClipboardMode, ClosedTabRecord,
    FolderContextAction, FsChangeEvent, FsChangeKind, MAX_CLOSED_TABS, MAX_QUEUED_EVENTS,
    NavigateUpOutcome, SelectionContextAction, SelectionState, SessionClipboard,
    SessionContextActions, SessionEvent, SessionManager, SessionSnapshot, TabActiveView,
    TabSnapshot,
};
pub use text::{
    BINARY_PROBE_BYTES, ConflictActualState, DEFAULT_MAX_EDITABLE_TEXT_BYTES,
    DEFAULT_MAX_TEXT_SEARCH_MATCHES, DEFAULT_MAX_UNDO_MEMORY_BYTES, DEFAULT_TEXT_WINDOW_BYTES,
    LineEndingStyle, MAX_EDITABLE_TEXT_BYTES_LIMIT, MAX_TEXT_SEARCH_MATCHES,
    MAX_TEXT_SEARCH_QUERY_BYTES, MAX_TEXT_WINDOW_BYTES, MAX_UNDO_HISTORY, OpenedTextDocument,
    ReadOnlyTextDocument, TextBufferLimits, TextDocument, TextDocumentSaveMode, TextEditorBuffer,
    TextEditorSnapshot, TextError, TextOpenOptions, TextOpenOutcome, TextRevision, TextSaveMode,
    TextSaveReport, TextSaveRequest, TextSearchMatch, TextSearchMatches, TextSearchResult,
    TextSearchScope, TextSearchTarget, TextWindow, UTF8_BOM, check_text_revision, is_txt_file_name,
    open_text_document, open_text_document_with_options, read_text_window, save_text_document,
    search_text_case_insensitive,
};
pub use transfer::{
    ActiveTransferHandle, ActiveTransferRegistry, TransferProgress, TransferSource, TransferStatus,
};
pub use trash::{
    BatchTransferOutcome, BatchTransferReport, ConflictActionInput, ConflictOperation,
    ConflictPrompt, EmptyTrashReport, RestoreEntryOutcome, RestoreOutcome, SingleTransferOutcome,
    TRASH_LOCK_FILE_NAME, TransferEntryOutcome, TransferItem, TrashItemId, TrashItemMetadata,
    TrashReason, generate_non_conflicting_name,
};
pub use update::{
    APP_VERSION, AvailableRelease, ChangelogSection, ChangelogSectionKind, DEFAULT_RELEASES_URL,
    GITHUB_REPOSITORY, MAX_RELEASE_METADATA_BYTES, MAX_SHA256_FILE_BYTES, MAX_UPDATE_ASSET_BYTES,
    ReleaseAssetInfo, SemVer, StructuredChangelog, UpdateCheckReport, UpdateError, UpdatePlatform,
    UpdateStatus, VersionComparison, classify_conventional_subject, compare_versions,
    format_asset_size, format_release_date, format_structured_release_notes, parse_changelog,
    parse_github_release_json, parse_sha256_checksum, validate_update_url, verify_sha256_hex,
};
