use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::UpdateError;
use super::changelog::{StructuredChangelog, parse_changelog};
use super::semver::{SemVer, VersionComparison, compare_versions};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_REPOSITORY: &str = "Zeyafix/zeex";
pub const DEFAULT_RELEASES_URL: &str = "https://api.github.com/repos/Zeyafix/zeex/releases/latest";
pub const MAX_RELEASE_METADATA_BYTES: usize = 512 * 1024;
pub const MAX_SHA256_FILE_BYTES: usize = 4 * 1024;
pub const MAX_UPDATE_ASSET_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpdatePlatform {
    AndroidArm,
    WindowsX64,
}

impl UpdatePlatform {
    #[must_use]
    pub const fn current() -> Option<Self> {
        #[cfg(target_os = "android")]
        {
            Some(Self::AndroidArm)
        }
        #[cfg(target_os = "windows")]
        {
            Some(Self::WindowsX64)
        }
        #[cfg(not(any(target_os = "android", target_os = "windows")))]
        {
            None
        }
    }

    #[must_use]
    pub fn expected_asset_name(self, version: &SemVer) -> String {
        match self {
            Self::AndroidArm => format!("ZeEx-{version}-android-arm.apk"),
            Self::WindowsX64 => format!("ZeEx-{version}-windows-x64.exe"),
        }
    }

    #[must_use]
    pub fn expected_sha256_name(self, version: &SemVer) -> String {
        format!("{}.sha256", self.expected_asset_name(version))
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::AndroidArm => "android-arm",
            Self::WindowsX64 => "windows-x64",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatus {
    UpToDate,
    UpdateAvailable,
    DowngradeBlocked,
    PrereleaseIgnored,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseAssetInfo {
    pub name: String,
    pub download_url: String,
    pub size_bytes: u64,
    pub sha256_name: String,
    pub sha256_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AvailableRelease {
    pub version: String,
    pub tag_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html_url: Option<String>,
    pub asset: ReleaseAssetInfo,
    pub changelog: StructuredChangelog,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckReport {
    pub current_version: String,
    pub platform: UpdatePlatform,
    pub status: UpdateStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<AvailableRelease>,
    pub message: String,
}

#[derive(Deserialize)]
struct GitHubAssetRaw {
    name: String,
    browser_download_url: String,
    size: u64,
}

#[derive(Deserialize)]
struct GitHubReleaseRaw {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAssetRaw>,
}

fn is_loopback_http_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed
            .split_once(']')
            .map_or("", |(ipv6, _)| ipv6)
            .to_ascii_lowercase()
    } else {
        authority
            .split_once(':')
            .map_or(authority, |(h, _)| h)
            .to_ascii_lowercase()
    };
    matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1")
}

pub fn validate_update_url(url: &str, allow_local_http: bool) -> Result<(), UpdateError> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.contains('\r')
        || trimmed.contains('\n')
        || trimmed.contains(char::is_whitespace)
    {
        return Err(UpdateError::InsecureUrl {
            url: url.to_owned(),
        });
    }
    if let Some(rest) = trimmed.strip_prefix("https://") {
        let authority = rest.split('/').next().unwrap_or("");
        if !authority.is_empty() && !authority.starts_with(':') {
            return Ok(());
        }
        return Err(UpdateError::InsecureUrl {
            url: url.to_owned(),
        });
    }
    if allow_local_http && is_loopback_http_url(trimmed) {
        return Ok(());
    }
    Err(UpdateError::InsecureUrl {
        url: url.to_owned(),
    })
}

fn select_release(bytes: &[u8]) -> Result<GitHubReleaseRaw, UpdateError> {
    if bytes.len() > MAX_RELEASE_METADATA_BYTES {
        return Err(UpdateError::MetadataTooLarge {
            bytes: bytes.len(),
            limit: MAX_RELEASE_METADATA_BYTES,
        });
    }
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|err| UpdateError::InvalidReleaseMetadata {
            detail: err.to_string(),
        })?;
    if value.is_array() {
        let releases: Vec<GitHubReleaseRaw> =
            serde_json::from_value(value).map_err(|err| UpdateError::InvalidReleaseMetadata {
                detail: err.to_string(),
            })?;
        releases
            .into_iter()
            .find(|rel| !rel.draft && !rel.prerelease)
            .ok_or_else(|| UpdateError::InvalidReleaseMetadata {
                detail: String::from("no published stable release found"),
            })
    } else {
        serde_json::from_value(value).map_err(|err| UpdateError::InvalidReleaseMetadata {
            detail: err.to_string(),
        })
    }
}

pub fn parse_github_release_json(
    json_bytes: &[u8],
    current_version: &str,
    platform: UpdatePlatform,
    allow_local_http: bool,
) -> Result<UpdateCheckReport, UpdateError> {
    let current = SemVer::parse(current_version)?;
    let raw = select_release(json_bytes)?;
    if raw.draft {
        return Err(UpdateError::InvalidReleaseMetadata {
            detail: String::from("draft releases cannot be installed"),
        });
    }
    let candidate = SemVer::parse(&raw.tag_name)?;
    if raw.prerelease && !current.is_prerelease() {
        return Ok(UpdateCheckReport {
            current_version: current.to_string(),
            platform,
            status: UpdateStatus::PrereleaseIgnored,
            latest_version: Some(candidate.to_string()),
            release: None,
            message: format!(
                "ZeEx v{current} is on the stable channel; prerelease v{candidate} skipped."
            ),
        });
    }
    match compare_versions(&current, &candidate) {
        VersionComparison::PrereleaseSkipped => Ok(UpdateCheckReport {
            current_version: current.to_string(),
            platform,
            status: UpdateStatus::PrereleaseIgnored,
            latest_version: Some(candidate.to_string()),
            release: None,
            message: format!(
                "ZeEx v{current} is on the stable channel; prerelease v{candidate} skipped."
            ),
        }),
        VersionComparison::Same => Ok(UpdateCheckReport {
            current_version: current.to_string(),
            platform,
            status: UpdateStatus::UpToDate,
            latest_version: Some(candidate.to_string()),
            release: None,
            message: format!("ZeEx v{current} is up to date."),
        }),
        VersionComparison::Downgrade => Ok(UpdateCheckReport {
            current_version: current.to_string(),
            platform,
            status: UpdateStatus::DowngradeBlocked,
            latest_version: Some(candidate.to_string()),
            release: None,
            message: format!(
                "Installed version v{current} is newer than published release v{candidate}; downgrade refused."
            ),
        }),
        VersionComparison::Upgrade => {
            build_upgrade_report(&current, &candidate, raw, platform, allow_local_http)
        }
    }
}

fn build_upgrade_report(
    current: &SemVer,
    candidate: &SemVer,
    raw: GitHubReleaseRaw,
    platform: UpdatePlatform,
    allow_local_http: bool,
) -> Result<UpdateCheckReport, UpdateError> {
    let expected_name = platform.expected_asset_name(candidate);
    let expected_sha_name = platform.expected_sha256_name(candidate);
    let asset = raw
        .assets
        .iter()
        .find(|item| item.name == expected_name)
        .ok_or_else(|| UpdateError::MissingPlatformAsset {
            expected: expected_name.clone(),
        })?;
    let sha_asset = raw
        .assets
        .iter()
        .find(|item| item.name == expected_sha_name)
        .ok_or_else(|| UpdateError::MissingChecksumAsset {
            expected: expected_sha_name.clone(),
        })?;
    validate_update_url(&asset.browser_download_url, allow_local_http)?;
    validate_update_url(&sha_asset.browser_download_url, allow_local_http)?;
    if asset.size == 0 || asset.size > MAX_UPDATE_ASSET_BYTES {
        return Err(UpdateError::AssetTooLarge {
            bytes: asset.size,
            limit: MAX_UPDATE_ASSET_BYTES,
        });
    }
    let changelog = parse_changelog(raw.body.as_deref().unwrap_or(""));
    let published_at = raw
        .published_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let html_url = raw
        .html_url
        .as_deref()
        .map(str::trim)
        .filter(|s| validate_update_url(s, allow_local_http).is_ok())
        .map(str::to_owned);
    let release = AvailableRelease {
        version: candidate.to_string(),
        tag_name: raw.tag_name,
        published_at,
        html_url,
        asset: ReleaseAssetInfo {
            name: asset.name.clone(),
            download_url: asset.browser_download_url.clone(),
            size_bytes: asset.size,
            sha256_name: sha_asset.name.clone(),
            sha256_url: sha_asset.browser_download_url.clone(),
        },
        changelog,
    };
    Ok(UpdateCheckReport {
        current_version: current.to_string(),
        platform,
        status: UpdateStatus::UpdateAvailable,
        latest_version: Some(candidate.to_string()),
        release: Some(release),
        message: format!("Update available: v{candidate} (installed v{current})."),
    })
}

pub fn parse_sha256_checksum(
    content: &str,
    expected_filename: &str,
) -> Result<String, UpdateError> {
    if content.len() > MAX_SHA256_FILE_BYTES {
        return Err(UpdateError::InvalidChecksumFile {
            detail: String::from("checksum file exceeds size limit"),
        });
    }
    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(UpdateError::InvalidChecksumFile {
                detail: String::from("expected 64-character hexadecimal SHA-256 digest"),
            });
        }
        if let Some(name_part) = parts.next() {
            let clean_name = name_part.trim_start_matches('*');
            let base = clean_name.rsplit(['/', '\\']).next().unwrap_or(clean_name);
            if base != expected_filename {
                continue;
            }
        }
        return Ok(hash.to_ascii_lowercase());
    }
    Err(UpdateError::InvalidChecksumFile {
        detail: format!("no SHA-256 entry matching {expected_filename}"),
    })
}

