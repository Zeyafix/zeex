use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

pub const WORKSPACE_UI_STATE_SCHEMA_VERSION: u32 = 1;
pub const MAX_WORKSPACE_UI_STATE_BYTES: usize = 256 * 1024;
pub const MAX_WORKSPACE_UI_TABS: usize = 64;
const MAX_READ_ONLY_HISTORY: usize = 64;
const WORKSPACE_HEADER: &str = "zeex-workspace-ui-v1";

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedTextViewport {
    #[serde(default)]
    pub selection_start: u32,
    #[serde(default)]
    pub selection_end: u32,
    #[serde(default)]
    pub scroll_pos: i32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_only_history: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedImageViewport {
    pub path: String,
    #[serde(default = "default_zoom_permille")]
    pub zoom_permille: u32,
    #[serde(default)]
    pub pan_x_milli: i32,
    #[serde(default)]
    pub pan_y_milli: i32,
}

const fn default_zoom_permille() -> u32 {
    1000
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedTabUiState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_volume_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_path: Option<String>,
    #[serde(default)]
    pub folder_first_visible: u32,
    #[serde(default)]
    pub folder_top_px: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<PersistedTextViewport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<PersistedImageViewport>,
}

impl PersistedTabUiState {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.folder_first_visible == 0
            && self.folder_top_px == 0
            && self.text.is_none()
            && self.image.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceUiState {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dark_theme: Option<bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tabs: BTreeMap<String, PersistedTabUiState>,
}

const fn default_schema_version() -> u32 {
    WORKSPACE_UI_STATE_SCHEMA_VERSION
}

impl Default for WorkspaceUiState {
    fn default() -> Self {
        Self {
            schema_version: WORKSPACE_UI_STATE_SCHEMA_VERSION,
            dark_theme: None,
            tabs: BTreeMap::new(),
        }
    }
}

fn clean_field(raw: &str) -> String {
    raw.chars()
        .filter(|&ch| ch != '\t' && ch != '\r' && ch != '\n')
        .collect::<String>()
        .trim()
        .to_owned()
}

fn clean_path_field(raw: &str) -> String {
    raw.chars()
        .filter(|&ch| ch != '\t' && ch != '\r' && ch != '\n')
        .collect()
}

fn parse_history(raw: &str) -> Vec<u64> {
    if raw.is_empty() {
        return Vec::new();
    }
    raw.split(',')
        .filter_map(|item| item.parse::<u64>().ok())
        .take(MAX_READ_ONLY_HISTORY)
        .collect()
}

impl WorkspaceUiState {
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Self {
        if bytes.is_empty() || bytes.len() > MAX_WORKSPACE_UI_STATE_BYTES {
            return Self::default();
        }
        let Ok(raw) = std::str::from_utf8(bytes) else {
            return Self::default();
        };
        let mut lines = raw.lines();
        if lines.next().map(str::trim) != Some(WORKSPACE_HEADER) {
            return Self::default();
        }
        let mut state = Self::default();
        for line in lines {
            let trimmed = line.trim_end_matches('\r');
            if trimmed.is_empty() {
                continue;
            }
            state.parse_record(trimmed);
        }
        state.sanitize();
        state
    }

    fn parse_record(&mut self, line: &str) {
        let mut parts = line.split('\t');
        let Some(kind) = parts.next() else {
            return;
        };
        match kind {
            "theme" => match parts.next() {
                Some("1") => self.dark_theme = Some(true),
                Some("0") => self.dark_theme = Some(false),
                _ => {}
            },
            "scroll" => {
                if let (Some(tab), Some(first), Some(top)) =
                    (parts.next(), parts.next(), parts.next())
                    && let (Ok(first_v), Ok(top_v)) = (first.parse::<u32>(), top.parse::<i32>())
                {
                    self.set_folder_scroll(tab, first_v, top_v);
                }
            }
            "scroll2" => {
                if let (Some(tab), Some(first), Some(top), Some(volume_id), Some(path)) = (
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                ) && let (Ok(first_v), Ok(top_v)) = (first.parse::<u32>(), top.parse::<i32>())
                {
                    self.set_folder_scroll_for(tab, volume_id, path, first_v, top_v);
                }
            }
            "text" => {
                if let (Some(tab), Some(s0), Some(s1), Some(pos)) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                    && let (Ok(sel_start), Ok(sel_end), Ok(scroll_pos)) =
                        (s0.parse::<u32>(), s1.parse::<u32>(), pos.parse::<i32>())
                {
                    let history = parts.next().map_or_else(Vec::new, parse_history);
                    self.set_text_viewport(
                        tab,
                        PersistedTextViewport {
                            selection_start: sel_start,
                            selection_end: sel_end,
                            scroll_pos,
                            read_only_history: history,
                        },
                    );
                }
            }
            "image" => {
                if let (Some(tab), Some(zoom), Some(px), Some(py), Some(path)) = (
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                ) && let (Ok(zoom_p), Ok(pan_x), Ok(pan_y)) =
                    (zoom.parse::<u32>(), px.parse::<i32>(), py.parse::<i32>())
                {
                    self.set_image_viewport(
                        tab,
                        PersistedImageViewport {
                            path: path.to_owned(),
                            zoom_permille: zoom_p,
                            pan_x_milli: pan_x,
                            pan_y_milli: pan_y,
                        },
                    );
                }
            }
            _ => {}
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let mut clean = self.clone();
        clean.schema_version = WORKSPACE_UI_STATE_SCHEMA_VERSION;
        clean.sanitize();
        let mut out = String::from(WORKSPACE_HEADER);
        out.push('\n');
        if let Some(dark) = clean.dark_theme {
            out.push_str(if dark { "theme\t1\n" } else { "theme\t0\n" });
        }
        for (tab_id, entry) in &clean.tabs {
            let safe_tab = clean_field(tab_id);
            if safe_tab.is_empty() {
                continue;
            }
            if entry.folder_first_visible != 0 || entry.folder_top_px != 0 {
                if let (Some(volume_id), Some(path)) = (&entry.folder_volume_id, &entry.folder_path)
                {
                    let safe_vol = clean_field(volume_id);
                    let safe_path = clean_path_field(path);
                    if !safe_vol.is_empty() {
                        let _ = writeln!(
                            out,
                            "scroll2\t{safe_tab}\t{}\t{}\t{safe_vol}\t{safe_path}",
                            entry.folder_first_visible, entry.folder_top_px
                        );
                    }
                } else {
                    let _ = writeln!(
                        out,
                        "scroll\t{safe_tab}\t{}\t{}",
                        entry.folder_first_visible, entry.folder_top_px
                    );
                }
            }
            if let Some(text) = &entry.text {
                let hist = text
                    .read_only_history
                    .iter()
                    .map(u64::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                let _ = writeln!(
                    out,
                    "text\t{safe_tab}\t{}\t{}\t{}\t{hist}",
                    text.selection_start, text.selection_end, text.scroll_pos
                );
            }
            if let Some(image) = &entry.image {
                let safe_path = clean_field(&image.path);
                if !safe_path.is_empty() {
                    let _ = writeln!(
                        out,
                        "image\t{safe_tab}\t{}\t{}\t{}\t{safe_path}",
                        image.zoom_permille, image.pan_x_milli, image.pan_y_milli
                    );
                }
            }
        }
        let encoded = out.into_bytes();
        if encoded.len() > MAX_WORKSPACE_UI_STATE_BYTES {
            return Err(format!(
                "workspace UI state exceeds {MAX_WORKSPACE_UI_STATE_BYTES} bytes"
            ));
        }
        Ok(encoded)
    }

    pub fn set_dark_theme(&mut self, dark: bool) {
        self.dark_theme = Some(dark);
    }

    pub fn set_folder_scroll(&mut self, tab_id: &str, first_visible: u32, top_px: i32) {
        let safe = clean_field(tab_id);
        if safe.is_empty() {
            return;
        }
        let entry = self.tabs.entry(safe.clone()).or_default();
        entry.folder_volume_id = None;
        entry.folder_path = None;
        entry.folder_first_visible = first_visible;
        entry.folder_top_px = top_px;
        if entry.is_empty() {
            self.tabs.remove(&safe);
        } else {
            self.enforce_tab_cap();
        }
    }

    pub fn set_folder_scroll_for(
        &mut self,
        tab_id: &str,
        volume_id: &str,
        path: &str,
        first_visible: u32,
        top_px: i32,
    ) {
        let safe = clean_field(tab_id);
        let safe_vol = clean_field(volume_id);
        if safe.is_empty() || safe_vol.is_empty() {
            return;
        }
        let entry = self.tabs.entry(safe.clone()).or_default();
        if first_visible == 0 && top_px == 0 {
            entry.folder_volume_id = None;
            entry.folder_path = None;
            entry.folder_first_visible = 0;
            entry.folder_top_px = 0;
        } else {
            entry.folder_volume_id = Some(safe_vol);
            entry.folder_path = Some(clean_path_field(path));
            entry.folder_first_visible = first_visible;
            entry.folder_top_px = top_px;
        }
        if entry.is_empty() {
            self.tabs.remove(&safe);
        } else {
            self.enforce_tab_cap();
        }
    }

    #[must_use]
    pub fn folder_scroll(&self, tab_id: &str) -> Option<(u32, i32)> {
        let entry = self.tabs.get(tab_id)?;
        Some((entry.folder_first_visible, entry.folder_top_px))
    }

    #[must_use]
    pub fn folder_scroll_for(
        &self,
        tab_id: &str,
        volume_id: &str,
        path: &str,
    ) -> Option<(u32, i32)> {
        let entry = self.tabs.get(tab_id)?;
        if entry.folder_first_visible == 0 && entry.folder_top_px == 0 {
            return None;
        }
        if entry.folder_volume_id.as_deref() == Some(volume_id)
            && entry.folder_path.as_deref() == Some(path)
        {
            Some((entry.folder_first_visible, entry.folder_top_px))
        } else {
            None
        }
    }

    pub fn set_text_viewport(&mut self, tab_id: &str, mut viewport: PersistedTextViewport) {
        let safe = clean_field(tab_id);
        if safe.is_empty() {
            return;
        }
        if viewport.read_only_history.len() > MAX_READ_ONLY_HISTORY {
            let drain_count = viewport.read_only_history.len() - MAX_READ_ONLY_HISTORY;
            viewport.read_only_history.drain(..drain_count);
        }
        if viewport.scroll_pos < 0 {
            viewport.scroll_pos = 0;
        }
        let entry = self.tabs.entry(safe).or_default();
        entry.text = Some(viewport);
        self.enforce_tab_cap();
    }

    #[must_use]
    pub fn text_viewport(&self, tab_id: &str) -> Option<&PersistedTextViewport> {
        self.tabs.get(tab_id)?.text.as_ref()
    }

    pub fn clear_text_viewport(&mut self, tab_id: &str) {
        if let Some(entry) = self.tabs.get_mut(tab_id) {
            entry.text = None;
            if entry.is_empty() {
                self.tabs.remove(tab_id);
            }
        }
    }

    pub fn set_image_viewport(&mut self, tab_id: &str, mut viewport: PersistedImageViewport) {
        let safe = clean_field(tab_id);
        viewport.path = clean_field(&viewport.path);
        if safe.is_empty() || viewport.path.is_empty() {
            return;
        }
        viewport.zoom_permille = viewport.zoom_permille.clamp(1000, 8000);
        let entry = self.tabs.entry(safe).or_default();
        entry.image = Some(viewport);
        self.enforce_tab_cap();
    }

    #[must_use]
    pub fn image_viewport(&self, tab_id: &str) -> Option<&PersistedImageViewport> {
        self.tabs.get(tab_id)?.image.as_ref()
    }

    pub fn clear_image_viewport(&mut self, tab_id: &str) {
        if let Some(entry) = self.tabs.get_mut(tab_id) {
            entry.image = None;
            if entry.is_empty() {
                self.tabs.remove(tab_id);
            }
        }
    }

    pub fn forget_tab(&mut self, tab_id: &str) {
        self.tabs.remove(tab_id);
    }

    pub fn retain_tabs(&mut self, live_tab_ids: &BTreeSet<String>) {
        self.tabs.retain(|tab_id, _| live_tab_ids.contains(tab_id));
    }

    pub fn clear_tabs(&mut self) {
        self.tabs.clear();
    }

    fn sanitize(&mut self) {
        self.tabs.retain(|tab_id, entry| {
            if clean_field(tab_id).is_empty() {
                return false;
            }
            if entry.folder_first_visible == 0 && entry.folder_top_px == 0 {
                entry.folder_volume_id = None;
                entry.folder_path = None;
            } else if let Some(vol) = &mut entry.folder_volume_id {
                *vol = clean_field(vol);
                if vol.is_empty() {
                    entry.folder_volume_id = None;
                    entry.folder_path = None;
                } else if let Some(path) = &mut entry.folder_path {
                    *path = clean_path_field(path);
                } else {
                    entry.folder_volume_id = None;
                }
            } else {
                entry.folder_path = None;
            }
            if let Some(text) = &mut entry.text {
                if text.read_only_history.len() > MAX_READ_ONLY_HISTORY {
                    let drop_n = text.read_only_history.len() - MAX_READ_ONLY_HISTORY;
                    text.read_only_history.drain(..drop_n);
                }
                if text.scroll_pos < 0 {
                    text.scroll_pos = 0;
                }
            }
            if let Some(image) = &mut entry.image {
                image.path = clean_field(&image.path);
                if image.path.is_empty() {
                    entry.image = None;
                } else {
                    image.zoom_permille = image.zoom_permille.clamp(1000, 8000);
                }
            }
            !entry.is_empty()
        });
        self.enforce_tab_cap();
    }

    fn enforce_tab_cap(&mut self) {
        while self.tabs.len() > MAX_WORKSPACE_UI_TABS {
            if let Some(first_key) = self.tabs.keys().next().cloned() {
                self.tabs.remove(&first_key);
            } else {
                break;
            }
        }
    }
}
