use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const NO_EXTENSION_KEY: &str = "(no extension)";
pub const WINDOWS_DEFAULT_HANDLER_ID: &str = "windows_default";
pub const WINDOWS_DEFAULT_HANDLER_LABEL: &str = "Windows default app";
pub const ZEEX_TEXT_EDITOR_LABEL: &str = "ZeEx Text Editor";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedFileHandler {
    ZeexTextEditor,
    #[serde(rename_all = "camelCase")]
    ExternalApp {
        handler_id: String,
        display_name: String,
    },
}

impl SavedFileHandler {
    #[must_use]
    pub fn display_label(&self) -> &str {
        match self {
            Self::ZeexTextEditor => ZEEX_TEXT_EDITOR_LABEL,
            Self::ExternalApp {
                display_name,
                handler_id,
            } => {
                if display_name.trim().is_empty() {
                    handler_id.as_str()
                } else {
                    display_name.as_str()
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileOpenAssociation {
    pub type_key: String,
    pub handler: SavedFileHandler,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileOpenPreferences {
    #[serde(default)]
    pub associations: BTreeMap<String, SavedFileHandler>,
}

const PREFS_HEADER: &str = "zeex-file-open-v1";

impl FileOpenPreferences {
    #[must_use]
    pub fn decode(raw: &str) -> Self {
        let mut prefs = Self::default();
        let mut lines = raw.lines();
        if lines.next().map(str::trim) != Some(PREFS_HEADER) {
            return prefs;
        }
        for line in lines {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut parts = trimmed.splitn(4, '\t');
            let Some(type_key) = parts.next() else {
                continue;
            };
            let Some(kind) = parts.next() else {
                continue;
            };
            match kind {
                "zeex_text_editor" => prefs.set(type_key, SavedFileHandler::ZeexTextEditor),
                "external_app" => {
                    let Some(handler_id) = parts.next().filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    let display_name = parts.next().filter(|s| !s.is_empty()).unwrap_or(handler_id);
                    prefs.set(
                        type_key,
                        SavedFileHandler::ExternalApp {
                            handler_id: handler_id.to_owned(),
                            display_name: display_name.to_owned(),
                        },
                    );
                }
                _ => {}
            }
        }
        prefs
    }

    #[must_use]
    pub fn encode(&self) -> String {
        let mut out = String::from(PREFS_HEADER);
        out.push('\n');
        for (type_key, handler) in &self.associations {
            if !is_valid_type_key(type_key) {
                continue;
            }
            match handler {
                SavedFileHandler::ZeexTextEditor => {
                    out.push_str(type_key);
                    out.push_str("\tzeex_text_editor\n");
                }
                SavedFileHandler::ExternalApp {
                    handler_id,
                    display_name,
                } => {
                    let safe_id = sanitize_field(handler_id);
                    let safe_name = sanitize_field(display_name);
                    if !safe_id.is_empty() {
                        out.push_str(type_key);
                        out.push_str("\texternal_app\t");
                        out.push_str(&safe_id);
                        out.push('\t');
                        out.push_str(if safe_name.is_empty() {
                            &safe_id
                        } else {
                            &safe_name
                        });
                        out.push('\n');
                    }
                }
            }
        }
        out
    }

    pub fn retain_valid(&mut self) {
        self.associations.retain(|key, _| is_valid_type_key(key));
    }

    #[must_use]
    pub fn get_for_file(&self, file_name: &str) -> Option<&SavedFileHandler> {
        let key = file_type_key(file_name);
        self.associations.get(&key)
    }

    #[must_use]
    pub fn get_for_key(&self, type_key: &str) -> Option<&SavedFileHandler> {
        self.associations.get(&normalize_type_key(type_key))
    }

    pub fn set(&mut self, type_key: &str, handler: SavedFileHandler) {
        let normalized = normalize_type_key(type_key);
        if is_valid_type_key(&normalized) {
            self.associations.insert(normalized, handler);
        }
    }

    pub fn remove(&mut self, type_key: &str) -> bool {
        self.associations
            .remove(&normalize_type_key(type_key))
            .is_some()
    }

    pub fn clear(&mut self) {
        self.associations.clear();
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.associations.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.associations.len()
    }

    #[must_use]
    pub fn list(&self) -> Vec<FileOpenAssociation> {
        self.associations
            .iter()
            .map(|(type_key, handler)| FileOpenAssociation {
                type_key: type_key.clone(),
                handler: handler.clone(),
            })
            .collect()
    }
}

fn sanitize_field(value: &str) -> String {
    value
        .chars()
        .filter(|&ch| ch != '\t' && ch != '\r' && ch != '\n')
        .collect::<String>()
        .trim()
        .to_owned()
}

fn is_valid_type_key(key: &str) -> bool {
    key == NO_EXTENSION_KEY
        || (key.starts_with('.')
            && key.len() > 1
            && key.len() <= 32
            && key
                .bytes()
                .skip(1)
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'))
}

#[must_use]
pub fn normalize_type_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(NO_EXTENSION_KEY) {
        return NO_EXTENSION_KEY.to_owned();
    }
    let lowered = trimmed.to_ascii_lowercase();
    let candidate = if lowered.starts_with('.') {
        lowered
    } else {
        format!(".{lowered}")
    };
    if is_valid_type_key(&candidate) {
        candidate
    } else {
        NO_EXTENSION_KEY.to_owned()
    }
}

#[must_use]
pub fn file_type_key(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let Some((stem, ext)) = base.rsplit_once('.') else {
        return NO_EXTENSION_KEY.to_owned();
    };
    if stem.is_empty() || ext.is_empty() {
        return NO_EXTENSION_KEY.to_owned();
    }
    normalize_type_key(ext)
}

#[must_use]
pub fn detect_mime_type(name: &str) -> &'static str {
    let key = file_type_key(name);
    match key.as_str() {
        ".txt" | ".log" | ".ini" | ".cfg" | ".conf" | ".toml" | ".rs" | ".kt" | ".java" | ".py"
        | ".c" | ".h" | ".cpp" | ".sh" | ".ps1" | ".ts" | ".tsx" | ".jsx" | ".gitignore"
        | ".env" => "text/plain",
        ".md" | ".markdown" => "text/markdown",
        ".json" => "application/json",
        ".xml" => "application/xml",
        ".yaml" | ".yml" => "text/yaml",
        ".csv" => "text/csv",
        ".html" | ".htm" => "text/html",
        ".css" => "text/css",
        ".js" | ".mjs" => "text/javascript",
        ".pdf" => "application/pdf",
        ".zip" => "application/zip",
        ".tar" => "application/x-tar",
        ".gz" => "application/gzip",
        ".7z" => "application/x-7z-compressed",
        ".rar" => "application/vnd.rar",
        ".mp3" => "audio/mpeg",
        ".wav" => "audio/wav",
        ".ogg" => "audio/ogg",
        ".flac" => "audio/flac",
        ".m4a" => "audio/mp4",
        ".mp4" | ".m4v" => "video/mp4",
        ".mkv" => "video/x-matroska",
        ".webm" => "video/webm",
        ".avi" => "video/x-msvideo",
        ".mov" => "video/quicktime",
        ".apk" => "application/vnd.android.package-archive",
        ".doc" => "application/msword",
        ".docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ".xls" => "application/vnd.ms-excel",
        ".xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ".ppt" => "application/vnd.ms-powerpoint",
        ".pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
}
