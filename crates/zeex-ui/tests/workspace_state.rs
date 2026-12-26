use std::collections::BTreeSet;

use zeex_ui::{
    MAX_WORKSPACE_UI_STATE_BYTES, MAX_WORKSPACE_UI_TABS, PersistedImageViewport,
    PersistedTextViewport, WorkspaceUiState,
};

#[test]
fn workspace_ui_state_roundtrips_theme_scroll_text_and_image_viewports() {
    let mut state = WorkspaceUiState::default();
    state.set_dark_theme(true);
    state.set_folder_scroll("tab-1", 42, -12);
    state.set_text_viewport(
        "tab-1",
        PersistedTextViewport {
            selection_start: 10,
            selection_end: 25,
            scroll_pos: 18,
            read_only_history: vec![0, 65_536],
        },
    );
    state.set_image_viewport(
        "tab-2",
        PersistedImageViewport {
            path: "Photos/cover.png".to_owned(),
            zoom_permille: 2500,
            pan_x_milli: -120,
            pan_y_milli: 340,
        },
    );

    let encoded = state.encode().unwrap_or_default();
    assert_ne!(encoded.len(), 0);
    let decoded = WorkspaceUiState::decode(&encoded);
    assert_eq!(decoded.dark_theme, Some(true));
    assert_eq!(decoded.folder_scroll("tab-1"), Some((42, -12)));
    assert_eq!(
        decoded.text_viewport("tab-1"),
        Some(&PersistedTextViewport {
            selection_start: 10,
            selection_end: 25,
            scroll_pos: 18,
            read_only_history: vec![0, 65_536],
        })
    );
    assert_eq!(
        decoded.image_viewport("tab-2"),
        Some(&PersistedImageViewport {
            path: "Photos/cover.png".to_owned(),
            zoom_permille: 2500,
            pan_x_milli: -120,
            pan_y_milli: 340,
        })
    );
}

#[test]
fn workspace_ui_state_supports_reversibility_and_corrupt_or_oversized_recovery() {
    let mut state = WorkspaceUiState::default();
    state.set_dark_theme(false);
    state.set_folder_scroll("tab-1", 8, 0);
    state.set_image_viewport(
        "tab-1",
        PersistedImageViewport {
            path: "a.png".to_owned(),
            zoom_permille: 1500,
            pan_x_milli: 0,
            pan_y_milli: 0,
        },
    );
    state.set_folder_scroll("tab-2", 5, 0);

    state.clear_image_viewport("tab-1");
    assert!(state.image_viewport("tab-1").is_none());
    assert_eq!(state.folder_scroll("tab-1"), Some((8, 0)));

    let mut live = BTreeSet::new();
    live.insert("tab-2".to_owned());
    state.retain_tabs(&live);
    assert!(state.folder_scroll("tab-1").is_none());
    assert_eq!(state.folder_scroll("tab-2"), Some((5, 0)));

    state.forget_tab("tab-2");
    assert!(state.tabs.is_empty());

    assert_eq!(
        WorkspaceUiState::decode(b"{corrupt json"),
        WorkspaceUiState::default()
    );
    assert_eq!(
        WorkspaceUiState::decode(br#"{"schemaVersion":99,"darkTheme":true}"#),
        WorkspaceUiState::default()
    );
    let oversized = vec![b' '; MAX_WORKSPACE_UI_STATE_BYTES + 1];
    assert_eq!(
        WorkspaceUiState::decode(&oversized),
        WorkspaceUiState::default()
    );

    let mut many = WorkspaceUiState::default();
    for idx in 0..(MAX_WORKSPACE_UI_TABS + 10) {
        many.set_folder_scroll(
            &format!("tab-{idx:03}"),
            u32::try_from(idx + 1).unwrap_or(1),
            0,
        );
    }
    assert_eq!(many.tabs.len(), MAX_WORKSPACE_UI_TABS);
}
