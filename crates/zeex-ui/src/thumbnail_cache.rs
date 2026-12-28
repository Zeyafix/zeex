use zeex_core::{
    CoreCommand, DEFAULT_THUMBNAIL_DISK_CACHE_MAX_BYTES, SessionId, ThumbnailDiskCacheSettings,
    ThumbnailDiskCacheStatus,
};

use crate::format_byte_size;

pub const THUMBNAIL_DISK_CACHE_LIMIT_PRESETS_MIB: [u64; 7] = [16, 32, 64, 128, 256, 512, 1024];

#[must_use]
pub const fn mib_to_bytes(mib: u64) -> u64 {
    mib.saturating_mul(1024).saturating_mul(1024)
}

#[must_use]
pub fn get_thumbnail_disk_cache_status_command(session_id: &SessionId) -> CoreCommand {
    CoreCommand::GetThumbnailDiskCacheStatus {
        session_id: session_id.clone(),
    }
}

#[must_use]
pub fn update_thumbnail_disk_cache_settings_command(
    session_id: &SessionId,
    settings: ThumbnailDiskCacheSettings,
) -> CoreCommand {
    CoreCommand::UpdateThumbnailDiskCacheSettings {
        session_id: session_id.clone(),
        settings,
    }
}

#[must_use]
pub fn clear_thumbnail_disk_cache_command(session_id: &SessionId) -> CoreCommand {
    CoreCommand::ClearThumbnailDiskCache {
        session_id: session_id.clone(),
    }
}

#[must_use]
pub fn format_thumbnail_disk_cache_limit(bytes: u64) -> String {
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes >= GIB && bytes.is_multiple_of(GIB) {
        format!("{} GiB", bytes / GIB)
    } else if bytes >= MIB && bytes.is_multiple_of(MIB) {
        format!("{} MiB", bytes / MIB)
    } else {
        format_byte_size(bytes)
    }
}

#[must_use]
pub fn format_thumbnail_disk_cache_summary(status: ThumbnailDiskCacheStatus) -> String {
    let used = format_byte_size(status.used_bytes);
    let limit = format_thumbnail_disk_cache_limit(status.max_bytes);
    let state = if status.enabled { "On" } else { "Off" };
    let noun = if status.entry_count == 1 {
        "thumbnail"
    } else {
        "thumbnails"
    };
    format!(
        "{used} / {limit} · {} {noun} · Disk cache {state}",
        status.entry_count
    )
}

#[must_use]
pub fn format_thumbnail_disk_cache_settings_overview(
    status: Option<ThumbnailDiskCacheStatus>,
    connected: bool,
) -> String {
    if !connected {
        return String::from("Connect to a phone to view and manage its thumbnail disk cache.");
    }
    match status {
        Some(current) => format_thumbnail_disk_cache_summary(current),
        None => format!(
            "Loading phone thumbnail cache… (default limit {})",
            format_thumbnail_disk_cache_limit(DEFAULT_THUMBNAIL_DISK_CACHE_MAX_BYTES)
        ),
    }
}
