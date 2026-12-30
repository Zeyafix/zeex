use std::fmt::Write as _;
use std::fs;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    },
    System::Variant::VARIANT,
    UI::{
        Accessibility::{
            CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
            TreeScope_Subtree, UIA_AutomationIdPropertyId, UIA_InvokePatternId,
        },
        Input::KeyboardAndMouse::{IsWindowEnabled, VK_ESCAPE, VK_F3, VK_RETURN},
        WindowsAndMessaging::{
            GetDlgItem, GetWindowTextW, IsWindowVisible, PostMessageW, SetWindowTextW, WM_CLOSE,
            WM_KEYDOWN,
        },
    },
};
use windows::core::HSTRING;
use zeex_core::search_text_case_insensitive;
use zeex_ui::{Palette, SearchHighlightPalette};

use super::editors::{
    TEXT_BACK, TEXT_DIRTY, TEXT_INPUT, TEXT_NEXT_WINDOW, TEXT_REDO, TEXT_SAVE, TEXT_SEARCH,
    TEXT_SEARCH_CLEAR, TEXT_SEARCH_CLOSE, TEXT_SEARCH_COUNTER, TEXT_SEARCH_INPUT, TEXT_SEARCH_NEXT,
    TEXT_SEARCH_PREV, TEXT_UNDO, get_richedit_char_back_color, get_richedit_scroll_y,
};
use super::run_for_test;
use super::theme::bgr;
use super::uia_test::UIA_TEST_LOCK;
use crate::tests::{approve_next_manual_pairing, fixture};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn find_by_id(
    uia: &IUIAutomation,
    root: &IUIAutomationElement,
    id: &str,
) -> Option<IUIAutomationElement> {
    unsafe {
        let condition = uia
            .CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from(id))
            .ok()?;
        root.FindFirst(TreeScope_Subtree, &condition).ok()
    }
}

fn wait_for<T>(
    label: &str,
    timeout: Duration,
    mut check: impl FnMut() -> Option<T>,
) -> TestResult<T> {
    let start = Instant::now();
    let mut step_ms = 5_u64;
    while start.elapsed() < timeout {
        if let Some(value) = check() {
            return Ok(value);
        }
        thread::sleep(Duration::from_millis(step_ms));
        step_ms = (step_ms * 2).min(25);
    }
    Err(format!("timed out waiting for: {label}").into())
}

fn invoke_btn(uia: &IUIAutomation, root: HWND, id: usize) -> TestResult {
    let hwnd = wait_for("button_visible", Duration::from_secs(5), || unsafe {
        let h = GetDlgItem(Some(root), i32::try_from(id).ok()?).ok()?;
        IsWindowVisible(h).as_bool().then_some(h)
    })?;
    unsafe {
        let elem = uia.ElementFromHandle(hwnd)?;
        let pattern: IUIAutomationInvokePattern = elem.GetCurrentPatternAs(UIA_InvokePatternId)?;
        pattern.Invoke()?;
    }
    Ok(())
}

fn invoke_row(uia: &IUIAutomation, list: &IUIAutomationElement, path: &str) -> TestResult {
    let row = wait_for("row_present", Duration::from_secs(5), || {
        find_by_id(uia, list, &format!("row:{path}"))
    })?;
    unsafe {
        let pattern: IUIAutomationInvokePattern = row.GetCurrentPatternAs(UIA_InvokePatternId)?;
        pattern.Invoke()?;
    }
    Ok(())
}

fn read_ctrl_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    let count = usize::try_from(len).unwrap_or(0).min(buf.len());
    buf.get(..count)
        .map(String::from_utf16_lossy)
        .unwrap_or_default()
}

fn build_editable_search_doc() -> String {
    let mut out = String::from("Header: ПРИВЕТ мир\nRocket 🚀 Café line\n");
    for idx in 1..=120 {
        let _ = writeln!(
            out,
            "Filler line {idx:03} for vertical scroll verification."
        );
    }
    out.push_str("Deep match: Привет снова и привет финал\n");
    out.push_str("Emoji tail: 🚀 CAFÉ\n");
    out
}

fn build_oversized_readonly_doc() -> String {
    let mut out = String::with_capacity(2_300_000);
    out.push_str("WindowOne Alpha token\n");
    for idx in 1..=45_000 {
        if idx == 1_400 {
            out.push_str("WindowTwo ALPHA token\n");
        }
        let _ = writeln!(
            out,
            "Log entry {idx:05}: steady telemetry payload without target keyword."
        );
    }
    out
}

