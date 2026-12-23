use serde::Serialize;
use zeex_core::{SessionAction, SessionContextActions, StorageEntryKind};

use crate::{FolderPage, FolderView};

#[derive(Debug, Copy, Clone, Serialize, PartialEq, Eq)]
pub struct Palette {
    pub surface: u32,
    pub ink: u32,
    pub action: u32,
    pub folder: u32,
    pub muted: u32,
    pub selected: u32,
}

impl Palette {
    pub const LIGHT: Self = Self {
        surface: 0xff_ff_ff,
        ink: 0x39_39_41,
        action: 0x0053_5f32,
        folder: 0x36_5b_7e,
        muted: 0x68_68_73,
        selected: 0xeb_f0_df,
    };
    pub const DARK: Self = Self {
        surface: 0x20_20_26,
        ink: 0xf3_f3_f7,
        action: 0xc1_d3_9c,
        folder: 0xae_cd_ed,
        muted: 0xb4_b4_bf,
        selected: 0x34_3c_2a,
    };
}

pub type Stroke = &'static [(u8, u8)];

#[derive(Debug, Serialize)]
pub struct RowStyle {
    pub light: Palette,
    pub dark: Palette,
    pub folder: Stroke,
    pub file: Stroke,
    pub check: Stroke,
    pub icon: u8,
    pub gutter: u8,
    pub target: u8,
    pub text: u8,
    pub dot: u8,
    pub transition_ms: u16,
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
    check: &[(4, 12), (10, 18), (21, 6)],
    icon: 24,
    gutter: 16,
    target: 48,
    text: 16,
    dot: 3,
    transition_ms: 140,
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RowSemantics {
    pub label: String,
    pub toggle_label: String,
    pub activate: SessionAction,
    pub toggle: SessionAction,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Row {
    pub path: String,
    pub name: String,
    pub folder: bool,
    pub selected: bool,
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
    pub fn label(&self) -> String {
        let kind = if self.folder { "Folder" } else { "File" };
        format!("{kind}, {}", self.name)
    }

    #[must_use]
    pub fn semantics(&self) -> RowSemantics {
        RowSemantics {
            label: self.label(),
            toggle_label: format!("Select {}", self.name),
            activate: self.activate(),
            toggle: self.toggle(),
        }
    }
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct FolderWindow {
    pub path: String,
    pub selected: usize,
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
}

impl FolderPage<'_> {
    #[must_use]
    pub fn present(self) -> FolderWindow {
        FolderWindow {
            path: self.view.current_path().to_owned(),
            selected: self.view.selection().len(),
            actions: self.view.available_actions().clone(),
            revision: self.data.revision.clone(),
            offset: self.data.offset,
            total: self.total(),
            rows: self
                .rows()
                .map(|row| Row {
                    path: row.entry.relative_path.clone(),
                    name: row.entry.name.clone(),
                    folder: row.entry.kind == StorageEntryKind::Directory,
                    selected: row.selected(),
                })
                .collect(),
        }
    }
}

#[derive(Debug, Serialize, PartialEq, Eq)]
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
        let range = Viewport::new(if revision.is_some() { first } else { 0 }, visible);
        self.request(range.offset, range.limit, revision)
    }
}
