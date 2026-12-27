use serde::{Deserialize, Serialize};
use zeex_core::{
    ClipboardMode, DirectoryEntryDetails, PathProtection, SessionAction, SessionContextActions,
    StorageEntryKind, VolumeId,
};

use crate::{
    FolderPage, FolderView, format_audio_bitrate, format_byte_size, format_folder_counts_subtitle,
    format_image_dimensions, format_modified_timestamp, format_video_duration,
    format_video_duration_accessible, is_audio_file_name, is_inspectable_image_name,
    is_video_file_name,
};

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    Light,
    Dark,
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ColorRole {
    Surface,
    SelectedSurface,
    Ink,
    Folder,
    Action,
    Muted,
    Focus,
    Danger,
    Divider,
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IconKind {
    Folder,
    File,
    Video,
    Check,
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Palette {
    pub surface: u32,
    pub ink: u32,
    pub action: u32,
    pub folder: u32,
    pub muted: u32,
    pub selected: u32,
    pub danger: u32,
    pub divider: u32,
}

impl Palette {
    pub const LIGHT: Self = Self {
        surface: 0xff_ff_ff,
        ink: 0x39_39_41,
        action: 0x0053_5f32,
        folder: 0x36_5b_7e,
        muted: 0x68_68_73,
        selected: 0xeb_f0_df,
        danger: 0x9c_2b_2b,
        divider: 0xe4_e4_e8,
    };
    pub const DARK: Self = Self {
        surface: 0x20_20_26,
        ink: 0xf3_f3_f7,
        action: 0xc1_d3_9c,
        folder: 0xae_cd_ed,
        muted: 0xb4_b4_bf,
        selected: 0x34_3c_2a,
        danger: 0xf2_a2_a2,
        divider: 0x35_35_3e,
    };

    #[must_use]
    pub const fn for_theme(theme: ThemeMode) -> Self {
        match theme {
            ThemeMode::Light => Self::LIGHT,
            ThemeMode::Dark => Self::DARK,
        }
    }

    #[must_use]
    pub const fn resolve(self, role: ColorRole) -> u32 {
        match role {
            ColorRole::Surface => self.surface,
            ColorRole::SelectedSurface => self.selected,
            ColorRole::Ink => self.ink,
            ColorRole::Folder | ColorRole::Focus => self.folder,
            ColorRole::Action => self.action,
            ColorRole::Muted => self.muted,
            ColorRole::Danger => self.danger,
            ColorRole::Divider => self.divider,
        }
    }
}

pub type Stroke = &'static [(u8, u8)];

#[derive(Debug, Serialize)]
pub struct RowStyle {
    pub light: Palette,
    pub dark: Palette,
    pub folder: Stroke,
    pub file: Stroke,
    pub video: Stroke,
    pub check: Stroke,
    pub icon: u8,
    pub gutter: u8,
    pub target: u8,
    pub text: u8,
    pub secondary_text: u8,
    pub dot: u8,
    pub transition_ms: u16,
}

impl RowStyle {
    #[must_use]
    pub const fn stroke(&self, icon: IconKind) -> Stroke {
        match icon {
            IconKind::Folder => self.folder,
            IconKind::File => self.file,
            IconKind::Video => self.video,
            IconKind::Check => self.check,
        }
    }
}

pub const ROW_STYLE: RowStyle = RowStyle {
    light: Palette::LIGHT,
    dark: Palette::DARK,
    folder: &[
        (2, 6),
        (4, 4),
        (9, 4),
        (12, 7),
        (20, 7),
        (22, 9),
        (22, 18),
        (20, 20),
        (4, 20),
        (2, 18),
        (2, 6),
    ],
    file: &[
        (5, 4),
        (7, 2),
        (14, 2),
        (19, 7),
        (19, 20),
        (17, 22),
        (7, 22),
        (5, 20),
        (5, 4),
        (7, 2),
        (14, 2),
        (14, 7),
        (19, 7),
    ],
    video: &[
        (16, 10),
        (21, 7),
        (21, 17),
        (16, 14),
        (16, 17),
        (14, 19),
        (5, 19),
        (3, 17),
        (3, 7),
        (5, 5),
        (14, 5),
        (16, 7),
        (16, 14),
    ],
    check: &[(4, 12), (10, 18), (21, 6)],
    icon: 24,
    gutter: 16,
    target: 48,
    text: 16,
    secondary_text: 12,
    dot: 3,
    transition_ms: 140,
};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct SelectionTransition;

impl SelectionTransition {
    pub const MAX_PROGRESS_PERMILLE: u16 = 1000;

    #[must_use]
    pub const fn duration_ms(reduced_motion: bool) -> u16 {
        if reduced_motion {
            0
        } else {
            ROW_STYLE.transition_ms
        }
    }

    #[must_use]
    pub fn progress_permille(selected: bool, elapsed_ms: u32, reduced_motion: bool) -> u16 {
        let end = if selected {
            Self::MAX_PROGRESS_PERMILLE
        } else {
            0
        };
        let duration = u32::from(Self::duration_ms(reduced_motion));
        if duration == 0 || elapsed_ms >= duration {
            return end;
        }
        let step = u16::try_from(
            elapsed_ms.saturating_mul(u32::from(Self::MAX_PROGRESS_PERMILLE)) / duration,
        )
        .unwrap_or(Self::MAX_PROGRESS_PERMILLE)
        .min(Self::MAX_PROGRESS_PERMILLE);
        if selected {
            step
        } else {
            Self::MAX_PROGRESS_PERMILLE - step
        }
    }

    #[must_use]
    pub fn dot_radius_tenths(progress_permille: u16) -> u16 {
        let remaining = u32::from(
            Self::MAX_PROGRESS_PERMILLE
                .saturating_sub(progress_permille.min(Self::MAX_PROGRESS_PERMILLE)),
        );
        let scaled = u32::from(ROW_STYLE.dot)
            .saturating_mul(10)
            .saturating_mul(remaining)
            .saturating_add(500)
            / u32::from(Self::MAX_PROGRESS_PERMILLE);
        u16::try_from(scaled).unwrap_or(0)
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RowSemantics {
    pub label: String,
    pub toggle_label: String,
    pub activate: SessionAction,
    pub toggle: SessionAction,
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Row {
    pub path: String,
    pub name: String,
    pub folder: bool,
    pub selected: bool,
    #[serde(default)]
    pub readonly: bool,
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_unix_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_bitrate_kbps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_meta: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_meta: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trailing_top_meta: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trailing_bottom_meta: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard_state: Option<ClipboardMode>,
}

impl Row {
    #[must_use]
    pub fn activate(&self) -> SessionAction {
        if self.folder {
            SessionAction::NavigateTo {
                path: self.path.clone(),
            }
        } else {
            self.toggle()
        }
    }

    #[must_use]
    pub fn toggle(&self) -> SessionAction {
        SessionAction::ToggleSelection {
            path: self.path.clone(),
        }
    }

    #[must_use]
    pub fn select(&self) -> SessionAction {
        SessionAction::SelectOnly {
            path: self.path.clone(),
        }
    }

    #[must_use]
    pub fn image_dimensions(&self) -> Option<(u32, u32)> {
        let width = self.image_width?;
        let height = self.image_height?;
        (width > 0 && height > 0).then_some((width, height))
    }

    #[must_use]
    pub fn video_dimensions(&self) -> Option<(u32, u32)> {
        let width = self.video_width?;
        let height = self.video_height?;
        (width > 0 && height > 0).then_some((width, height))
    }

    pub fn refresh_file_subtitle(&mut self, tz_offset_secs: i32) {
        if !self.folder {
            self.size_meta = Some(format_byte_size(self.size_bytes));
            self.modified_meta = self
                .modified_unix_secs
                .and_then(|secs| format_modified_timestamp(secs, tz_offset_secs));
            self.subtitle = None;
        }
    }

    pub fn apply_image_dimensions(
        &mut self,
        dimensions: Option<(u32, u32)>,
        tz_offset_secs: i32,
    ) -> bool {
        if self.folder {
            return false;
        }
        let clean_dims = dimensions.filter(|&(w, h)| w > 0 && h > 0);
        let next_w = clean_dims.map(|(w, _)| w);
        let next_h = clean_dims.map(|(_, h)| h);
        let next_top = clean_dims.map(|(w, h)| format_image_dimensions(w, h));
        let prev_size = self.size_meta.clone();
        let prev_mod = self.modified_meta.clone();
        let changed = self.image_width != next_w
            || self.image_height != next_h
            || self.trailing_top_meta != next_top;
        self.image_width = next_w;
        self.image_height = next_h;
        self.trailing_top_meta = next_top;
        self.refresh_file_subtitle(tz_offset_secs);
        changed || self.size_meta != prev_size || self.modified_meta != prev_mod
    }

    pub fn apply_video_details(
        &mut self,
        dimensions: Option<(u32, u32)>,
        duration_ms: Option<u64>,
    ) -> bool {
        if self.folder {
            return false;
        }
        let clean_dims = dimensions.filter(|&(w, h)| w > 0 && h > 0);
        let next_w = clean_dims.map(|(w, _)| w);
        let next_h = clean_dims.map(|(_, h)| h);
        let next_top = clean_dims.map(|(w, h)| format_image_dimensions(w, h));
        let next_bottom = duration_ms.map(format_video_duration);
        let changed = self.video_width != next_w
            || self.video_height != next_h
            || self.video_duration_ms != duration_ms
            || self.trailing_top_meta != next_top
            || self.trailing_bottom_meta != next_bottom;
        self.video_width = next_w;
        self.video_height = next_h;
        self.video_duration_ms = duration_ms;
        self.trailing_top_meta = next_top;
        self.trailing_bottom_meta = next_bottom;
        changed
    }

    pub fn apply_audio_details(&mut self, bitrate_kbps: Option<u32>) -> bool {
        if self.folder {
            return false;
        }
        let clean = bitrate_kbps.filter(|&kbps| kbps > 0);
        let next_top = clean.map(format_audio_bitrate);
        let changed = self.audio_bitrate_kbps != clean
            || self.trailing_top_meta != next_top
            || self.trailing_bottom_meta.is_some();
        self.audio_bitrate_kbps = clean;
        self.trailing_top_meta = next_top;
        self.trailing_bottom_meta = None;
        changed
    }

    #[must_use]
    pub fn folder_counts(&self) -> Option<(u64, u64)> {
        if !self.folder {
            return None;
        }
        Some((self.folder_count?, self.file_count?))
    }

    pub fn apply_folder_counts(&mut self, counts: Option<(u64, u64)>) -> bool {
        if !self.folder {
            return false;
        }
        let next_folders = counts.map(|(folders, _)| folders);
        let next_files = counts.map(|(_, files)| files);
        let next_sub = counts.map(|(folders, files)| format_folder_counts_subtitle(folders, files));
        let changed = self.folder_count != next_folders
            || self.file_count != next_files
            || self.subtitle != next_sub;
        self.folder_count = next_folders;
        self.file_count = next_files;
        self.subtitle = next_sub;
        changed
    }

    #[must_use]
    pub fn label(&self) -> String {
        use std::fmt::Write as _;

        let kind = if self.folder { "Folder" } else { "File" };
        let mut out = format!("{kind}, {}", self.name);
        if let Some((width, height)) = self.image_dimensions().or_else(|| self.video_dimensions()) {
            let _ = write!(out, ", {width} by {height}");
        } else if let Some(kbps) = self.audio_bitrate_kbps.filter(|&v| v > 0) {
            let _ = write!(out, ", {kbps} kbps");
        }
        if let Some(duration_ms) = self.video_duration_ms {
            out.push_str(", ");
            out.push_str(&format_video_duration_accessible(duration_ms));
        }
        if !self.folder && (self.size_meta.is_some() || self.modified_meta.is_some()) {
            if let Some(size) = self.size_meta.as_deref().filter(|text| !text.is_empty()) {
                out.push_str(", ");
                out.push_str(size);
            }
            if let Some(modified) = self
                .modified_meta
                .as_deref()
                .filter(|text| !text.is_empty())
            {
                out.push_str(", ");
                out.push_str(modified);
            }
        } else if let Some(sub) = self.subtitle.as_deref().filter(|text| !text.is_empty()) {
            let spoken = sub.replace(" · ", ", ").replace('×', " by ");
            out.push_str(", ");
            out.push_str(&spoken);
        }
        match self.clipboard_state {
            Some(ClipboardMode::Cut) => out.push_str(", cut to clipboard"),
            Some(ClipboardMode::Copy) => out.push_str(", copied to clipboard"),
            None => {}
        }
        if self.readonly {
            out.push_str(", read-only");
        }
        out
    }

    #[must_use]
    pub fn toggle_label(&self) -> String {
        format!("Select {}", self.name)
    }

    #[must_use]
    pub fn semantics(&self) -> RowSemantics {
        RowSemantics {
            label: self.label(),
            toggle_label: self.toggle_label(),
            activate: self.activate(),
            toggle: self.toggle(),
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FolderWindow {
    pub path: String,
    pub selected: usize,
    pub readonly: bool,
    pub actions: SessionContextActions,
    pub revision: String,
    pub offset: u32,
    pub total: u32,
    pub rows: Vec<Row>,
}

impl FolderWindow {
    #[must_use]
    pub const fn back() -> SessionAction {
        SessionAction::Back
    }

    #[must_use]
    pub const fn select_all() -> SessionAction {
        SessionAction::SelectAll
    }

    #[must_use]
    pub const fn clear_selection() -> SessionAction {
        SessionAction::ClearSelection
    }

    #[must_use]
    pub fn select_many(paths: Vec<String>) -> SessionAction {
        SessionAction::SelectMany { paths }
    }

    #[must_use]
    pub fn row_at(&self, index: u32) -> Option<&Row> {
        let relative = usize::try_from(index.checked_sub(self.offset)?).ok()?;
        self.rows.get(relative)
    }

    #[must_use]
    pub fn end_offset(&self) -> u32 {
        self.offset
            .saturating_add(u32::try_from(self.rows.len()).unwrap_or(u32::MAX))
    }

    #[must_use]
    pub fn index_of_path(&self, path: &str) -> Option<u32> {
        let pos = self.rows.iter().position(|row| row.path == path)?;
        self.offset.checked_add(u32::try_from(pos).ok()?)
    }

    #[must_use]
    pub fn covers(&self, first: u32, count: u32) -> bool {
        if self.total == 0 {
            return first == 0;
        }
        let end = first.saturating_add(count.max(1)).min(self.total);
        first >= self.offset && end <= self.end_offset()
    }

    pub fn apply_tz_offset(&mut self, tz_offset_secs: i32) {
        for row in &mut self.rows {
            row.refresh_file_subtitle(tz_offset_secs);
        }
    }

    pub fn apply_entry_details(
        &mut self,
        details: &[DirectoryEntryDetails],
        tz_offset_secs: i32,
    ) -> bool {
        let mut changed = false;
        for detail in details {
            if let Some(row) = self
                .rows
                .iter_mut()
                .find(|row| row.path == detail.relative_path)
            {
                if row.folder {
                    let counts = detail.folder_counts.map(|c| (c.folder_count, c.file_count));
                    if row.apply_folder_counts(counts) {
                        changed = true;
                    }
                } else if detail.image_dimensions.is_some() || is_inspectable_image_name(&row.name)
                {
                    let dims = detail.image_dimensions.map(|d| (d.width, d.height));
                    if row.apply_image_dimensions(dims, tz_offset_secs) {
                        changed = true;
                    }
                } else if detail.video_details.is_some() || is_video_file_name(&row.name) {
                    let video_dims = detail
                        .video_details
                        .and_then(|v| v.dimensions)
                        .map(|d| (d.width, d.height));
                    let video_dur = detail.video_details.and_then(|v| v.duration_ms);
                    if row.apply_video_details(video_dims, video_dur) {
                        changed = true;
                    }
                } else if detail.audio_details.is_some() || is_audio_file_name(&row.name) {
                    let kbps = detail.audio_details.and_then(|a| a.bitrate_kbps);
                    if row.apply_audio_details(kbps) {
                        changed = true;
                    }
                }
            }
        }
        changed
    }
}

impl FolderPage<'_> {
    #[must_use]
    pub fn present(self) -> FolderWindow {
        self.present_with_tz(0)
    }

    #[must_use]
    pub fn present_with_tz(self, tz_offset_secs: i32) -> FolderWindow {
        let primary_volume = VolumeId::primary();
        let active_volume = &self.view.active_tab().volume_id;
        let active_clipboard = self.view.session().clipboard.as_ref().filter(|clip| {
            !clip.is_empty() && &clip.effective_volume_id(&primary_volume) == active_volume
        });
        FolderWindow {
            path: self.view.current_path().to_owned(),
            selected: self.view.selection().len(),
            readonly: self.view.active_tab().readonly,
            actions: self.view.available_actions().clone(),
            revision: self.data.revision.clone(),
            offset: self.data.offset,
            total: self.total(),
            rows: self
                .rows()
                .map(|row| {
                    let folder = row.entry.kind == StorageEntryKind::Directory;
                    let size_meta = (!folder).then(|| format_byte_size(row.entry.size_bytes));
                    let modified_meta = (!folder)
                        .then(|| {
                            row.entry
                                .modified_unix_secs
                                .and_then(|secs| format_modified_timestamp(secs, tz_offset_secs))
                        })
                        .flatten();
                    let clipboard_state = active_clipboard.and_then(|clip| {
                        clip.entries
                            .iter()
                            .any(|path| path == &row.entry.relative_path)
                            .then_some(clip.mode)
                    });
                    Row {
                        path: row.entry.relative_path.clone(),
                        name: row.entry.name.clone(),
                        folder,
                        selected: row.selected(),
                        readonly: row.entry.readonly,
                        protected: row.entry.protection != PathProtection::None,
                        hidden: row.entry.hidden,
                        size_bytes: row.entry.size_bytes,
                        modified_unix_secs: row.entry.modified_unix_secs,
                        image_width: None,
                        image_height: None,
                        video_width: None,
                        video_height: None,
                        video_duration_ms: None,
                        audio_bitrate_kbps: None,
                        size_meta,
                        modified_meta,
                        trailing_top_meta: None,
                        trailing_bottom_meta: None,
                        folder_count: None,
                        file_count: None,
                        subtitle: None,
                        clipboard_state,
                    }
                })
                .collect(),
        }
    }
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Viewport {
    pub offset: u32,
    pub limit: u32,
}

impl Viewport {
    #[must_use]
    pub fn new(first: u32, visible: u32) -> Self {
        let visible = visible.clamp(1, zeex_core::MAX_DIRECTORY_ROWS);
        let margin = visible.min((zeex_core::MAX_DIRECTORY_ROWS - visible) / 2);
        Self {
            offset: first.saturating_sub(margin),
            limit: visible + margin * 2,
        }
    }
}

impl FolderView<'_> {
    #[must_use]
    pub fn viewport(
        self,
        first: u32,
        visible: u32,
        revision: Option<String>,
    ) -> zeex_core::CoreCommand {
        let range = Viewport::new(first, visible);
        self.request(range.offset, range.limit, revision)
    }
}
