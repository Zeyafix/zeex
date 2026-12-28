use serde::{Deserialize, Serialize};
use zeex_core::SessionAction;

use crate::{FocusTarget, FolderWindow, LayoutConfig, Rect, Row, RowFocusPart, RowGeometry};

pub const FOLDER_LIST_CONTAINER_ID: &str = "folder-list";
pub const FOLDER_LIST_CONTAINER_NAME: &str = "Files";

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

#[must_use]
pub fn stable_node_id(path: &str, part: RowFocusPart) -> String {
    match part {
        RowFocusPart::Row => format!("row:{path}"),
        RowFocusPart::Toggle => format!("toggle:{path}"),
    }
}

#[must_use]
pub fn stable_hash64(stable_id: &str) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for &byte in stable_id.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

#[must_use]
pub fn virtual_node_id(path: &str, part: RowFocusPart) -> i32 {
    let hash = stable_hash64(&stable_node_id(path, part));
    let folded = u32::try_from((hash ^ (hash >> 32)) & 0xffff_ffff).unwrap_or(0);
    let even_base = (folded & 0x3fff_fffe).saturating_add(2);
    let part_bit = match part {
        RowFocusPart::Row => 0,
        RowFocusPart::Toggle => 1,
    };
    i32::try_from(even_base | part_bit).unwrap_or(2)
}

#[must_use]
pub fn runtime_id_parts(path: &str, part: RowFocusPart) -> [i32; 3] {
    let hash = stable_hash64(&stable_node_id(path, part));
    let kind = match part {
        RowFocusPart::Row => 1,
        RowFocusPart::Toggle => 2,
    };
    let hi_u32 = u32::try_from(hash >> 32).unwrap_or(0);
    let lo_u32 = u32::try_from(hash & 0xffff_ffff).unwrap_or(0);
    [
        kind,
        i32::from_ne_bytes(hi_u32.to_ne_bytes()),
        i32::from_ne_bytes(lo_u32.to_ne_bytes()),
    ]
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SemanticRole {
    List,
    ListItem,
    Toggle,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SemanticNode {
    pub stable_id: String,
    pub virtual_id: i32,
    pub path: String,
    pub row_index: u32,
    pub part: RowFocusPart,
    pub name: String,
    pub role: SemanticRole,
    pub bounds: Rect,
    pub focus_order: u32,
    pub selected: bool,
    pub focused: bool,
    pub primary_action: SessionAction,
    pub select_action: Option<SessionAction>,
    pub toggle_action: SessionAction,
}

impl SemanticNode {
    #[must_use]
    pub fn for_row(
        row: &Row,
        row_index: u32,
        geometry: RowGeometry,
        focused_part: Option<RowFocusPart>,
    ) -> [Self; 2] {
        let base_order = row_index.saturating_mul(2);
        let row_node = Self {
            stable_id: stable_node_id(&row.path, RowFocusPart::Row),
            virtual_id: virtual_node_id(&row.path, RowFocusPart::Row),
            path: row.path.clone(),
            row_index,
            part: RowFocusPart::Row,
            name: row.label(),
            role: SemanticRole::ListItem,
            bounds: geometry.activate_rect,
            focus_order: base_order,
            selected: row.selected,
            focused: focused_part == Some(RowFocusPart::Row),
            primary_action: row.activate(),
            select_action: Some(row.select()),
            toggle_action: row.toggle(),
        };
        let toggle_node = Self {
            stable_id: stable_node_id(&row.path, RowFocusPart::Toggle),
            virtual_id: virtual_node_id(&row.path, RowFocusPart::Toggle),
            path: row.path.clone(),
            row_index,
            part: RowFocusPart::Toggle,
            name: row.toggle_label(),
            role: SemanticRole::Toggle,
            bounds: geometry.toggle_rect,
            focus_order: base_order.saturating_add(1),
            selected: row.selected,
            focused: focused_part == Some(RowFocusPart::Toggle),
            primary_action: row.toggle(),
            select_action: None,
            toggle_action: row.toggle(),
        };
        [row_node, toggle_node]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FolderSemantics {
    pub container_id: String,
    pub container_name: String,
    pub container_role: SemanticRole,
    pub path: String,
    pub total: u32,
    pub offset: u32,
    pub first_visible: u32,
    pub selected_count: usize,
    pub focused_node_id: Option<String>,
    pub row_height: u32,
    pub nodes: Vec<SemanticNode>,
}

impl FolderSemantics {
    #[must_use]
    pub fn from_window(
        window: &FolderWindow,
        config: LayoutConfig,
        first_visible: u32,
        focus: Option<&FocusTarget>,
    ) -> Self {
        Self::from_window_with_heights(window, config, first_visible, focus, |row| {
            config
                .row_geometry_for_row(0, row)
                .primary_label_rect
                .height
        })
    }

    #[must_use]
    pub fn from_window_with_heights(
        window: &FolderWindow,
        config: LayoutConfig,
        first_visible: u32,
        focus: Option<&FocusTarget>,
        mut measure_title_height_dp: impl FnMut(&Row) -> u32,
    ) -> Self {
        let metrics = config.metrics();
        let visible_start = first_visible.max(window.offset);
        let visible_end = first_visible
            .saturating_add(metrics.visible_rows)
            .min(window.end_offset());
        let viewport_limit = i32::try_from(config.viewport_height).unwrap_or(i32::MAX);
        let mut nodes = Vec::new();
        let mut focused_node_id = None;
        let mut y = 0_i32;
        for index in visible_start..visible_end {
            let Some(row) = window.row_at(index) else {
                continue;
            };
            if !nodes.is_empty() && y >= viewport_limit {
                break;
            }
            let title_h = measure_title_height_dp(row);
            let geometry = config.row_geometry_with_title_height(y, row, title_h);
            y = geometry.row_rect.bottom();
            let focused_part = focus
                .filter(|target| target.path == row.path)
                .map(|target| target.part);
            let [row_node, toggle_node] = SemanticNode::for_row(row, index, geometry, focused_part);
            if row_node.focused {
                focused_node_id = Some(row_node.stable_id.clone());
            } else if toggle_node.focused {
                focused_node_id = Some(toggle_node.stable_id.clone());
            }
            nodes.push(row_node);
            nodes.push(toggle_node);
        }
        Self {
            container_id: FOLDER_LIST_CONTAINER_ID.to_owned(),
            container_name: FOLDER_LIST_CONTAINER_NAME.to_owned(),
            container_role: SemanticRole::List,
            path: window.path.clone(),
            total: window.total,
            offset: window.offset,
            first_visible,
            selected_count: window.selected,
            focused_node_id,
            row_height: metrics.row_height,
            nodes,
        }
    }

    #[must_use]
    pub fn find_by_stable_id(&self, stable_id: &str) -> Option<&SemanticNode> {
        self.nodes.iter().find(|node| node.stable_id == stable_id)
    }

    #[must_use]
    pub fn find_by_virtual_id(&self, virtual_id: i32) -> Option<&SemanticNode> {
        self.nodes.iter().find(|node| node.virtual_id == virtual_id)
    }

    #[must_use]
    pub fn hit_test(&self, x: i32, y: i32) -> Option<&SemanticNode> {
        self.nodes.iter().find(|node| node.bounds.contains(x, y))
    }
}
