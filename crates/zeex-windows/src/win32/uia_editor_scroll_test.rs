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
        Input::KeyboardAndMouse::{VK_NEXT, VK_PRIOR},
        WindowsAndMessaging::{
            GetDlgItem, GetWindowTextW, IsWindowVisible, PostMessageW, SB_THUMBPOSITION,
            SB_THUMBTRACK, SendMessageW, SetWindowTextW, WM_CLOSE, WM_KEYDOWN, WM_MOUSEWHEEL,
            WM_VSCROLL,
        },
    },
};
use windows::core::HSTRING;

use super::editors::{
    TEXT_BACK, TEXT_DIRTY, TEXT_INPUT, TEXT_NEXT_WINDOW, TEXT_SAVE, TEXT_UNDO,
    get_richedit_max_scroll_y, get_richedit_scroll_y,
};
use super::run_for_test;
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

fn read_text_prefix(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    let count = usize::try_from(len).unwrap_or(0).min(buf.len());
    buf.get(..count)
        .map(String::from_utf16_lossy)
        .unwrap_or_default()
}

fn wheel_wparam(delta: i16) -> WPARAM {
    WPARAM((usize::from(delta.cast_unsigned())) << 16)
}

fn thumb_wparam(code: i32, pos: u16) -> WPARAM {
    WPARAM((usize::from(pos) << 16) | usize::try_from(code).unwrap_or(0))
}

fn build_long_text(lines: usize) -> String {
    let mut out = String::with_capacity(lines * 64);
    for idx in 1..=lines {
        let _ = writeln!(
            out,
            "Line {idx:04}: ZeEx smooth inertial text editor scrolling verification content."
        );
    }
    out
}

fn verify_editable_long_scroll_and_edit(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    input_hwnd: HWND,
    storage_file: &std::path::Path,
) -> TestResult {
    let max_y = wait_for("editable_scrollable", Duration::from_secs(5), || {
        let m = get_richedit_max_scroll_y(input_hwnd);
        (m > 2_000).then_some(m)
    })?;
    assert!(max_y > 2_000);
    assert_eq!(get_richedit_scroll_y(input_hwnd), 0);

    unsafe {
        let _ = SendMessageW(
            input_hwnd,
            WM_MOUSEWHEEL,
            Some(wheel_wparam(-240)),
            Some(LPARAM(0)),
        );
    }
    let after_wheel = wait_for("wheel_scrolled_down", Duration::from_secs(5), || {
        let y = get_richedit_scroll_y(input_hwnd);
        (y > 60).then_some(y)
    })?;
    let max_after_wheel = get_richedit_max_scroll_y(input_hwnd);

    let target_mid = u16::try_from((max_after_wheel / 2).min(i32::from(u16::MAX))).unwrap_or(4_000);
    unsafe {
        let _ = SendMessageW(
            input_hwnd,
            WM_VSCROLL,
            Some(thumb_wparam(SB_THUMBTRACK.0, target_mid)),
            Some(LPARAM(0)),
        );
    }
    let after_thumb = get_richedit_scroll_y(input_hwnd);
    assert!(
        after_thumb > after_wheel && after_thumb >= i32::from(target_mid).saturating_sub(64),
        "expected thumb scrub near {target_mid}, got {after_thumb}"
    );

    unsafe {
        let _ = SendMessageW(
            input_hwnd,
            WM_VSCROLL,
            Some(thumb_wparam(SB_THUMBPOSITION.0, 0)),
            Some(LPARAM(0)),
        );
    }
    assert_eq!(get_richedit_scroll_y(input_hwnd), 0);

    unsafe {
        let _ = PostMessageW(
            Some(root_hwnd),
            WM_KEYDOWN,
            WPARAM(usize::from(VK_NEXT.0)),
            LPARAM(0),
        );
    }
    let after_page_down = wait_for("pagedown_scrolled", Duration::from_secs(5), || {
        let y = get_richedit_scroll_y(input_hwnd);
        (y > 100).then_some(y)
    })?;
    unsafe {
        let _ = PostMessageW(
            Some(root_hwnd),
            WM_KEYDOWN,
            WPARAM(usize::from(VK_PRIOR.0)),
            LPARAM(0),
        );
    }
    wait_for("pageup_scrolled_back", Duration::from_secs(5), || {
        (get_richedit_scroll_y(input_hwnd) < after_page_down).then_some(())
    })?;

    unsafe {
        let _ = SetWindowTextW(
            input_hwnd,
            &HSTRING::from("edited after scroll\r\nline 2\r\n"),
        );
    }
    let dirty_hwnd = unsafe { GetDlgItem(Some(root_hwnd), i32::try_from(TEXT_DIRTY)?)? };
    wait_for(
        "dirty_after_scroll_edit",
        Duration::from_secs(5),
        || unsafe { IsWindowVisible(dirty_hwnd).as_bool().then_some(()) },
    )?;
    invoke_btn(uia, root_hwnd, TEXT_SAVE)?;
    wait_for(
        "saved_clean_after_scroll",
        Duration::from_secs(5),
        || unsafe { (!IsWindowVisible(dirty_hwnd).as_bool()).then_some(()) },
    )?;
    assert!(fs::read_to_string(storage_file)?.starts_with("edited after scroll"));

    invoke_btn(uia, root_hwnd, TEXT_UNDO)?;
    wait_for("undo_restored_long_text", Duration::from_secs(5), || {
        read_text_prefix(input_hwnd)
            .starts_with("Line 0001:")
            .then_some(())
    })?;
    invoke_btn(uia, root_hwnd, TEXT_SAVE)?;
    wait_for("resaved_after_undo", Duration::from_secs(5), || unsafe {
        (!IsWindowVisible(dirty_hwnd).as_bool()).then_some(())
    })?;
    invoke_btn(uia, root_hwnd, TEXT_BACK)?;
    Ok(())
}

