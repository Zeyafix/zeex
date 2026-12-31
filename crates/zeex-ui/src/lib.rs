#![forbid(unsafe_code)]

mod clipboard;
mod editor_scroll;
mod editor_search;
mod editors;
mod file_open;
mod icons;
mod image_nav;
mod layout;
mod navigation;
mod operations;
mod presentation;
mod row_meta;
mod semantics;
mod text_measure;
mod thumbnail_cache;
mod thumbnail_fit;
mod transfer;
mod virtualization;
mod volumes;
mod workspace_state;

pub use clipboard::*;
pub use editor_scroll::*;
pub use editor_search::*;
pub use editors::*;
pub use file_open::*;
pub use icons::*;
pub use image_nav::*;
pub use layout::*;
pub use navigation::*;
pub use operations::*;
pub use presentation::*;
pub use row_meta::*;
pub use semantics::*;
pub use text_measure::*;
pub use thumbnail_cache::*;
pub use thumbnail_fit::*;
pub use transfer::*;
pub use virtualization::*;
pub use volumes::*;
pub use workspace_state::*;

use zeex_core::{
    CoreCommand, CoreEvent, DirectoryPage, DirectoryRange, MAX_DIRECTORY_ROWS, SelectionState,
    SessionAction, SessionContextActions, SessionSnapshot, StorageEntryKind, StorageEntryMetadata,
    TabSnapshot,
};

#[derive(Debug, Clone, Copy)]
pub struct FolderView<'a> {
    session: &'a SessionSnapshot,
    tab: &'a TabSnapshot,
}

impl<'a> FolderView<'a> {
    #[must_use]
    pub fn new(session: &'a SessionSnapshot) -> Option<Self> {
        Some(Self {
            session,
            tab: session.active_tab()?,
        })
    }

    #[must_use]
    pub fn session(self) -> &'a SessionSnapshot {
        self.session
    }

    #[must_use]
    pub fn active_tab(self) -> &'a TabSnapshot {
        self.tab
    }

    #[must_use]
    pub fn current_path(self) -> &'a str {
        &self.tab.current_path
    }

    #[must_use]
    pub fn selection(self) -> &'a SelectionState {
        &self.tab.selection
    }

    #[must_use]
    pub fn available_actions(self) -> &'a SessionContextActions {
        &self.session.context_actions
    }

    #[must_use]
    pub fn action(self, action: SessionAction) -> CoreCommand {
        CoreCommand::Session {
            session_id: self.session.session_id.clone(),
            action,
        }
    }

    #[must_use]
    pub fn open(self, path: impl Into<String>) -> CoreCommand {
        self.action(SessionAction::NavigateTo { path: path.into() })
    }

    #[must_use]
    pub fn back(self) -> CoreCommand {
        self.action(SessionAction::Back)
    }

    #[must_use]
    pub fn toggle_selection(self, path: impl Into<String>) -> CoreCommand {
        self.action(SessionAction::ToggleSelection { path: path.into() })
    }

    #[must_use]
    pub fn select_only(self, path: impl Into<String>) -> CoreCommand {
        self.action(SessionAction::SelectOnly { path: path.into() })
    }

    #[must_use]
    pub fn select_many(self, paths: Vec<String>) -> CoreCommand {
        self.action(SessionAction::SelectMany { paths })
    }

    #[must_use]
    pub fn select_all(self) -> CoreCommand {
        self.action(SessionAction::SelectAll)
    }

    #[must_use]
    pub fn clear_selection(self) -> CoreCommand {
        self.action(SessionAction::ClearSelection)
    }

    #[must_use]
    pub fn first_page(self, visible_rows: u32) -> CoreCommand {
        self.request(0, visible_rows, None)
    }

    fn request(self, offset: u32, rows: u32, revision: Option<String>) -> CoreCommand {
        CoreCommand::ListDirectoryRange {
            session_id: self.session.session_id.clone(),
            tab_id: self.tab.tab_id.clone(),
            path: self.tab.current_path.clone(),
            range: DirectoryRange {
                offset,
                limit: rows.clamp(1, MAX_DIRECTORY_ROWS),
                revision,
            },
        }
    }

    #[must_use]
    pub fn page(self, request: &CoreCommand, response: &'a CoreEvent) -> Option<FolderPage<'a>> {
        let CoreCommand::ListDirectoryRange {
            session_id,
            tab_id,
            path,
            ..
        } = request
        else {
            return None;
        };
        if session_id != &self.session.session_id
            || tab_id != &self.tab.tab_id
            || path != &self.tab.current_path
        {
            return None;
        }
        Some(FolderPage {
            view: self,
            data: request.directory_page(response)?,
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FolderPage<'a> {
    view: FolderView<'a>,
    data: &'a DirectoryPage,
}

impl<'a> FolderPage<'a> {
    #[must_use]
    pub fn total(self) -> u32 {
        self.data.total
    }

    #[must_use]
    pub fn window(self, first: u32, visible_rows: u32) -> Option<CoreCommand> {
        (first < self.data.total).then(|| {
            self.view
                .request(first, visible_rows, Some(self.data.revision.clone()))
        })
    }

    pub fn rows(self) -> impl Iterator<Item = FolderRow<'a>> {
        (self.data.offset..self.data.total)
            .zip(&self.data.entries)
            .map(move |(index, entry)| FolderRow {
                view: self.view,
                index,
                entry,
            })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FolderRow<'a> {
    view: FolderView<'a>,
    pub index: u32,
    pub entry: &'a StorageEntryMetadata,
}

impl FolderRow<'_> {
    #[must_use]
    pub fn selected(self) -> bool {
        self.view.tab.selection.contains(&self.entry.relative_path)
    }

    #[must_use]
    pub fn toggle_selection(self) -> CoreCommand {
        self.view.toggle_selection(self.entry.relative_path.clone())
    }

    #[must_use]
    pub fn select_only(self) -> CoreCommand {
        self.view.select_only(self.entry.relative_path.clone())
    }

    #[must_use]
    pub fn open_folder(self) -> Option<CoreCommand> {
        (self.entry.kind == StorageEntryKind::Directory)
            .then(|| self.view.open(self.entry.relative_path.clone()))
    }
}
