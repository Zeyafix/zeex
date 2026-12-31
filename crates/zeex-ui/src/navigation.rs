use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use zeex_core::{
    CoreCommand, SessionAction, SessionId, SessionSnapshot, TabActiveView, TabId, TabSnapshot,
    VolumeId,
};

use crate::{entry_name, parent_dir};

pub const TAB_PREVIEW_ASPECT_NUM: u32 = 3;
pub const TAB_PREVIEW_ASPECT_DEN: u32 = 4;
pub const DEFAULT_TAB_PREVIEW_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_TAB_PREVIEW_WIDTH: u32 = 288;
pub const MAX_TAB_PREVIEW_HEIGHT: u32 = 384;

#[must_use]
pub fn format_tab_badge(count: usize) -> String {
    if count > 99 {
        "99+".to_owned()
    } else {
        count.to_string()
    }
}

#[must_use]
pub fn tabs_accessible_name(count: usize) -> String {
    format!("Tabs ({count})")
}

#[must_use]
pub const fn tab_overview_columns(width_dp: u32, portrait_phone: bool) -> usize {
    if portrait_phone {
        return 2;
    }
    if width_dp >= 1160 {
        5
    } else if width_dp >= 840 {
        4
    } else if width_dp >= 560 {
        3
    } else {
        2
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabViewKind {
    Folder,
    Text,
    Image,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Navigation {
    pub active: TabId,
    pub active_view: TabActiveView,
    pub volume_id: VolumeId,
    pub volume_label: String,
    pub breadcrumbs: Vec<String>,
    pub tabs: Vec<TabTile>,
    pub can_restore: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TabTile {
    pub id: TabId,
    pub active: bool,
    pub volume_id: VolumeId,
    pub volume_label: String,
    pub title: String,
    pub subtitle: String,
    pub folder_name: String,
    pub parent_context: String,
    pub file_name: Option<String>,
    pub file_type_label: Option<String>,
    pub preview_stamp: String,
    pub accessible_name: String,
    pub close_accessible_name: String,
    pub view_kind: TabViewKind,
    pub active_view: TabActiveView,
    pub dirty: bool,
    pub selected: usize,
}

fn format_tab_location(volume_id: &VolumeId, volume_label: &str, relative_dir: &str) -> String {
    if relative_dir.is_empty() {
        volume_label.to_owned()
    } else if volume_id.is_primary_id() {
        relative_dir.to_owned()
    } else {
        format!("{volume_label} · {relative_dir}")
    }
}

fn containing_folder_path(tab: &TabSnapshot) -> &str {
    match &tab.active_view {
        TabActiveView::Folder => &tab.current_path,
        TabActiveView::TextEditor { path, .. } | TabActiveView::ImageViewer { path } => {
            parent_dir(path)
        }
    }
}

fn compute_preview_stamp(tab: &TabSnapshot) -> String {
    let vol = tab.volume_id.as_str();
    match &tab.active_view {
        TabActiveView::Folder => format!("{vol}|{}|folder", tab.current_path),
        TabActiveView::TextEditor {
            path, read_only, ..
        } => {
            let mode = if *read_only { "ro" } else { "rw" };
            format!("{vol}|{}|text|{path}|{mode}", tab.current_path)
        }
        TabActiveView::ImageViewer { path } => {
            format!("{vol}|{}|image|{path}", tab.current_path)
        }
    }
}

struct FolderCaptionParts {
    folder_name: String,
    parent_segments: Vec<String>,
    volume_label: String,
    volume_id: VolumeId,
    is_root: bool,
}

fn extract_caption_parts(tab: &TabSnapshot) -> FolderCaptionParts {
    let folder_path = containing_folder_path(tab);
    if folder_path.is_empty() {
        return FolderCaptionParts {
            folder_name: tab.volume_label.clone(),
            parent_segments: Vec::new(),
            volume_label: tab.volume_label.clone(),
            volume_id: tab.volume_id.clone(),
            is_root: true,
        };
    }
    let folder_name = entry_name(folder_path).to_owned();
    let parent = parent_dir(folder_path);
    let parent_segments = if parent.is_empty() {
        Vec::new()
    } else {
        parent.split('/').map(str::to_owned).collect()
    };
    FolderCaptionParts {
        folder_name,
        parent_segments,
        volume_label: tab.volume_label.clone(),
        volume_id: tab.volume_id.clone(),
        is_root: false,
    }
}

fn format_parent_at_depth(
    parts: &FolderCaptionParts,
    depth: usize,
    include_volume: bool,
) -> String {
    if parts.is_root {
        return if include_volume {
            parts.volume_id.as_str().to_owned()
        } else {
            String::new()
        };
    }
    if parts.parent_segments.is_empty() {
        return parts.volume_label.clone();
    }
    let take = depth.max(1).min(parts.parent_segments.len());
    let start = parts.parent_segments.len().saturating_sub(take);
    let slice = parts.parent_segments.get(start..).unwrap_or(&[]);
    let joined = slice.join(" / ");
    if include_volume {
        format!("{} / {joined}", parts.volume_label)
    } else {
        joined
    }
}

fn disambiguate_folder_captions(tabs: &[TabSnapshot]) -> Vec<(String, String)> {
    let parts: Vec<FolderCaptionParts> = tabs.iter().map(extract_caption_parts).collect();
    let max_depth = parts
        .iter()
        .map(|p| p.parent_segments.len())
        .max()
        .unwrap_or(1)
        .max(1);
    let mut depths = vec![1_usize; parts.len()];
    let mut include_volume = vec![false; parts.len()];
    for (idx, part) in parts.iter().enumerate() {
        if !part.is_root
            && !part.volume_id.is_primary_id()
            && !part.parent_segments.is_empty()
            && let Some(flag) = include_volume.get_mut(idx)
        {
            *flag = true;
        }
    }

    for _ in 0..=(max_depth + 1) {
        let mut groups: HashMap<(String, String), Vec<usize>> = HashMap::new();
        for (idx, part) in parts.iter().enumerate() {
            let depth = depths.get(idx).copied().unwrap_or(1);
            let with_vol = include_volume.get(idx).copied().unwrap_or(false);
            let parent = format_parent_at_depth(part, depth, with_vol);
            groups
                .entry((part.folder_name.clone(), parent))
                .or_default()
                .push(idx);
        }
        let mut changed = false;
        for indices in groups.values() {
            if indices.len() <= 1 {
                continue;
            }
            let distinct_locations = indices.iter().any(|&i| {
                indices.first().is_some_and(|&first| {
                    let a = tabs.get(i);
                    let b = tabs.get(first);
                    match (a, b) {
                        (Some(ta), Some(tb)) => {
                            ta.volume_id != tb.volume_id
                                || containing_folder_path(ta) != containing_folder_path(tb)
                        }
                        _ => false,
                    }
                })
            });
            if !distinct_locations {
                continue;
            }
            for &idx in indices {
                let Some(part) = parts.get(idx) else {
                    continue;
                };
                if let Some(depth) = depths.get_mut(idx)
                    && *depth < part.parent_segments.len()
                {
                    *depth += 1;
                    changed = true;
                } else if let Some(with_vol) = include_volume.get_mut(idx)
                    && !*with_vol
                {
                    *with_vol = true;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    parts
        .iter()
        .enumerate()
        .map(|(idx, part)| {
            let depth = depths.get(idx).copied().unwrap_or(1);
            let with_vol = include_volume.get(idx).copied().unwrap_or(false);
            (
                part.folder_name.clone(),
                format_parent_at_depth(part, depth, with_vol),
            )
        })
        .collect()
}

struct TabAccessibleInput<'a> {
    index: usize,
    active: bool,
    folder_name: &'a str,
    parent_context: &'a str,
    file_name: Option<&'a str>,
    file_type_label: Option<&'a str>,
    dirty: bool,
    selected: usize,
}

fn build_accessible_names(input: &TabAccessibleInput<'_>) -> (String, String) {
    let number = input.index + 1;
    let prefix = if input.active { "Active tab" } else { "Tab" };
    let location = if input.parent_context.is_empty() {
        input.folder_name.to_owned()
    } else {
        format!("{}, {}", input.folder_name, input.parent_context)
    };
    if let Some(file) = input.file_name {
        let type_part = input.file_type_label.unwrap_or("File");
        let dirty_suffix = if input.dirty { ", Unsaved" } else { "" };
        (
            format!("{prefix} {number}, {file}, {type_part}{dirty_suffix}, in {location}"),
            format!("Close tab {number}, {file}{dirty_suffix}, in {location}"),
        )
    } else {
        let selection_suffix = if input.selected == 0 {
            String::new()
        } else {
            format!(", {} selected", input.selected)
        };
        (
            format!("{prefix} {number}, {location}{selection_suffix}"),
            format!("Close tab {number}, {location}"),
        )
    }
}

fn build_tab_tile(
    index: usize,
    active_tab_id: &TabId,
    tab: &TabSnapshot,
    folder_name: String,
    parent_context: String,
) -> TabTile {
    let active = tab.tab_id == *active_tab_id;
    let (title, subtitle, view_kind, dirty, file_name, file_type_label) = match &tab.active_view {
        TabActiveView::Folder => {
            let folder_title =
                format_tab_location(&tab.volume_id, &tab.volume_label, &tab.current_path);
            let subtitle = parent_context.clone();
            (
                folder_title,
                subtitle,
                TabViewKind::Folder,
                false,
                None,
                None,
            )
        }
        TabActiveView::TextEditor {
            path,
            read_only,
            is_dirty,
            ..
        } => {
            let name = entry_name(path).to_owned();
            let loc = format_tab_location(&tab.volume_id, &tab.volume_label, parent_dir(path));
            let kind_label = if *read_only { "Read-only text" } else { "Text" };
            let subtitle_kind = if *is_dirty {
                "Unsaved text"
            } else {
                kind_label
            };
            (
                name.clone(),
                format!("{subtitle_kind} · {loc}"),
                TabViewKind::Text,
                *is_dirty,
                Some(name),
                Some(kind_label.to_owned()),
            )
        }
        TabActiveView::ImageViewer { path } => {
            let name = entry_name(path).to_owned();
            let loc = format_tab_location(&tab.volume_id, &tab.volume_label, parent_dir(path));
            (
                name.clone(),
                format!("Image · {loc}"),
                TabViewKind::Image,
                false,
                Some(name),
                Some(String::from("Image")),
            )
        }
    };
    let preview_stamp = compute_preview_stamp(tab);
    let (accessible_name, close_accessible_name) = build_accessible_names(&TabAccessibleInput {
        index,
        active,
        folder_name: &folder_name,
        parent_context: &parent_context,
        file_name: file_name.as_deref(),
        file_type_label: file_type_label.as_deref(),
        dirty,
        selected: tab.selection.len(),
    });
    TabTile {
        id: tab.tab_id.clone(),
        active,
        volume_id: tab.volume_id.clone(),
        volume_label: tab.volume_label.clone(),
        title,
        subtitle,
        folder_name,
        parent_context,
        file_name,
        file_type_label,
        preview_stamp,
        accessible_name,
        close_accessible_name,
        view_kind,
        active_view: tab.active_view.clone(),
        dirty,
        selected: tab.selection.len(),
    }
}

impl Navigation {
    #[must_use]
    pub fn from_session(session: &SessionSnapshot) -> Option<Self> {
        let active = session.active_tab()?;
        let active_label = active.volume_label.clone();
        let captions = disambiguate_folder_captions(&session.tabs);
        let tabs = session
            .tabs
            .iter()
            .zip(captions)
            .enumerate()
            .map(|(index, (tab, (folder_name, parent_context)))| {
                build_tab_tile(index, &active.tab_id, tab, folder_name, parent_context)
            })
            .collect();
        Some(Self {
            active: active.tab_id.clone(),
            active_view: active.active_view.clone(),
            volume_id: active.volume_id.clone(),
            volume_label: active_label.clone(),
            breadcrumbs: active
                .breadcrumbs
                .iter()
                .map(|part| {
                    if part.is_root() {
                        active_label.clone()
                    } else {
                        part.name.clone()
                    }
                })
                .collect(),
            tabs,
            can_restore: !session.closed_tabs.is_empty(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum NavigationAction {
    New,
    Close { id: TabId },
    Switch { id: TabId },
    SwitchVolume { id: VolumeId },
    Restore,
    Previous,
    Next,
    NavigateTo { path: String },
    Back,
    NavigateUp,
    Breadcrumb { index: u32 },
    OpenImageView { path: String },
    ReturnToFolder,
}

impl NavigationAction {
    #[must_use]
    pub fn command(self, session: &SessionId) -> CoreCommand {
        let session_id = session.clone();
        let action = match self {
            Self::New => {
                return CoreCommand::OpenTab {
                    session_id,
                    path: String::new(),
                };
            }
            Self::Close { id } => {
                return CoreCommand::CloseTab {
                    session_id,
                    tab_id: id,
                };
            }
            Self::Switch { id } => SessionAction::SwitchTab { tab_id: id },
            Self::SwitchVolume { id } => SessionAction::SwitchVolume { volume_id: id },
            Self::Restore => SessionAction::ReopenLastClosedTab,
            Self::Previous => SessionAction::SwitchPreviousTab,
            Self::Next => SessionAction::SwitchNextTab,
            Self::NavigateTo { path } => SessionAction::NavigateTo { path },
            Self::Back => SessionAction::Back,
            Self::NavigateUp => SessionAction::NavigateUp,
            Self::Breadcrumb { index } => SessionAction::NavigateToBreadcrumb { index },
            Self::OpenImageView { path } => SessionAction::OpenImageView { path },
            Self::ReturnToFolder => SessionAction::ReturnToFolder,
        };
        CoreCommand::Session { session_id, action }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeex_core::{ClientKind, PathProtection, SelectionState, SessionContextActions};

    fn make_tab(
        id: &str,
        volume_id: &str,
        volume_label: &str,
        current_path: &str,
        active_view: TabActiveView,
        selected_paths: &[&str],
    ) -> TabSnapshot {
        let selection = SelectionState {
            selected_paths: selected_paths.iter().map(|s| (*s).to_owned()).collect(),
        };
        TabSnapshot {
            tab_id: TabId::new(id).unwrap_or_else(|_| unreachable!()),
            volume_id: VolumeId::new(volume_id).unwrap_or_else(|_| VolumeId::primary()),
            volume_label: volume_label.to_owned(),
            current_path: current_path.to_owned(),
            breadcrumbs: Vec::new(),
            selection,
            readonly: false,
            protection: PathProtection::default(),
            active_view,
        }
    }

    fn make_session(tabs: Vec<TabSnapshot>, active_index: usize) -> SessionSnapshot {
        let active_tab_id = tabs.get(active_index).map_or_else(
            || TabId::new("tab-1").unwrap_or_else(|_| unreachable!()),
            |t| t.tab_id.clone(),
        );
        SessionSnapshot {
            session_id: SessionId::new("test-nav").unwrap_or_else(|_| unreachable!()),
            client_kind: ClientKind::Android,
            active_tab_id,
            tabs,
            closed_tabs: Vec::new(),
            clipboard: None,
            context_actions: SessionContextActions {
                folder_actions: Vec::new(),
                selection_actions: Vec::new(),
            },
            pending_events_count: 0,
        }
    }

    #[test]
    fn disambiguates_duplicate_folder_names_across_parents_ancestors_and_volumes() {
        let session = make_session(
            vec![
                make_tab(
                    "tab-1",
                    "primary",
                    "Internal storage",
                    "",
                    TabActiveView::Folder,
                    &[],
                ),
                make_tab(
                    "tab-2",
                    "primary",
                    "Internal storage",
                    "Work/Materials",
                    TabActiveView::Folder,
                    &["Work/Materials/budget.txt"],
                ),
                make_tab(
                    "tab-3",
                    "primary",
                    "Internal storage",
                    "Trip/Materials",
                    TabActiveView::Folder,
                    &[],
                ),
                make_tab(
                    "tab-4",
                    "primary",
                    "Internal storage",
                    "2025/Client/Reports",
                    TabActiveView::Folder,
                    &[],
                ),
                make_tab(
                    "tab-5",
                    "primary",
                    "Internal storage",
                    "2026/Client/Reports",
                    TabActiveView::Folder,
                    &[],
                ),
                make_tab(
                    "tab-6",
                    "sdcard",
                    "SD card",
                    "Work/Materials",
                    TabActiveView::Folder,
                    &[],
                ),
            ],
            1,
        );

        let nav = Navigation::from_session(&session).unwrap_or_else(|| unreachable!());
        assert_eq!(nav.tabs.len(), 6);

        let t0 = nav.tabs.first().unwrap_or_else(|| unreachable!());
        assert_eq!(t0.folder_name, "Internal storage");
        assert_eq!(t0.parent_context, "");
        assert!(!t0.active);

        let t1 = nav.tabs.get(1).unwrap_or_else(|| unreachable!());
        assert!(t1.active);
        assert_eq!(t1.folder_name, "Materials");
        assert_eq!(t1.parent_context, "Work");
        assert!(t1.accessible_name.contains("Active tab 2"));
        assert!(t1.accessible_name.contains("Materials, Work"));
        assert!(t1.accessible_name.contains("1 selected"));

        let t2 = nav.tabs.get(2).unwrap_or_else(|| unreachable!());
        assert_eq!(t2.folder_name, "Materials");
        assert_eq!(t2.parent_context, "Trip");

        let t3 = nav.tabs.get(3).unwrap_or_else(|| unreachable!());
        let t4 = nav.tabs.get(4).unwrap_or_else(|| unreachable!());
        assert_eq!(t3.folder_name, "Reports");
        assert_eq!(t3.parent_context, "2025 / Client");
        assert_eq!(t4.folder_name, "Reports");
        assert_eq!(t4.parent_context, "2026 / Client");

        let t5 = nav.tabs.get(5).unwrap_or_else(|| unreachable!());
        assert_eq!(t5.folder_name, "Materials");
        assert_eq!(t5.parent_context, "SD card / Work");
    }

    #[test]
    fn file_views_keep_containing_folder_identify_file_type_unsaved_and_preview_stamps() {
        let session = make_session(
            vec![
                make_tab(
                    "tab-1",
                    "primary",
                    "Internal storage",
                    "Trip/Materials",
                    TabActiveView::TextEditor {
                        document_id: Some("doc-1".into()),
                        path: "Trip/Materials/notes.txt".into(),
                        read_only: false,
                        window_offset_bytes: 0,
                        is_dirty: true,
                    },
                    &[],
                ),
                make_tab(
                    "tab-2",
                    "primary",
                    "Internal storage",
                    "Photos/Vacation",
                    TabActiveView::ImageViewer {
                        path: "Photos/Vacation/sunset.png".into(),
                    },
                    &[],
                ),
                make_tab(
                    "tab-3",
                    "primary",
                    "Internal storage",
                    "",
                    TabActiveView::TextEditor {
                        document_id: Some("doc-2".into()),
                        path: "readme.txt".into(),
                        read_only: true,
                        window_offset_bytes: 0,
                        is_dirty: false,
                    },
                    &[],
                ),
            ],
            0,
        );

        let nav = Navigation::from_session(&session).unwrap_or_else(|| unreachable!());
        let text_tab = nav.tabs.first().unwrap_or_else(|| unreachable!());
        assert_eq!(text_tab.folder_name, "Materials");
        assert_eq!(text_tab.parent_context, "Trip");
        assert_eq!(text_tab.file_name.as_deref(), Some("notes.txt"));
        assert_eq!(text_tab.file_type_label.as_deref(), Some("Text"));
        assert!(text_tab.dirty);
        assert!(text_tab.accessible_name.contains("notes.txt"));
        assert!(text_tab.accessible_name.contains("Unsaved"));
        assert!(text_tab.accessible_name.contains("Materials, Trip"));
        assert!(text_tab.close_accessible_name.contains("notes.txt"));
        assert!(
            text_tab
                .preview_stamp
                .contains("|text|Trip/Materials/notes.txt|rw")
        );

        let img_tab = nav.tabs.get(1).unwrap_or_else(|| unreachable!());
        assert_eq!(img_tab.folder_name, "Vacation");
        assert_eq!(img_tab.parent_context, "Photos");
        assert_eq!(img_tab.file_name.as_deref(), Some("sunset.png"));
        assert_eq!(img_tab.file_type_label.as_deref(), Some("Image"));
        assert!(!img_tab.dirty);
        assert!(img_tab.accessible_name.contains("sunset.png"));
        assert!(img_tab.accessible_name.contains("Image"));
        assert!(img_tab.accessible_name.contains("Vacation, Photos"));

        let ro_tab = nav.tabs.get(2).unwrap_or_else(|| unreachable!());
        assert_eq!(ro_tab.folder_name, "Internal storage");
        assert_eq!(ro_tab.parent_context, "");
        assert_eq!(ro_tab.file_type_label.as_deref(), Some("Read-only text"));
        assert_ne!(text_tab.preview_stamp, img_tab.preview_stamp);
    }

    #[test]
    fn adaptive_grid_uses_two_columns_on_portrait_phone_and_scales_with_width() {
        assert_eq!(tab_overview_columns(360, true), 2);
        assert_eq!(tab_overview_columns(412, true), 2);
        assert_eq!(tab_overview_columns(480, false), 2);
        assert_eq!(tab_overview_columns(640, false), 3);
        assert_eq!(tab_overview_columns(960, false), 4);
        assert_eq!(tab_overview_columns(1280, false), 5);
    }
}