struct SearchHandles {
    input: HWND,
    dirty: HWND,
    search_input: HWND,
    clear: HWND,
    counter: HWND,
    prev: HWND,
    next: HWND,
    close: HWND,
}

fn lookup_search_handles(root_hwnd: HWND) -> TestResult<SearchHandles> {
    let item = |id: usize| -> TestResult<HWND> {
        Ok(unsafe { GetDlgItem(Some(root_hwnd), i32::try_from(id)?)? })
    };
    Ok(SearchHandles {
        input: item(TEXT_INPUT)?,
        dirty: item(TEXT_DIRTY)?,
        search_input: item(TEXT_SEARCH_INPUT)?,
        clear: item(TEXT_SEARCH_CLEAR)?,
        counter: item(TEXT_SEARCH_COUNTER)?,
        prev: item(TEXT_SEARCH_PREV)?,
        next: item(TEXT_SEARCH_NEXT)?,
        close: item(TEXT_SEARCH_CLOSE)?,
    })
}

fn verify_search_step_and_zero_state(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    handles: &SearchHandles,
) -> TestResult {
    unsafe {
        let _ = PostMessageW(
            Some(handles.search_input),
            WM_KEYDOWN,
            WPARAM(usize::from(VK_RETURN.0)),
            LPARAM(0),
        );
    }
    wait_for("counter_2_of_3", Duration::from_secs(5), || {
        (read_ctrl_text(handles.counter) == "2 / 3").then_some(())
    })?;
    wait_for("scrolled_to_deep_match", Duration::from_secs(5), || {
        (get_richedit_scroll_y(handles.input) > 100).then_some(())
    })?;

    invoke_btn(uia, root_hwnd, TEXT_SEARCH_NEXT)?;
    wait_for("counter_3_of_3", Duration::from_secs(5), || {
        (read_ctrl_text(handles.counter) == "3 / 3").then_some(())
    })?;
    unsafe {
        let _ = PostMessageW(
            Some(root_hwnd),
            WM_KEYDOWN,
            WPARAM(usize::from(VK_F3.0)),
            LPARAM(0),
        );
    }
    wait_for("counter_wrapped_to_1_of_3", Duration::from_secs(5), || {
        (read_ctrl_text(handles.counter) == "1 / 3").then_some(())
    })?;
    invoke_btn(uia, root_hwnd, TEXT_SEARCH_PREV)?;
    wait_for(
        "counter_wrapped_back_to_3_of_3",
        Duration::from_secs(5),
        || (read_ctrl_text(handles.counter) == "3 / 3").then_some(()),
    )?;

    unsafe {
        let _ = SetWindowTextW(handles.search_input, &HSTRING::from("café"));
    }
    wait_for("counter_cafe_2", Duration::from_secs(5), || {
        (read_ctrl_text(handles.counter) == "1 / 2" || read_ctrl_text(handles.counter) == "2 / 2")
            .then_some(())
    })?;

    unsafe {
        let _ = SetWindowTextW(handles.search_input, &HSTRING::from("nonexistent_xyz"));
    }
    wait_for("counter_zero", Duration::from_secs(5), || {
        (read_ctrl_text(handles.counter) == "0 / 0").then_some(())
    })?;
    assert!(unsafe { !IsWindowEnabled(handles.prev).as_bool() });
    assert!(unsafe { !IsWindowEnabled(handles.next).as_bool() });

    invoke_btn(uia, root_hwnd, TEXT_SEARCH_CLEAR)?;
    wait_for("counter_cleared", Duration::from_secs(5), || {
        (read_ctrl_text(handles.counter).is_empty()
            && read_ctrl_text(handles.search_input).is_empty())
        .then_some(())
    })?;
    assert!(unsafe { !IsWindowVisible(handles.dirty).as_bool() });
    Ok(())
}

