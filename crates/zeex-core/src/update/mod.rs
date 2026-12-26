pub mod changelog;
pub mod release;
pub mod semver;

use thiserror::Error;

pub use changelog::{
    ChangelogSection, ChangelogSectionKind, StructuredChangelog, classify_conventional_subject,
    format_structured_release_notes, parse_changelog,
};
pub use release::{
    APP_VERSION, AvailableRelease, DEFAULT_RELEASES_URL, GITHUB_REPOSITORY,
    MAX_RELEASE_METADATA_BYTES, MAX_SHA256_FILE_BYTES, MAX_UPDATE_ASSET_BYTES, ReleaseAssetInfo,
    UpdateCheckReport, UpdatePlatform, UpdateStatus, format_asset_size, format_release_date,
    parse_github_release_json, parse_sha256_checksum, validate_update_url, verify_sha256_hex,
};
pub use semver::{SemVer, VersionComparison, compare_versions};

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum UpdateError {
    #[error("invalid semantic version: {version}")]
    InvalidVersion { version: String },

    #[error("release URL must use HTTPS: {url}")]
    InsecureUrl { url: String },

    #[error("release metadata exceeds {limit} bytes (got {bytes} bytes)")]
    MetadataTooLarge { bytes: usize, limit: usize },

    #[error("invalid release metadata: {detail}")]
    InvalidReleaseMetadata { detail: String },

    #[error("missing release asset {expected}")]
    MissingPlatformAsset { expected: String },

    #[error("missing SHA-256 checksum asset {expected}")]
    MissingChecksumAsset { expected: String },

    #[error("release asset size {bytes} bytes is invalid or exceeds limit {limit} bytes")]
    AssetTooLarge { bytes: u64, limit: u64 },

    #[error("invalid SHA-256 checksum file: {detail}")]
    InvalidChecksumFile { detail: String },

    #[error("SHA-256 checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },
}
