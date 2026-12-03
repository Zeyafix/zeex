use std::ffi::OsStr;
use std::path::Path;

use crate::contracts::StorageEntryKind;
use crate::fs::StorageRoot;
use crate::session::state::{ClientSession, TabState};
use crate::session::types::{FolderContextAction, SelectionContextAction, SessionContextActions};

fn single_file_editor_action(name: &str) -> Option<SelectionContextAction> {
    let extension = Path::new(name).extension().and_then(OsStr::to_str)?;
    if extension.eq_ignore_ascii_case("txt") {
        return Some(SelectionContextAction::EditText);
    }
    if extension.eq_ignore_ascii_case("png")
        || extension.eq_ignore_ascii_case("jpeg")
        || extension.eq_ignore_ascii_case("jpg")
    {
        return Some(SelectionContextAction::EditImage);
    }
    None
}

pub(crate) fn compute_context_actions(
    root: &StorageRoot,
    session: &ClientSession,
    active_tab: &TabState,
) -> SessionContextActions {
    let mut folder_actions = vec![
        FolderContextAction::CreateFile,
        FolderContextAction::CreateDirectory,
    ];
    if session
        .clipboard
        .as_ref()
        .is_some_and(|clipboard| !clipboard.is_empty())
    {
        folder_actions.push(FolderContextAction::Paste);
        folder_actions.push(FolderContextAction::CancelClipboard);
    }

    let selected_count = active_tab.selected_paths.len();
    let selection_actions = if selected_count == 0 {
        Vec::new()
    } else if selected_count == 1 {
        let mut actions = vec![SelectionContextAction::Open];
        if let Some(single_path) = active_tab.selected_paths.iter().next()
            && let Ok(metadata) = root.entry_metadata(single_path)
            && metadata.kind == StorageEntryKind::File
            && let Some(editor_action) = single_file_editor_action(&metadata.name)
        {
            actions.push(editor_action);
        }
        actions.push(SelectionContextAction::Copy);
        actions.push(SelectionContextAction::Cut);
        actions.push(SelectionContextAction::Rename);
        actions.push(SelectionContextAction::Delete);
        actions
    } else {
        vec![
            SelectionContextAction::Copy,
            SelectionContextAction::Cut,
            SelectionContextAction::Delete,
        ]
    };

    SessionContextActions {
        folder_actions,
        selection_actions,
    }
}