pub fn verify_sha256_hex(actual_hex: &str, expected_hex: &str) -> Result<(), UpdateError> {
    let actual = actual_hex.trim().to_ascii_lowercase();
    let expected = expected_hex.trim().to_ascii_lowercase();
    if actual.len() != 64
        || expected.len() != 64
        || !actual.bytes().all(|b| b.is_ascii_hexdigit())
        || !expected.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(UpdateError::ChecksumMismatch { expected, actual });
    }
    let mut diff = 0_u8;
    for (a, b) in actual.bytes().zip(expected.bytes()) {
        diff |= a ^ b;
    }
    if diff != 0 {
        return Err(UpdateError::ChecksumMismatch { expected, actual });
    }
    Ok(())
}

#[must_use]
pub fn format_asset_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes >= MIB {
        let whole = bytes / MIB;
        let tenths = ((bytes % MIB) * 10) / MIB;
        format!("{whole}.{tenths} MB")
    } else if bytes >= KIB {
        let whole = bytes / KIB;
        let tenths = ((bytes % KIB) * 10) / KIB;
        format!("{whole}.{tenths} KB")
    } else {
        format!("{bytes} B")
    }
}

#[must_use]
pub fn format_release_date(published_at: Option<&str>) -> String {
    let Some(raw) = published_at else {
        return String::new();
    };
    let trimmed = raw.trim();
    if trimmed.len() >= 10
        && let Some(date_part) = trimmed.get(..10)
    {
        return date_part.to_owned();
    }
    trimmed.to_owned()
}
