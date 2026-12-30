use std::cell::RefCell;
use std::collections::BTreeMap;

use super::*;

fn fake_hwnd(id: usize) -> HWND {
    HWND(std::ptr::without_provenance_mut(id))
}

fn fake_text_state(mode: Option<TextMode>) -> TextEditorState {
    TextEditorState {
        mode,
        confirm: None,
        suppress_change: false,
        pending_sync: None,
        back: fake_hwnd(1),
        title: fake_hwnd(2),
        dirty: fake_hwnd(3),
        undo: fake_hwnd(4),
        redo: fake_hwnd(5),
        save: fake_hwnd(6),
        banner: fake_hwnd(7),
        confirm_primary: fake_hwnd(8),
        confirm_secondary: fake_hwnd(9),
        confirm_cancel: fake_hwnd(10),
        input: fake_hwnd(11),
        error_label: fake_hwnd(12),
        error_back: fake_hwnd(13),
        prev_window: fake_hwnd(14),
        window_label: fake_hwnd(15),
        next_window: fake_hwnd(16),
        search: TextSearchBar::fake(20),
    }
}

fn collect_visibility(state: &TextEditorState, settings_open: bool) -> BTreeMap<isize, bool> {
    let rect = RECT {
        left: 0,
        top: 0,
        right: 824,
        bottom: 611,
    };
    let out = RefCell::new(BTreeMap::new());
    state.place(
        rect,
        [20, 784, 36, 124],
        settings_open,
        0,
        &|hwnd, _, _, _, _, vis| {
            out.borrow_mut().insert(hwnd.0 as isize, vis);
        },
    );
    out.into_inner()
}

#[test]
fn readonly_protected_text_shows_banner_and_hides_editing_actions() {
    let state = fake_text_state(Some(TextMode::ReadOnly {
        path: "protected/config.txt".to_owned(),
        history: Vec::new(),
        current_offset: 0,
        next_offset: 0,
        has_more: false,
        show_pager: false,
    }));
    let vis = collect_visibility(&state, false);
    assert_eq!(vis.get(&(state.banner.0 as isize)), Some(&true));
    assert_eq!(vis.get(&(state.input.0 as isize)), Some(&true));
    assert_eq!(vis.get(&(state.save.0 as isize)), Some(&false));
    assert_eq!(vis.get(&(state.undo.0 as isize)), Some(&false));
    assert_eq!(vis.get(&(state.redo.0 as isize)), Some(&false));
    assert_eq!(vis.get(&(state.dirty.0 as isize)), Some(&false));
    assert_eq!(vis.get(&(state.prev_window.0 as isize)), Some(&false));
    assert_eq!(
        vis.get(&(state.search.toggle_handle().0 as isize)),
        Some(&true)
    );
}

#[test]
fn loading_and_error_states_hide_search_trigger_while_open_find_bar_lays_out() {
    let loading = fake_text_state(Some(TextMode::Loading));
    let vis_loading = collect_visibility(&loading, false);
    assert_eq!(
        vis_loading.get(&(loading.search.toggle_handle().0 as isize)),
        Some(&false)
    );
    let err = fake_text_state(Some(TextMode::Error));
    let vis_err = collect_visibility(&err, false);
    assert_eq!(
        vis_err.get(&(err.search.toggle_handle().0 as isize)),
        Some(&false)
    );

    let mut editable = fake_text_state(Some(TextMode::Editable {
        path: "notes.txt".to_owned(),
        document_id: "doc-1".to_owned(),
        meta_subtitle: "UTF-8".to_owned(),
        dirty: false,
        can_undo: false,
        can_redo: false,
    }));
    editable
        .search
        .set_test_open_with_query("alpha", "Alpha beta alpha");
    let (wide_h, wide_map) = editable.search.layout_bounds([16, 784, 36, 120], 64, true);
    assert_eq!(wide_h, 44);
    for handle in [
        editable.search.query_input_handle(),
        editable.search.clear_handle(),
        editable.search.counter_handle(),
        editable.search.prev_handle(),
        editable.search.next_handle(),
        editable.search.close_handle(),
    ] {
        assert_eq!(wide_map.get(&(handle.0 as isize)).map(|v| v.1), Some(true));
    }
    let (narrow_h, _) = editable.search.layout_bounds([16, 360, 56, 100], 64, true);
    assert!(narrow_h > wide_h);
}

#[test]
fn editable_text_shows_editing_actions_and_unsaved_exit_prompt() {
    let mut state = fake_text_state(Some(TextMode::Editable {
        path: "notes.txt".to_owned(),
        document_id: "doc-1".to_owned(),
        meta_subtitle: "UTF-8".to_owned(),
        dirty: true,
        can_undo: true,
        can_redo: false,
    }));
    let vis = collect_visibility(&state, false);
    assert_eq!(vis.get(&(state.save.0 as isize)), Some(&true));
    assert_eq!(vis.get(&(state.undo.0 as isize)), Some(&true));
    assert_eq!(vis.get(&(state.redo.0 as isize)), Some(&true));
    assert_eq!(vis.get(&(state.dirty.0 as isize)), Some(&true));
    assert_eq!(vis.get(&(state.banner.0 as isize)), Some(&false));

    state.confirm = Some(TextConfirm::UnsavedExit {
        target: CloseTarget::BackToFiles,
    });
    let confirm_vis = collect_visibility(&state, false);
    assert_eq!(confirm_vis.get(&(state.banner.0 as isize)), Some(&true));
    assert_eq!(
        confirm_vis.get(&(state.confirm_primary.0 as isize)),
        Some(&true)
    );
    assert_eq!(
        confirm_vis.get(&(state.confirm_secondary.0 as isize)),
        Some(&true)
    );
    assert_eq!(
        confirm_vis.get(&(state.confirm_cancel.0 as isize)),
        Some(&true)
    );

    let hidden_by_settings = collect_visibility(&state, true);
    assert_eq!(
        hidden_by_settings.get(&(state.input.0 as isize)),
        Some(&false)
    );
}