fn verify_editable_search_and_highlights(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    handles: &SearchHandles,
    doc_text: &str,
) -> TestResult {
    let expected_privet = search_text_case_insensitive(doc_text, "привет", 100);
    assert_eq!(expected_privet.matches.len(), 3);
    let first_match = expected_privet
        .matches
        .first()
        .copied()
        .ok_or("missing first match")?;
    let second_match = expected_privet
        .matches
        .get(1)
        .copied()
        .ok_or("missing second match")?;

    invoke_btn(uia, root_hwnd, TEXT_SEARCH)?;
    wait_for("search_input_visible", Duration::from_secs(5), || unsafe {
        IsWindowVisible(handles.search_input)
            .as_bool()
            .then_some(())
    })?;
    assert_eq!(read_ctrl_text(handles.counter), "");
    assert!(unsafe { !IsWindowVisible(handles.clear).as_bool() });
    assert!(unsafe { !IsWindowEnabled(handles.prev).as_bool() });
    assert!(unsafe { !IsWindowEnabled(handles.next).as_bool() });

    unsafe {
        let _ = SetWindowTextW(handles.search_input, &HSTRING::from("привет"));
    }
    wait_for("counter_1_of_3", Duration::from_secs(5), || {
        (read_ctrl_text(handles.counter) == "1 / 3").then_some(())
    })?;
    assert!(unsafe { IsWindowVisible(handles.clear).as_bool() });
    assert!(unsafe { IsWindowEnabled(handles.prev).as_bool() });
    assert!(unsafe { IsWindowEnabled(handles.next).as_bool() });
    assert!(unsafe { !IsWindowVisible(handles.dirty).as_bool() });

    let light_colors = SearchHighlightPalette::for_palette(Palette::LIGHT);
    let dark_colors = SearchHighlightPalette::for_palette(Palette::DARK);
    let active_bg = get_richedit_char_back_color(handles.input, first_match.utf16_start);
    let passive_bg = get_richedit_char_back_color(handles.input, second_match.utf16_start);
    let normal_bg = get_richedit_char_back_color(handles.input, 0);
    let is_light = active_bg == bgr(light_colors.active_match_bg).0;
    let is_dark = active_bg == bgr(dark_colors.active_match_bg).0;
    assert!(
        is_light || is_dark,
        "expected themed active highlight color, got {active_bg:#x}"
    );
    let expected_colors = if is_dark { dark_colors } else { light_colors };
    let expected_surface = if is_dark {
        Palette::DARK.surface
    } else {
        Palette::LIGHT.surface
    };
    assert_eq!(passive_bg, bgr(expected_colors.match_bg).0);
    assert_eq!(normal_bg, bgr(expected_surface).0);

    verify_search_step_and_zero_state(uia, root_hwnd, handles)?;

    verify_live_edit_undo_redo_and_escape(
        uia,
        root_hwnd,
        handles,
        first_match.utf16_start,
        expected_surface,
    )
}

fn verify_live_edit_undo_redo_and_escape(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    handles: &SearchHandles,
    first_match_utf16: u32,
    expected_surface: u32,
) -> TestResult {
    unsafe {
        let _ = SetWindowTextW(handles.search_input, &HSTRING::from("привет"));
    }
    wait_for(
        "counter_restored_for_live_edit",
        Duration::from_secs(5),
        || {
            read_ctrl_text(handles.counter)
                .ends_with("/ 3")
                .then_some(())
        },
    )?;
    unsafe {
        let _ = SetWindowTextW(
            handles.input,
            &HSTRING::from("Только один Привет\r\nВторая строка\r\n"),
        );
    }
    wait_for("counter_refreshed_on_edit", Duration::from_secs(5), || {
        (read_ctrl_text(handles.counter) == "1 / 1").then_some(())
    })?;
    invoke_btn(uia, root_hwnd, TEXT_UNDO)?;
    wait_for("counter_refreshed_on_undo", Duration::from_secs(5), || {
        read_ctrl_text(handles.counter)
            .ends_with("/ 3")
            .then_some(())
    })?;
    invoke_btn(uia, root_hwnd, TEXT_REDO)?;
    wait_for("counter_refreshed_on_redo", Duration::from_secs(5), || {
        (read_ctrl_text(handles.counter) == "1 / 1").then_some(())
    })?;
    invoke_btn(uia, root_hwnd, TEXT_UNDO)?;
    wait_for("undo_clean_again", Duration::from_secs(5), || unsafe {
        (!IsWindowVisible(handles.dirty).as_bool()).then_some(())
    })?;

    unsafe {
        let _ = PostMessageW(
            Some(handles.search_input),
            WM_KEYDOWN,
            WPARAM(usize::from(VK_ESCAPE.0)),
            LPARAM(0),
        );
    }
    wait_for(
        "esc_closed_find_bar_only",
        Duration::from_secs(5),
        || unsafe {
            (!IsWindowVisible(handles.search_input).as_bool()
                && IsWindowVisible(handles.input).as_bool())
            .then_some(())
        },
    )?;
    assert_eq!(
        get_richedit_char_back_color(handles.input, first_match_utf16),
        bgr(expected_surface).0
    );
    invoke_btn(uia, root_hwnd, TEXT_BACK)?;
    Ok(())
}

