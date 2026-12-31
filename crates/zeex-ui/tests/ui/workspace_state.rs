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

#[test]
fn workspace_ui_state_scopes_folder_scroll_to_volume_and_path_with_legacy_decode() {
    let mut state = WorkspaceUiState::default();
    state.set_folder_scroll_for("tab-1", "primary", "", 14, -6);
    state.set_folder_scroll_for("tab-2", "sd-card", "Photos/Summer 2026", 88, -18);

    assert_eq!(
        state.folder_scroll_for("tab-1", "primary", ""),
        Some((14, -6))
    );
    assert_eq!(state.folder_scroll_for("tab-1", "primary", "Docs"), None);
    assert_eq!(state.folder_scroll_for("tab-1", "sd-card", ""), None);
    assert_eq!(
        state.folder_scroll_for("tab-2", "sd-card", "Photos/Summer 2026"),
        Some((88, -18))
    );
    assert_eq!(state.folder_scroll_for("tab-2", "sd-card", "Photos"), None);

    let encoded = state.encode().unwrap_or_default();
    let decoded = WorkspaceUiState::decode(&encoded);
    assert_eq!(decoded, state);
    assert_eq!(
        decoded.folder_scroll_for("tab-1", "primary", ""),
        Some((14, -6))
    );
    assert_eq!(
        decoded.folder_scroll_for("tab-2", "sd-card", "Photos/Summer 2026"),
        Some((88, -18))
    );

    let mut cleared = decoded;
    cleared.set_folder_scroll_for("tab-1", "primary", "", 0, 0);
    assert_eq!(cleared.folder_scroll_for("tab-1", "primary", ""), None);
    assert!(!cleared.tabs.contains_key("tab-1"));

    let legacy_raw =
        b"zeex-workspace-ui-v1\ntheme\t1\nscroll\ttab-1\t42\t-12\ntext\ttab-1\t2\t5\t90\t0\n";
    let legacy = WorkspaceUiState::decode(legacy_raw);
    assert_eq!(legacy.dark_theme, Some(true));
    assert_eq!(legacy.folder_scroll("tab-1"), Some((42, -12)));
    assert_eq!(legacy.folder_scroll_for("tab-1", "primary", ""), None);
    assert_eq!(legacy.folder_scroll_for("tab-1", "primary", "Docs"), None);
    assert_eq!(
        legacy.text_viewport("tab-1").map(|t| t.scroll_pos),
        Some(90)
    );
}
