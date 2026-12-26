use std::fs;

use zeex_core::{
    ClientKind, ConflictActualState, CoreCommand, CoreEvent, CoreRuntime,
    LOCAL_RUNTIME_STATE_FILE_NAME, MountedVolumeSpec, OpenedTextDocument, SessionAction, SessionId,
    TabActiveView,
};

use crate::support::{TempTestDir, TestResult};

fn seed_multi_tab_session(
    storage: &std::path::Path,
    state_dir: &std::path::Path,
    session_id: &SessionId,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut runtime = CoreRuntime::open_with_state_dir(storage, state_dir)?;
    runtime
        .sessions_mut()
        .create_session(session_id.clone(), ClientKind::Android)?;
    let _ = runtime.execute(CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::NavigateTo {
            path: String::from("Docs/Nested"),
        },
    })?;
    let opened = runtime.execute(CoreCommand::OpenTextDocument {
        session_id: session_id.clone(),
        path: String::from("Docs/Nested/draft.txt"),
        max_editable_bytes: None,
        window_bytes: None,
    })?;
    let CoreEvent::TextDocumentOpened {
        outcome: OpenedTextDocument::Editable { document_id, .. },
        ..
    } = opened
    else {
        return Err("expected editable text open".into());
    };
    let _ = runtime.execute(CoreCommand::UpdateTextDocument {
        session_id: session_id.clone(),
        document_id: document_id.clone(),
        content: String::from("unsaved restart draft\n"),
    })?;
    let _ = runtime.execute(CoreCommand::OpenTab {
        session_id: session_id.clone(),
        path: String::new(),
    })?;
    let _ = runtime.execute(CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::OpenImageView {
            path: String::from("photo.png"),
        },
    })?;
    assert!(state_dir.join(LOCAL_RUNTIME_STATE_FILE_NAME).is_file());
    assert!(!storage.join(".zeex-temp").exists());
    Ok(document_id)
}

#[test]
fn external_state_dir_auto_persists_multi_tab_views_heals_drift_and_surfaces_conflicts()
-> TestResult {
    let temp = TempTestDir::create("restart-external-state")?;
    let storage = temp.path().join("storage");
    let state_dir = temp.path().join("private-state");
    fs::create_dir_all(storage.join("Docs/Nested"))?;
    fs::write(storage.join("Docs/Nested/draft.txt"), b"initial body\n")?;
    fs::write(storage.join("photo.png"), b"\x89PNG\r\n\x1a\n")?;

    let session_id = SessionId::new("android-main")?;
    let doc_id = seed_multi_tab_session(&storage, &state_dir, &session_id)?;

    fs::write(
        storage.join("Docs/Nested/draft.txt"),
        b"modified externally while closed\n",
    )?;
    fs::remove_file(storage.join("photo.png"))?;

    let mut reopened = CoreRuntime::open_with_state_dir(&storage, &state_dir)?;
    assert!(reopened.load_persisted_state_or_recover()?);
    let snap = reopened.sessions().session_snapshot(&session_id)?;
    assert_eq!(snap.tabs.len(), 2);
    let tab1 = snap.tabs.first().ok_or("missing tab 1")?;
    let tab2 = snap.tabs.get(1).ok_or("missing tab 2")?;
    assert_eq!(tab1.current_path, "Docs/Nested");
    assert!(matches!(
        &tab1.active_view,
        TabActiveView::TextEditor {
            path,
            document_id: Some(id),
            is_dirty: true,
            ..
        } if path == "Docs/Nested/draft.txt" && *id == doc_id
    ));
    assert_eq!(tab2.active_view, TabActiveView::Folder);

    let restored = reopened.execute(CoreCommand::GetTextDocument {
        session_id: session_id.clone(),
        document_id: doc_id.clone(),
    })?;
    let CoreEvent::TextDocumentUpdated {
        snapshot,
        external_conflict,
        ..
    } = restored
    else {
        return Err("expected TextDocumentUpdated".into());
    };
    assert_eq!(snapshot.content, "unsaved restart draft\n");
    assert!(snapshot.is_dirty);
    assert!(snapshot.can_undo);
    assert!(matches!(
        external_conflict,
        Some(ConflictActualState::Modified { .. })
    ));

    fs::remove_file(storage.join("Docs/Nested/draft.txt"))?;
    let deleted_check = reopened.execute(CoreCommand::GetTextDocument {
        session_id: session_id.clone(),
        document_id: doc_id.clone(),
    })?;
    assert!(matches!(
        deleted_check,
        CoreEvent::TextDocumentUpdated {
            external_conflict: Some(ConflictActualState::Deleted),
            ..
        }
    ));

    let _ = reopened.execute(CoreCommand::CloseTextDocument {
        session_id: session_id.clone(),
        document_id: doc_id,
    })?;
    let _ = reopened.execute(CoreCommand::CloseTab {
        session_id: session_id.clone(),
        tab_id: tab2.tab_id.clone(),
    })?;

    let mut third = CoreRuntime::open_with_state_dir(&storage, &state_dir)?;
    assert!(third.load_persisted_state_or_recover()?);
    let third_snap = third.sessions().session_snapshot(&session_id)?;
    assert_eq!(third_snap.tabs.len(), 1);
    assert_eq!(third.open_text_document_count(), 0);
    Ok(())
}