fn verify_readonly_window_search(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    handles: &SearchHandles,
) -> TestResult {
    let undo_hwnd = unsafe { GetDlgItem(Some(root_hwnd), i32::try_from(TEXT_UNDO)?)? };
    let save_hwnd = unsafe { GetDlgItem(Some(root_hwnd), i32::try_from(TEXT_SAVE)?)? };
    assert!(unsafe { !IsWindowVisible(undo_hwnd).as_bool() });
    assert!(unsafe { !IsWindowVisible(save_hwnd).as_bool() });

    invoke_btn(uia, root_hwnd, TEXT_SEARCH)?;
    wait_for("readonly_search_open", Duration::from_secs(5), || unsafe {
        IsWindowVisible(handles.search_input)
            .as_bool()
            .then_some(())
    })?;
    unsafe {
        let _ = SetWindowTextW(handles.search_input, &HSTRING::from("windowone"));
    }
    wait_for("readonly_window_match", Duration::from_secs(5), || {
        (read_ctrl_text(handles.counter) == "1 / 1 · Window").then_some(())
    })?;

    invoke_btn(uia, root_hwnd, TEXT_NEXT_WINDOW)?;
    wait_for("readonly_next_window_zero", Duration::from_secs(5), || {
        (read_ctrl_text(handles.counter) == "0 / 0 · Window").then_some(())
    })?;

    invoke_btn(uia, root_hwnd, TEXT_SEARCH_CLOSE)?;
    wait_for(
        "readonly_search_closed",
        Duration::from_secs(5),
        || unsafe { (!IsWindowVisible(handles.close).as_bool()).then_some(()) },
    )?;
    invoke_btn(uia, root_hwnd, TEXT_BACK)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_uia_text_editor_search_highlights_navigation_and_readonly_windows() -> TestResult {
    let _guard = UIA_TEST_LOCK.lock().await;
    let (root_dir, server, pair) = fixture("uia-text-search").await?;
    let storage = root_dir.0.join("storage");
    let editable_text = build_editable_search_doc();
    fs::write(storage.join("search_editable.txt"), &editable_text)?;
    fs::write(
        storage.join("search_readonly.txt"),
        build_oversized_readonly_doc(),
    )?;

    let (tx, rx) = mpsc::channel();
    let gui_thread = thread::spawn(move || {
        let _ = run_for_test(Some(pair), tx);
    });

    let handle = rx.recv_timeout(Duration::from_secs(10))?;
    let _ = approve_next_manual_pairing(&server).await?;
    let root_hwnd = HWND(handle.root as *mut _);
    let list_hwnd = HWND(handle.list as *mut _);

    let result: TestResult = async {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let list_elem = uia.ElementFromHandle(list_hwnd)?;
            let handles = lookup_search_handles(root_hwnd)?;
            wait_for("folder_loaded", Duration::from_secs(10), || {
                find_by_id(&uia, &list_elem, "row:search_editable.txt")
            })?;

            invoke_row(&uia, &list_elem, "search_editable.txt")?;
            wait_for("editable_open", Duration::from_secs(5), || {
                (IsWindowVisible(handles.input).as_bool()
                    && read_ctrl_text(handles.input).starts_with("Header:"))
                .then_some(())
            })?;
            verify_editable_search_and_highlights(&uia, root_hwnd, &handles, &editable_text)?;

            wait_for("back_to_list", Duration::from_secs(5), || {
                IsWindowVisible(list_hwnd).as_bool().then_some(())
            })?;
            invoke_row(&uia, &list_elem, "search_readonly.txt")?;
            wait_for("readonly_open", Duration::from_secs(5), || {
                (IsWindowVisible(handles.input).as_bool()
                    && read_ctrl_text(handles.input).starts_with("WindowOne"))
                .then_some(())
            })?;
            verify_readonly_window_search(&uia, root_hwnd, &handles)?;

            CoUninitialize();
        }
        Ok(())
    }
    .await;

    unsafe {
        let _ = PostMessageW(Some(root_hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    let _ = gui_thread.join();
    server.disable().await;
    result
}
