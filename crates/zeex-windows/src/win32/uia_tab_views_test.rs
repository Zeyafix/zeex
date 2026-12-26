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
        WindowsAndMessaging::{
            GetDlgItem, GetWindowTextW, IsWindowVisible, PostMessageW, SetWindowTextW, WM_CLOSE,
        },
    },
};
use windows::core::HSTRING;

use super::editors::{
    IMAGE_BACK, IMAGE_TITLE, IMAGE_VIEW, IMAGE_ZOOM_IN, TEXT_BACK, TEXT_CONFIRM_CANCEL,
    TEXT_CONFIRM_SECONDARY, TEXT_DIRTY, TEXT_INPUT,
};
use super::navigation::{CLOSE, NEW, TABS, TILE};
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
    while start.elapsed() < timeout {
        if let Some(value) = check() {
            return Ok(value);
        }
        thread::sleep(Duration::from_millis(25));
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

fn read_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    let count = usize::try_from(len).unwrap_or(0).min(buf.len());
    buf.get(..count)
        .map(String::from_utf16_lossy)
        .unwrap_or_default()
}

fn verify_dirty_close_and_return(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    list_hwnd: HWND,
    input_hwnd: HWND,
    image_view_hwnd: HWND,
) -> TestResult {
    unsafe {
        invoke_btn(uia, root_hwnd, TABS)?;
        invoke_btn(uia, root_hwnd, CLOSE)?;
        let cancel_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(TEXT_CONFIRM_CANCEL)?)?;
        wait_for("dirty_tab_close_prompt", Duration::from_secs(5), || {
            IsWindowVisible(cancel_hwnd).as_bool().then_some(())
        })?;

        invoke_btn(uia, root_hwnd, TEXT_CONFIRM_CANCEL)?;
        wait_for(
            "edit_preserved_after_cancel",
            Duration::from_secs(5),
            || {
                (IsWindowVisible(input_hwnd).as_bool()
                    && !IsWindowVisible(cancel_hwnd).as_bool()
                    && read_text(input_hwnd).contains("unsaved tab one edit"))
                .then_some(())
            },
        )?;

        invoke_btn(uia, root_hwnd, TABS)?;
        invoke_btn(uia, root_hwnd, TILE + 1)?;
        wait_for("back_on_image_tab", Duration::from_secs(5), || {
            IsWindowVisible(image_view_hwnd).as_bool().then_some(())
        })?;
        invoke_btn(uia, root_hwnd, IMAGE_BACK)?;
        wait_for(
            "returned_to_folder_from_image",
            Duration::from_secs(5),
            || IsWindowVisible(list_hwnd).as_bool().then_some(()),
        )?;

        invoke_btn(uia, root_hwnd, TABS)?;
        invoke_btn(uia, root_hwnd, TILE)?;
        wait_for("back_on_text_tab", Duration::from_secs(5), || {
            IsWindowVisible(input_hwnd).as_bool().then_some(())
        })?;
        invoke_btn(uia, root_hwnd, TEXT_BACK)?;
        wait_for("back_shows_unsaved_confirm", Duration::from_secs(5), || {
            IsWindowVisible(cancel_hwnd).as_bool().then_some(())
        })?;
        invoke_btn(uia, root_hwnd, TEXT_CONFIRM_SECONDARY)?;
        wait_for(
            "returned_to_folder_after_discard",
            Duration::from_secs(5),
            || IsWindowVisible(list_hwnd).as_bool().then_some(()),
        )?;
        Ok(())
    }
}

fn verify_switch_and_dirty_close(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    list_hwnd: HWND,
    list: &IUIAutomationElement,
) -> TestResult {
    unsafe {
        invoke_row(uia, list, "notes.txt")?;
        let input_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(TEXT_INPUT)?)?;
        let tabs_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(TABS)?)?;
        wait_for("text_editor_loaded", Duration::from_secs(5), || {
            (IsWindowVisible(input_hwnd).as_bool()
                && IsWindowVisible(tabs_hwnd).as_bool()
                && read_text(input_hwnd).contains("hello world"))
            .then_some(())
        })?;

        let _ = SetWindowTextW(input_hwnd, &HSTRING::from("unsaved tab one edit"));
        let dirty_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(TEXT_DIRTY)?)?;
        wait_for("text_dirty_shown", Duration::from_secs(5), || {
            IsWindowVisible(dirty_hwnd).as_bool().then_some(())
        })?;

        invoke_btn(uia, root_hwnd, TABS)?;
        invoke_btn(uia, root_hwnd, NEW)?;
        wait_for("tab2_folder_visible", Duration::from_secs(5), || {
            IsWindowVisible(list_hwnd).as_bool().then_some(())
        })?;

        invoke_row(uia, list, "landscape_photo.png")?;
        let image_view_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(IMAGE_VIEW)?)?;
        let image_title_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(IMAGE_TITLE)?)?;
        wait_for("image_viewer_loaded", Duration::from_secs(5), || {
            (IsWindowVisible(image_view_hwnd).as_bool()
                && IsWindowVisible(tabs_hwnd).as_bool()
                && read_text(image_title_hwnd).contains("landscape_photo.png"))
            .then_some(())
        })?;

        invoke_btn(uia, root_hwnd, IMAGE_ZOOM_IN)?;
        wait_for("image_zoomed_150", Duration::from_secs(5), || {
            read_text(image_title_hwnd).contains("150%").then_some(())
        })?;

        invoke_btn(uia, root_hwnd, TABS)?;
        let tile0 = GetDlgItem(Some(root_hwnd), i32::try_from(TILE)?)?;
        let tile1 = GetDlgItem(Some(root_hwnd), i32::try_from(TILE + 1)?)?;
        wait_for(
            "overview_shows_both_file_tabs",
            Duration::from_secs(5),
            || {
                let t0 = read_text(tile0);
                let t1 = read_text(tile1);
                (IsWindowVisible(tile0).as_bool()
                    && t0.contains("notes.txt")
                    && t0.contains("Unsaved")
                    && t1.contains("landscape_photo.png"))
                .then_some(())
            },
        )?;

        invoke_btn(uia, root_hwnd, TILE)?;
        wait_for(
            "tab1_text_restored_with_edit",
            Duration::from_secs(5),
            || {
                (IsWindowVisible(input_hwnd).as_bool()
                    && read_text(input_hwnd).contains("unsaved tab one edit"))
                .then_some(())
            },
        )?;

        invoke_btn(uia, root_hwnd, TABS)?;
        invoke_btn(uia, root_hwnd, TILE + 1)?;
        wait_for(
            "tab2_image_restored_with_zoom",
            Duration::from_secs(5),
            || {
                (IsWindowVisible(image_view_hwnd).as_bool()
                    && read_text(image_title_hwnd).contains("150%"))
                .then_some(())
            },
        )?;

        verify_dirty_close_and_return(uia, root_hwnd, list_hwnd, input_hwnd, image_view_hwnd)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn per_tab_text_and_image_views_switch_cleanly_in_win32_ui() -> TestResult {
    let _guard = UIA_TEST_LOCK.lock().await;
    let (root_dir, server, pair) = fixture("uia-tab-views").await?;
    let storage = root_dir.0.join("storage");
    fs::create_dir_all(storage.join("Design"))?;
    fs::write(storage.join("landscape_photo.png"), make_test_png(160, 100))?;
    fs::write(storage.join("notes.txt"), b"hello world\nline two\n")?;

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
                find_by_id(&uia, &list, "row:notes.txt")
            })?;
            verify_switch_and_dirty_close(&uia, root_hwnd, list_hwnd, &list)?;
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