#[test]
fn external_state_dir_recovers_corrupt_state_and_heals_deleted_dirs_and_volumes() -> TestResult {
    let temp = TempTestDir::create("restart-corrupt-heal")?;
    let storage = temp.path().join("storage");
    let sd_root = temp.path().join("sdcard");
    let state_dir = temp.path().join("private-state");
    fs::create_dir_all(storage.join("Projects/Deep/Gone"))?;
    fs::create_dir_all(&sd_root)?;
    fs::create_dir_all(&state_dir)?;

    let session_id = SessionId::new("android-main")?;
    {
        let mut runtime = CoreRuntime::open_volumes_with_state_dir(
            vec![
                MountedVolumeSpec::primary(&storage),
                MountedVolumeSpec {
                    volume_id: zeex_core::VolumeId::new("sd-card")?,
                    label: String::from("SD card"),
                    root_path: sd_root,
                    is_primary: false,
                    removable: true,
                    capacity: None,
                },
            ],
            &state_dir,
        )?;
        runtime
            .sessions_mut()
            .create_session(session_id.clone(), ClientKind::Android)?;
        let _ = runtime.execute(CoreCommand::Session {
            session_id: session_id.clone(),
            action: SessionAction::NavigateTo {
                path: String::from("Projects/Deep/Gone"),
            },
        })?;
        let _ = runtime.execute(CoreCommand::OpenTab {
            session_id: session_id.clone(),
            path: String::new(),
        })?;
        let _ = runtime.execute(CoreCommand::Session {
            session_id: session_id.clone(),
            action: SessionAction::SwitchVolume {
                volume_id: zeex_core::VolumeId::new("sd-card")?,
            },
        })?;
    }

    fs::remove_dir_all(storage.join("Projects/Deep"))?;
    let mut reopened = CoreRuntime::open_volumes_with_state_dir(
        vec![MountedVolumeSpec::primary(&storage)],
        &state_dir,
    )?;
    assert!(reopened.load_persisted_state_or_recover()?);
    let snap = reopened.sessions().session_snapshot(&session_id)?;
    assert_eq!(snap.tabs.len(), 2);
    assert_eq!(
        snap.tabs.first().map(|t| t.current_path.as_str()),
        Some("Projects")
    );
    assert_eq!(
        snap.tabs.get(1).map(|t| t.volume_id.as_str()),
        Some("primary")
    );

    fs::write(state_dir.join(LOCAL_RUNTIME_STATE_FILE_NAME), b"{corrupt")?;
    let mut recovered = CoreRuntime::open_with_state_dir(&storage, &state_dir)?;
    assert!(!recovered.load_persisted_state_or_recover()?);
    assert!(!state_dir.join(LOCAL_RUNTIME_STATE_FILE_NAME).exists());
    Ok(())
}