fn verify_readonly_large_scroll_and_pager(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    input_hwnd: HWND,
) -> TestResult {
    let max_y = wait_for("readonly_scrollable", Duration::from_secs(5), || {
        let m = get_richedit_max_scroll_y(input_hwnd);
        (m > 1_000).then_some(m)
    })?;
    assert!(max_y > 1_000);
    assert_eq!(get_richedit_scroll_y(input_hwnd), 0);

    unsafe {
        let _ = SendMessageW(
            input_hwnd,
            WM_MOUSEWHEEL,
            Some(wheel_wparam(-360)),
            Some(LPARAM(0)),
        );
    }
    wait_for("readonly_wheel_scrolled", Duration::from_secs(5), || {
        (get_richedit_scroll_y(input_hwnd) > 80).then_some(())
    })?;

    let max_after_wheel = get_richedit_max_scroll_y(input_hwnd);
    let target = u16::try_from((max_after_wheel / 3).min(i32::from(u16::MAX))).unwrap_or(2_000);
    unsafe {
        let _ = SendMessageW(
            input_hwnd,
            WM_VSCROLL,
            Some(thumb_wparam(SB_THUMBTRACK.0, target)),
            Some(LPARAM(0)),
        );
    }
    assert!(get_richedit_scroll_y(input_hwnd) >= i32::from(target).saturating_sub(64));

    invoke_btn(uia, root_hwnd, TEXT_NEXT_WINDOW)?;
    wait_for(
        "readonly_next_window_resets_scroll",
        Duration::from_secs(5),
        || (get_richedit_scroll_y(input_hwnd) == 0).then_some(()),
    )?;
    invoke_btn(uia, root_hwnd, TEXT_BACK)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_uia_text_editor_inertial_wheel_thumb_drag_and_readonly_scroll() -> TestResult {
    let _guard = UIA_TEST_LOCK.lock().await;
    let (root_dir, server, pair) = fixture("uia-editor-scroll").await?;
    let storage = root_dir.0.join("storage");
    let long_file = storage.join("long_editable.txt");
    fs::write(&long_file, build_long_text(2_500))?;
    let oversized_file = storage.join("oversized_readonly.txt");
    fs::write(&oversized_file, build_long_text(38_000))?;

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
            let input_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(TEXT_INPUT)?)?;
            wait_for("folder_loaded", Duration::from_secs(10), || {
                find_by_id(&uia, &list_elem, "row:long_editable.txt")
            })?;

            invoke_row(&uia, &list_elem, "long_editable.txt")?;
            wait_for("long_editable_visible", Duration::from_secs(5), || {
                (IsWindowVisible(input_hwnd).as_bool()
                    && read_text_prefix(input_hwnd).starts_with("Line 0001:"))
                .then_some(())
            })?;
            verify_editable_long_scroll_and_edit(&uia, root_hwnd, input_hwnd, &long_file)?;

            wait_for("back_to_list", Duration::from_secs(5), || {
                IsWindowVisible(list_hwnd).as_bool().then_some(())
            })?;
            invoke_row(&uia, &list_elem, "oversized_readonly.txt")?;
            wait_for("readonly_visible", Duration::from_secs(5), || {
                IsWindowVisible(input_hwnd).as_bool().then_some(())
            })?;
            verify_readonly_large_scroll_and_pager(&uia, root_hwnd, input_hwnd)?;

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
