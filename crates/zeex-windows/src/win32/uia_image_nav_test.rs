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
        Input::KeyboardAndMouse::IsWindowEnabled,
        WindowsAndMessaging::{
            GetClientRect, GetDlgItem, GetWindowTextW, IsWindowVisible, PostMessageW, WM_CLOSE,
            WM_LBUTTONDOWN, WM_LBUTTONUP,
        },
    },
};

use super::editors::{
    IMAGE_BACK, IMAGE_NEXT, IMAGE_PREV, IMAGE_TITLE, IMAGE_VIEW, IMAGE_ZOOM_IN, IMAGE_ZOOM_RESET,
};
use super::run_for_test;
use super::uia_test::UIA_TEST_LOCK;
use crate::tests::{approve_next_manual_pairing, fixture, make_test_png};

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

fn read_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    let count = usize::try_from(len).unwrap_or(0).min(buf.len());
    buf.get(..count)
        .map(String::from_utf16_lossy)
        .unwrap_or_default()
}

fn click_canvas_x_fraction(view_hwnd: HWND, frac: f32) {
    unsafe {
        let mut rect = windows::Win32::Foundation::RECT::default();
        let _ = GetClientRect(view_hwnd, &raw mut rect);
        let w = (rect.right - rect.left).max(100);
        let h = (rect.bottom - rect.top).max(100);
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        let x = ((w as f32) * frac).round() as i32;
        let y = h / 2;
        let lparam = LPARAM(((y & 0xffff) << 16 | (x & 0xffff)) as isize);
        let _ = PostMessageW(Some(view_hwnd), WM_LBUTTONDOWN, WPARAM(1), lparam);
        let _ = PostMessageW(Some(view_hwnd), WM_LBUTTONUP, WPARAM(0), lparam);
    }
}

fn verify_image_edge_and_button_navigation(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    list: &IUIAutomationElement,
    storage: &std::path::Path,
) -> TestResult {
    unsafe {
        let row = wait_for("alpha_row", Duration::from_secs(5), || {
            find_by_id(uia, list, "row:alpha.png")
        })?;
        let pattern: IUIAutomationInvokePattern = row.GetCurrentPatternAs(UIA_InvokePatternId)?;
        pattern.Invoke()?;

        let view_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(IMAGE_VIEW)?)?;
        let title_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(IMAGE_TITLE)?)?;
        let prev_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(IMAGE_PREV)?)?;
        let next_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(IMAGE_NEXT)?)?;

        wait_for("alpha_loaded", Duration::from_secs(5), || {
            let t = read_text(title_hwnd);
            (IsWindowVisible(view_hwnd).as_bool()
                && t.contains("alpha.png")
                && t.contains("1 / 3")
                && !IsWindowEnabled(prev_hwnd).as_bool()
                && IsWindowEnabled(next_hwnd).as_bool())
            .then_some(())
        })?;

        click_canvas_x_fraction(view_hwnd, 0.90);
        wait_for("beta_loaded_via_right_edge", Duration::from_secs(5), || {
            let t = read_text(title_hwnd);
            (t.contains("beta.png")
                && t.contains("2 / 3")
                && IsWindowEnabled(prev_hwnd).as_bool()
                && IsWindowEnabled(next_hwnd).as_bool())
            .then_some(())
        })?;

        invoke_btn(uia, root_hwnd, IMAGE_ZOOM_IN)?;
        wait_for("beta_zoomed", Duration::from_secs(5), || {
            read_text(title_hwnd).contains("150%").then_some(())
        })?;
        click_canvas_x_fraction(view_hwnd, 0.90);
        thread::sleep(Duration::from_millis(200));
        assert!(read_text(title_hwnd).contains("beta.png"));

        invoke_btn(uia, root_hwnd, IMAGE_ZOOM_RESET)?;
        wait_for("beta_zoom_reset", Duration::from_secs(5), || {
            read_text(title_hwnd).contains("100%").then_some(())
        })?;

        invoke_btn(uia, root_hwnd, IMAGE_NEXT)?;
        wait_for("gamma_loaded_via_next_btn", Duration::from_secs(5), || {
            let t = read_text(title_hwnd);
            (t.contains("gamma.png")
                && t.contains("3 / 3")
                && IsWindowEnabled(prev_hwnd).as_bool()
                && !IsWindowEnabled(next_hwnd).as_bool())
            .then_some(())
        })?;

        click_canvas_x_fraction(view_hwnd, 0.10);
        wait_for(
            "returned_to_beta_via_left_edge",
            Duration::from_secs(5),
            || {
                let t = read_text(title_hwnd);
                (t.contains("beta.png") && t.contains("2 / 3")).then_some(())
            },
        )?;

        fs::remove_file(storage.join("alpha.png"))?;
        invoke_btn(uia, root_hwnd, IMAGE_PREV)?;
        wait_for(
            "boundary_after_deleted_prev",
            Duration::from_secs(5),
            || {
                let t = read_text(title_hwnd);
                (t.contains("beta.png")
                    && t.contains("1 / 2")
                    && !IsWindowEnabled(prev_hwnd).as_bool())
                .then_some(())
            },
        )?;

        invoke_btn(uia, root_hwnd, IMAGE_BACK)?;
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn image_edge_clicks_buttons_zoom_guard_and_deleted_sibling_work_in_win32_ui() -> TestResult {
    let _guard = UIA_TEST_LOCK.lock().await;
    let (root_dir, server, pair) = fixture("uia-image-nav").await?;
    let storage = root_dir.0.join("storage");
    fs::write(storage.join("alpha.png"), make_test_png(120, 80))?;
    fs::write(storage.join("beta.png"), make_test_png(140, 100))?;
    fs::write(storage.join("gamma.png"), make_test_png(160, 120))?;
    fs::write(storage.join("notes.txt"), b"skip me")?;

    let (ready_tx, ready_rx) = mpsc::channel();
    let gui_thread = thread::spawn(move || {
        let _ = run_for_test(Some(pair), ready_tx);
    });
    let handle = ready_rx.recv_timeout(Duration::from_secs(10))?;
    let _ = approve_next_manual_pairing(&server).await?;
    let root_hwnd = HWND(handle.root as *mut _);
    let list_hwnd = HWND(handle.list as *mut _);

    let result: TestResult = async {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let list = uia.ElementFromHandle(list_hwnd)?;
            wait_for("folder_loaded", Duration::from_secs(10), || {
                find_by_id(&uia, &list, "row:alpha.png")
            })?;
            verify_image_edge_and_button_navigation(&uia, root_hwnd, &list, &storage)?;
            CoUninitialize();
            Ok(())
        }
    }
    .await;

    unsafe {
        let _ = PostMessageW(Some(root_hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    let _ = gui_thread.join();
    server.disable().await;
    result
}
