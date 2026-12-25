use serde::{Deserialize, Serialize};
use zeex_core::{PathProtection, SessionAction, SessionContextActions, StorageEntryKind};

use crate::{FolderPage, FolderView};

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
    pub check: Stroke,
    pub icon: u8,
    pub gutter: u8,
    pub target: u8,
    pub text: u8,
    pub dot: u8,
    pub transition_ms: u16,
}

impl RowStyle {
    #[must_use]
    pub const fn stroke(&self, icon: IconKind) -> Stroke {
        match icon {
            IconKind::Folder => self.folder,
            IconKind::File => self.file,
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
    check: &[(4, 12), (10, 18), (21, 6)],
    icon: 24,
    gutter: 16,
    target: 48,
    text: 16,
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
        if self.readonly {
            format!("{kind}, {}, read-only", self.name)
        } else {
            format!("{kind}, {}", self.name)
        }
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
}

impl FolderPage<'_> {
    #[must_use]
    pub fn present(self) -> FolderWindow {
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
                .map(|row| Row {
                    path: row.entry.relative_path.clone(),
                    name: row.entry.name.clone(),
                    folder: row.entry.kind == StorageEntryKind::Directory,
                    selected: row.selected(),
                    readonly: row.entry.readonly,
                    protected: row.entry.protection != PathProtection::None,
                    hidden: row.entry.hidden,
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
