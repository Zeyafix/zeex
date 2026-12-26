use std::fs;
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;

use zeex_ui::WorkspaceUiState;

#[cfg(all(windows, not(test)))]
fn workspace_state_path() -> Option<PathBuf> {
    if let Some(override_path) = std::env::var_os("ZEEX_WORKSPACE_UI_STATE_PATH")
        && !override_path.is_empty()
    {
        return Some(PathBuf::from(override_path));
    }
    let local_app_data = std::env::var_os("LOCALAPPDATA")?;
    if local_app_data.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(local_app_data)
            .join("ZeEx")
            .join("workspace-ui-state.txt"),
    )
}

#[cfg(all(windows, test))]
fn workspace_state_path() -> Option<PathBuf> {
    let override_path = std::env::var_os("ZEEX_WORKSPACE_UI_STATE_PATH")?;
    if override_path.is_empty() {
        return None;
    }
    Some(PathBuf::from(override_path))
}

pub(crate) fn load_workspace_ui_state_from(path: &Path) -> WorkspaceUiState {
    fs::read(path).map_or_else(
        |_| WorkspaceUiState::default(),
        |bytes| WorkspaceUiState::decode(&bytes),
    )
}

pub(crate) fn save_workspace_ui_state_to(path: &Path, state: &WorkspaceUiState) {
    let Ok(encoded) = state.encode() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, encoded).is_ok() {
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        let _ = fs::rename(&tmp, path);
    }
}

#[cfg(windows)]
pub(crate) fn load_workspace_ui_state() -> WorkspaceUiState {
    workspace_state_path().map_or_else(WorkspaceUiState::default, |path| {
        load_workspace_ui_state_from(&path)
    })
}

#[cfg(windows)]
pub(crate) fn save_workspace_ui_state(state: &WorkspaceUiState) {
    if let Some(path) = workspace_state_path() {
        save_workspace_ui_state_to(&path, state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeex_ui::{PersistedImageViewport, PersistedTextViewport};

    #[test]
    fn workspace_store_atomically_saves_reloads_and_recovers_corrupt_files() {
        let dir = std::env::temp_dir().join(format!("zeex-ws-store-{}", std::process::id()));
        let path = dir.join("workspace-ui-state.txt");
        let _ = fs::remove_dir_all(&dir);

        let mut state = WorkspaceUiState::default();
        state.set_dark_theme(true);
        state.set_folder_scroll("tab-1", 15, 0);
        state.set_text_viewport(
            "tab-1",
            PersistedTextViewport {
                selection_start: 4,
                selection_end: 9,
                scroll_pos: 22,
                read_only_history: vec![0, 65_536],
            },
        );
        state.set_image_viewport(
            "tab-2",
            PersistedImageViewport {
                path: "pic.png".to_owned(),
                zoom_permille: 2000,
                pan_x_milli: 50,
                pan_y_milli: -25,
            },
        );
        save_workspace_ui_state_to(&path, &state);
        assert_eq!(load_workspace_ui_state_from(&path), state);

        state.forget_tab("tab-1");
        save_workspace_ui_state_to(&path, &state);
        let reloaded = load_workspace_ui_state_from(&path);
        assert!(reloaded.text_viewport("tab-1").is_none());
        assert!(reloaded.image_viewport("tab-2").is_some());

        let _ = fs::write(&path, b"not-a-valid-workspace-file");
        assert_eq!(
            load_workspace_ui_state_from(&path),
            WorkspaceUiState::default()
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
