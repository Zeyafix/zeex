pub(crate) mod atomic;
pub(crate) mod confined;
pub(crate) mod cross_volume;
pub(crate) mod entry_details;
pub(crate) mod error;
mod folder_upload;
pub(crate) mod listing;
pub(crate) mod lock;
pub(crate) mod metadata;
pub(crate) mod operations;
pub(crate) mod path;
mod transfer;
pub(crate) mod volumes;

pub const STREAM_COPY_BUFFER_BYTES: usize = 64 * 1024;
pub const TRANSFER_COPY_BUFFER_BYTES: usize = 256 * 1024;
pub const INTERNAL_TEMP_DIR_NAME: &str = ".zeex-temp";
pub const INTERNAL_TRASH_DIR_NAME: &str = ".zeex-trash";
pub const STAGING_COORD_LOCK_FILE_NAME: &str = "staging-coord.lock";
pub const TEXT_SAVE_LOCK_FILE_NAME: &str = "text-save.lock";

pub use atomic::{PreparedEntry, StagedFile};
pub use entry_details::{
    AudioDetails, DEFAULT_IMAGE_DIMENSIONS_CACHE_CAPACITY, DirectoryChildCounts,
    DirectoryEntryDetails, EntryDetailsCache, EntryInspectionJob, EntryInspectionResult,
    ImageDimensions, ImageDimensionsCache, MAX_INSPECT_ENTRIES_BATCH, VideoDetails,
};
pub use folder_upload::StagedFolder;
pub use metadata::{PathProtection, StorageEntryMetadata};
pub use operations::{CopyReport, MoveReport};
pub use path::{
    SourcePresence, StorageRoot, ValidatedPath, is_protected_internal_path, validate_entry_name,
    validate_non_root_path,
};
pub use transfer::{FolderEntry, FolderPlan, MAX_FOLDER_PLAN_BYTES};
pub use volumes::{
    DEFAULT_PRIMARY_VOLUME_LABEL, MountedVolumeSpec, PRIMARY_VOLUME_ID, StorageVolumeInfo,
    VolumeCapacity, VolumeId, VolumeRegistry, VolumeSyncDiff, default_primary_volume_label,
};
