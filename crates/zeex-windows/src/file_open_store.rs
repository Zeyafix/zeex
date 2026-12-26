#[cfg(any(windows, test))]
use std::fs;
#[cfg(windows)]
use std::path::PathBuf;
#[cfg(windows)]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(any(windows, test))]
use zeex_ui::FileOpenPreferences;

pub(crate) const MAX_EXTERNAL_OPEN_BYTES: u64 = 64 * 1024 * 1024;
#[cfg(windows)]
static STAGE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[cfg(windows)]
fn prefs_file_path() -> PathBuf {
    if let Some(override_path) = std::env::var_os("ZEEX_FILE_OPEN_PREFS_PATH")
        && !override_path.is_empty()
    {
        return PathBuf::from(override_path);
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA")
        && !local_app_data.is_empty()
    {
        return PathBuf::from(local_app_data)
            .join("ZeEx")
            .join("file-open-prefs.txt");
    }
    std::env::temp_dir()
        .join("zeex-app")
        .join("file-open-prefs.txt")
}

#[cfg(windows)]
pub(crate) fn temp_open_dir() -> PathBuf {
    if let Some(override_dir) = std::env::var_os("ZEEX_TEMP_OPEN_DIR")
        && !override_dir.is_empty()
    {
        return PathBuf::from(override_dir);
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA")
        && !local_app_data.is_empty()
    {
        return PathBuf::from(local_app_data).join("ZeEx").join("temp-open");
    }
    std::env::temp_dir().join("zeex-app").join("temp-open")
}

#[cfg(windows)]
pub(crate) fn load_file_open_prefs() -> FileOpenPreferences {
    let path = prefs_file_path();
    fs::read_to_string(&path).map_or_else(
        |_| FileOpenPreferences::default(),
        |raw| FileOpenPreferences::decode(&raw),
    )
}

#[cfg(windows)]
pub(crate) fn save_file_open_prefs(prefs: &FileOpenPreferences) {
    let path = prefs_file_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, prefs.encode()).is_ok() {
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        let _ = fs::rename(&tmp, &path);
    }
}

#[cfg(windows)]
fn sanitize_stage_name(file_name: &str) -> String {
    let base = file_name.rsplit(['/', '\\']).next().unwrap_or("file");
    let cleaned: String = base
        .chars()
        .map(|ch| {
            if matches!(
                ch,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'
            ) {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches([' ', '.']);
    if trimmed.is_empty() {
        String::from("file")
    } else {
        trimmed.to_owned()
    }
}

#[cfg(windows)]
pub(crate) fn stage_temp_open_path(file_name: &str) -> PathBuf {
    let dir = temp_open_dir();
    let _ = fs::create_dir_all(&dir);
    let seq = STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let safe_name = sanitize_stage_name(file_name);
    let sub = dir.join(format!("{}-{seq}", std::process::id()));
    let _ = fs::create_dir_all(&sub);
    sub.join(safe_name)
}

#[cfg(windows)]
pub(crate) fn cleanup_temp_open_dir() {
    let dir = temp_open_dir();
    if dir.exists() {
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
pub(crate) fn load_prefs_from(path: &std::path::Path) -> FileOpenPreferences {
    fs::read_to_string(path).map_or_else(
        |_| FileOpenPreferences::default(),
        |raw| FileOpenPreferences::decode(&raw),
    )
}
