use std::ffi::OsStr;
use std::path::Path;

use crate::contracts::StorageEntryKind;
use crate::fs::StorageRoot;
use crate::session::state::{ClientSession, TabState};
use crate::session::types::{FolderContextAction, SelectionContextAction, SessionContextActions};

fn single_file_editor_action(name: &str, readonly: bool) -> Option<SelectionContextAction> {
    let extension = Path::new(name).extension().and_then(OsStr::to_str)?;
    if extension.eq_ignore_ascii_case("txt") {
        return Some(if readonly {
            SelectionContextAction::ViewText
        } else {
            SelectionContextAction::EditText
        });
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
    let dir_readonly = root.is_path_read_only(&active_tab.current_path);
    let mut folder_actions = Vec::new();
    if !dir_readonly {
        folder_actions.push(FolderContextAction::CreateFile);
        folder_actions.push(FolderContextAction::CreateDirectory);
    }
    if session
        .clipboard
        .as_ref()
        .is_some_and(|clipboard| !clipboard.is_empty())
    {
        if !dir_readonly {
            folder_actions.push(FolderContextAction::Paste);
        }
        folder_actions.push(FolderContextAction::CancelClipboard);
    }

    let selected_count = active_tab.selected_paths.len();
    let selection_actions = if selected_count == 0 {
        Vec::new()
    } else if selected_count == 1 {
        let mut actions = vec![SelectionContextAction::Open];
        let mut entry_readonly = dir_readonly;
        if let Some(single_path) = active_tab.selected_paths.iter().next()
            && let Ok(metadata) = root.entry_metadata(single_path)
        {
            entry_readonly = dir_readonly || metadata.readonly;
            if metadata.kind == StorageEntryKind::File
                && let Some(editor_action) =
                    single_file_editor_action(&metadata.name, entry_readonly)
            {
                actions.push(editor_action);
            }
        }
        actions.push(SelectionContextAction::Copy);
        if !entry_readonly {
            actions.push(SelectionContextAction::Cut);
            actions.push(SelectionContextAction::Rename);
            actions.push(SelectionContextAction::Delete);
        }
        actions
    } else {
        let mut actions = vec![SelectionContextAction::Copy];
        let all_writable = !dir_readonly
            && active_tab
                .selected_paths
                .iter()
                .all(|path| root.entry_metadata(path).is_ok_and(|meta| !meta.readonly));
        if all_writable {
            actions.push(SelectionContextAction::Cut);
            actions.push(SelectionContextAction::Delete);
        }
        actions
    };

    SessionContextActions {
        folder_actions,
        selection_actions,
    }
}
