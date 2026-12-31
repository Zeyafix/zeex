use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::{LOCAL_RUNTIME_STATE_FILE_NAME, MountedVolumeSpec};
use zeex_ui::{PersistedTextViewport, WorkspaceUiState};

use crate::phone::Phone;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn create(label: &str) -> TestResult<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "zeex-android-restart-{label}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn phone_persists_tabs_drafts_ui_state_and_surfaces_external_conflicts_across_restart()
-> TestResult {
    let temp = TempDir::create("full")?;
    let state = temp.0.join("state");
    let storage = temp.0.join("storage");
    fs::create_dir_all(&state)?;
    fs::create_dir_all(storage.join("Docs"))?;
    fs::write(storage.join("Docs/notes.txt"), b"hello before restart\n")?;

    let (doc_id, active_tab_id) = {
        let phone = Phone::open_volumes(&state, vec![MountedVolumeSpec::primary(&storage)])?;
        let opened = phone.open_text(String::from("Docs/notes.txt")).await?;
        let doc_id = opened
            .get("documentId")
            .and_then(serde_json::Value::as_str)
            .ok_or("missing documentId")?
            .to_owned();
        let active_tab = opened
            .pointer("/navigation/active")
            .and_then(serde_json::Value::as_str)
            .ok_or("missing active tab")?
            .to_owned();
        let _ = phone
            .execute(zeex_core::CoreCommand::UpdateTextDocument {
                session_id: phone.session.clone(),
                document_id: doc_id.clone(),
                content: String::from("edited draft survives restart\n"),
            })
            .await?;
        let mut ui = WorkspaceUiState::default();
        ui.set_folder_scroll_for(&active_tab, "primary", "Docs", 12, -4);
        ui.set_text_viewport(
            &active_tab,
            PersistedTextViewport {
                selection_start: 6,
                selection_end: 12,
                scroll_pos: 240,
                read_only_history: Vec::new(),
            },
        );
        let _ = phone.save_ui_state(&ui)?;
        let _ = phone.persist_state().await?;
        (doc_id, active_tab)
    };

    fs::write(
        storage.join("Docs/notes.txt"),
        b"changed on disk while closed\n",
    )?;

    let reopened = Phone::open_volumes(&state, vec![MountedVolumeSpec::primary(&storage)])?;
    let ui_json = reopened.load_ui_state()?;
    let saved_tab = ui_json
        .get("tabs")
        .and_then(|tabs| tabs.get(&active_tab_id))
        .ok_or("missing saved tab UI state")?;
    assert_eq!(
        saved_tab
            .get("folderVolumeId")
            .and_then(serde_json::Value::as_str),
        Some("primary")
    );
    assert_eq!(
        saved_tab
            .get("folderPath")
            .and_then(serde_json::Value::as_str),
        Some("Docs")
    );
    assert_eq!(
        saved_tab
            .get("folderFirstVisible")
            .and_then(serde_json::Value::as_u64),
        Some(12)
    );
    assert_eq!(
        saved_tab
            .pointer("/text/scrollPos")
            .and_then(serde_json::Value::as_i64),
        Some(240)
    );

    let restored = reopened.get_text(doc_id).await?;
    assert_eq!(
        restored
            .pointer("/snapshot/content")
            .and_then(serde_json::Value::as_str),
        Some("edited draft survives restart\n")
    );
    assert_eq!(
        restored
            .pointer("/externalConflict/deleted")
            .and_then(serde_json::Value::as_bool),
        Some(false)
    );
    Ok(())
}

#[tokio::test]
async fn foreground_scroll_replaces_the_background_viewport_without_another_runtime_flush()
-> TestResult {
    let temp = TempDir::create("scroll")?;
    let state = temp.0.join("state");
    let storage = temp.0.join("storage");
    fs::create_dir_all(&storage)?;
    fs::write(storage.join("scroll.txt"), "line\n".repeat(2500))?;
    let open = || Phone::open_volumes(&state, vec![MountedVolumeSpec::primary(&storage)]);
    let phone = open()?;
    let opened = phone.open_text(String::from("scroll.txt")).await?;
    let tab = opened
        .pointer("/navigation/active")
        .and_then(serde_json::Value::as_str)
        .ok_or("missing active tab")?;
    let mut ui = WorkspaceUiState::default();
    let mut viewport = PersistedTextViewport {
        scroll_pos: 680,
        ..Default::default()
    };
    ui.set_text_viewport(tab, viewport.clone());
    phone.save_ui_state(&ui)?;
    phone.persist_state().await?;
    drop(phone);

    let resumed = open()?;
    let mut restored: WorkspaceUiState = serde_json::from_value(resumed.load_ui_state()?)?;
    assert_eq!(restored.text_viewport(tab), Some(&viewport));
    viewport.scroll_pos = 320;
    restored.set_text_viewport(tab, viewport.clone());
    resumed.save_ui_state(&restored)?;
    drop(resumed);

    let restarted = open()?;
    let latest: WorkspaceUiState = serde_json::from_value(restarted.load_ui_state()?)?;
    assert_eq!(latest.text_viewport(tab), Some(&viewport));
    Ok(())
}

#[tokio::test]
async fn phone_recovers_cleanly_from_corrupt_persisted_state() -> TestResult {
    let temp = TempDir::create("corrupt")?;
    let state = temp.0.join("state");
    let storage = temp.0.join("storage");
    fs::create_dir_all(&state)?;
    fs::create_dir_all(&storage)?;
    fs::write(state.join(LOCAL_RUNTIME_STATE_FILE_NAME), b"corrupted!!")?;
    fs::write(state.join("workspace-ui-state.txt"), b"garbage")?;

    let phone = Phone::open_volumes(&state, vec![MountedVolumeSpec::primary(&storage)])?;
    let ui_json = phone.load_ui_state()?;
    assert!(
        ui_json
            .get("tabs")
            .and_then(serde_json::Value::as_object)
            .is_none_or(serde_json::Map::is_empty)
    );
    Ok(())
}
