use std::path::Path;

use zeex_core::{AudioFormat, CoreCommand, ImageFormat, SessionId, TabId, VideoFormat};

use crate::format_byte_size;

#[must_use]
pub fn is_inspectable_image_name(name: &str) -> bool {
    ImageFormat::from_path(Path::new(name)).is_some()
}

#[must_use]
pub fn is_video_file_name(name: &str) -> bool {
    VideoFormat::from_path(Path::new(name)).is_some()
}

#[must_use]
pub fn is_audio_file_name(name: &str) -> bool {
    AudioFormat::from_path(Path::new(name)).is_some()
}

#[must_use]
pub fn is_thumbnailable_name(name: &str) -> bool {
    is_inspectable_image_name(name) || is_video_file_name(name)
}

#[must_use]
pub fn is_inspectable_entry_name(name: &str) -> bool {
    is_inspectable_image_name(name) || is_video_file_name(name) || is_audio_file_name(name)
}

#[must_use]
pub fn inspect_entries_command(
    session_id: &SessionId,
    tab_id: &TabId,
    paths: Vec<String>,
) -> CoreCommand {
    CoreCommand::InspectDirectoryEntries {
        session_id: session_id.clone(),
        tab_id: tab_id.clone(),
        paths,
    }
}

#[must_use]
pub fn load_entry_thumbnail_command(
    session_id: &SessionId,
    tab_id: &TabId,
    path: String,
    max_size: u32,
) -> CoreCommand {
    CoreCommand::LoadEntryThumbnail {
        session_id: session_id.clone(),
        tab_id: tab_id.clone(),
        path,
        max_size,
    }
}

const SECONDS_PER_DAY: i64 = 86_400;
const SECONDS_PER_HOUR: i64 = 3_600;
const SECONDS_PER_MINUTE: i64 = 60;
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct CivilDateTime {
    pub year: i64,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
}

#[must_use]
pub fn unix_secs_to_civil_datetime(unix_secs: u64, tz_offset_secs: i32) -> Option<CivilDateTime> {
    let base = i64::try_from(unix_secs).ok()?;
    let adjusted = base.checked_add(i64::from(tz_offset_secs))?;
    let days = adjusted.div_euclid(SECONDS_PER_DAY);
    let secs_of_day = adjusted.rem_euclid(SECONDS_PER_DAY);
    let hour = u8::try_from(secs_of_day / SECONDS_PER_HOUR).ok()?;
    let minute = u8::try_from((secs_of_day % SECONDS_PER_HOUR) / SECONDS_PER_MINUTE).ok()?;
    let (year, month, day) = civil_from_days(days)?;
    Some(CivilDateTime {
        year,
        month,
        day,
        hour,
        minute,
    })
}

fn civil_from_days(days_since_epoch: i64) -> Option<(i64, u8, u8)> {
    let z = days_since_epoch.checked_add(719_468)?;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    Some((year, u8::try_from(month).ok()?, u8::try_from(day).ok()?))
}

#[must_use]
pub fn format_modified_timestamp(unix_secs: u64, tz_offset_secs: i32) -> Option<String> {
    let dt = unix_secs_to_civil_datetime(unix_secs, tz_offset_secs)?;
    let month_index = usize::from(dt.month.checked_sub(1)?);
    let month_name = *MONTHS.get(month_index)?;
    Some(format!(
        "{} {month_name} {} {:02}:{:02}",
        dt.day, dt.year, dt.hour, dt.minute
    ))
}

#[must_use]
pub fn format_image_dimensions(width: u32, height: u32) -> String {
    format!("{width}×{height}")
}

#[must_use]
pub fn format_audio_bitrate(bitrate_kbps: u32) -> String {
    format!("{bitrate_kbps} kbps")
}

fn duration_parts_from_ms(duration_ms: u64) -> (u64, u64, u64) {
    let total_secs = duration_ms.saturating_add(500) / 1_000;
    let hours = total_secs / 3_600;
    let minutes = (total_secs % 3_600) / 60;
    let seconds = total_secs % 60;
    (hours, minutes, seconds)
}

#[must_use]
pub fn format_video_duration(duration_ms: u64) -> String {
    let (hours, minutes, seconds) = duration_parts_from_ms(duration_ms);
    let mut parts = Vec::with_capacity(3);
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes > 0 {
        parts.push(format!("{minutes}m"));
    }
    if seconds > 0 || parts.is_empty() {
        parts.push(format!("{seconds}s"));
    }
    parts.join(" ")
}

#[must_use]
pub fn format_video_duration_accessible(duration_ms: u64) -> String {
    let (hours, minutes, seconds) = duration_parts_from_ms(duration_ms);
    let mut parts = Vec::with_capacity(3);
    if hours > 0 {
        parts.push(format_count_unit(hours, "hour", "hours"));
    }
    if minutes > 0 {
        parts.push(format_count_unit(minutes, "minute", "minutes"));
    }
    if seconds > 0 || parts.is_empty() {
        parts.push(format_count_unit(seconds, "second", "seconds"));
    }
    parts.join(", ")
}

fn format_count_unit(count: u64, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {plural}")
    }
}

#[must_use]
pub fn format_folder_counts_subtitle(folder_count: u64, file_count: u64) -> String {
    match (folder_count, file_count) {
        (0, 0) => String::from("Empty"),
        (folders, 0) => format_count_unit(folders, "folder", "folders"),
        (0, files) => format_count_unit(files, "file", "files"),
        (folders, files) => format!(
            "{} · {}",
            format_count_unit(folders, "folder", "folders"),
            format_count_unit(files, "file", "files")
        ),
    }
}

#[must_use]
pub fn format_folder_counts_accessible(folder_count: u64, file_count: u64) -> String {
    match (folder_count, file_count) {
        (0, 0) => String::from("Empty"),
        (folders, 0) => format_count_unit(folders, "folder", "folders"),
        (0, files) => format_count_unit(files, "file", "files"),
        (folders, files) => format!(
            "{}, {}",
            format_count_unit(folders, "folder", "folders"),
            format_count_unit(files, "file", "files")
        ),
    }
}

#[must_use]
pub fn format_file_metadata_subtitle(
    size_bytes: u64,
    modified_unix_secs: Option<u64>,
    image_dimensions: Option<(u32, u32)>,
    tz_offset_secs: i32,
) -> String {
    let mut parts = Vec::with_capacity(3);
    if let Some((width, height)) = image_dimensions
        && width > 0
        && height > 0
    {
        parts.push(format_image_dimensions(width, height));
    }
    parts.push(format_byte_size(size_bytes));
    if let Some(secs) = modified_unix_secs
        && let Some(formatted) = format_modified_timestamp(secs, tz_offset_secs)
    {
        parts.push(formatted);
    }
    parts.join(" · ")
}

#[must_use]
pub fn format_file_metadata_accessible(
    size_bytes: u64,
    modified_unix_secs: Option<u64>,
    image_dimensions: Option<(u32, u32)>,
    tz_offset_secs: i32,
) -> String {
    let mut parts = Vec::with_capacity(3);
    if let Some((width, height)) = image_dimensions
        && width > 0
        && height > 0
    {
        parts.push(format!("{width} by {height}"));
    }
    parts.push(format_byte_size(size_bytes));
    if let Some(secs) = modified_unix_secs
        && let Some(formatted) = format_modified_timestamp(secs, tz_offset_secs)
    {
        parts.push(formatted);
    }
    parts.join(", ")
}
