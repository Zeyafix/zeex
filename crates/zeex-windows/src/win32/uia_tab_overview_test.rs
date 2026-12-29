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
use super::navigation::{CLOSE, NEW, RESTORE, TABS, TILE};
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

fn seed_four_overview_tabs(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    list: &IUIAutomationElement,
) -> TestResult<HWND> {
    unsafe {
        invoke_row(uia, list, "Work")?;
        invoke_row(uia, list, "Work/Materials")?;
        wait_for("work_materials_loaded", Duration::from_secs(5), || {
            find_by_id(uia, list, "row:Work/Materials/budget.txt")
        })?;

        invoke_btn(uia, root_hwnd, TABS)?;
        invoke_btn(uia, root_hwnd, NEW)?;
        wait_for("tab2_root", Duration::from_secs(5), || {
            find_by_id(uia, list, "row:Trip")
        })?;
        invoke_row(uia, list, "Trip")?;
        invoke_row(uia, list, "Trip/Materials")?;
        invoke_row(uia, list, "Trip/Materials/notes.txt")?;
        let input_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(TEXT_INPUT)?)?;
        wait_for("notes_loaded", Duration::from_secs(5), || {
            (IsWindowVisible(input_hwnd).as_bool() && read_text(input_hwnd).contains("trip draft"))
                .then_some(())
        })?;
        let _ = SetWindowTextW(input_hwnd, &HSTRING::from("trip draft unsaved edit"));
        let dirty_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(TEXT_DIRTY)?)?;
        wait_for("notes_dirty", Duration::from_secs(5), || {
            IsWindowVisible(dirty_hwnd).as_bool().then_some(())
        })?;

        invoke_btn(uia, root_hwnd, TABS)?;
        invoke_btn(uia, root_hwnd, NEW)?;
        wait_for("tab3_root", Duration::from_secs(5), || {
            find_by_id(uia, list, "row:Photos")
        })?;
        invoke_row(uia, list, "Photos")?;
        invoke_row(uia, list, "Photos/Vacation")?;
        invoke_row(uia, list, "Photos/Vacation/sunset.png")?;
        let image_view_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(IMAGE_VIEW)?)?;
        let image_title_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(IMAGE_TITLE)?)?;
        wait_for("sunset_loaded", Duration::from_secs(5), || {
            (IsWindowVisible(image_view_hwnd).as_bool()
                && read_text(image_title_hwnd).contains("sunset.png"))
            .then_some(())
        })?;
        invoke_btn(uia, root_hwnd, IMAGE_ZOOM_IN)?;
        wait_for("sunset_zoomed", Duration::from_secs(5), || {
            read_text(image_title_hwnd).contains("150%").then_some(())
        })?;

        invoke_btn(uia, root_hwnd, TABS)?;
        invoke_btn(uia, root_hwnd, NEW)?;
        wait_for("tab4_root", Duration::from_secs(5), || {
            find_by_id(
                uia,
                list,
                "row:QuarterlyArchitectureReviewMaterials2026Edition",
            )
        })?;
        invoke_row(uia, list, "QuarterlyArchitectureReviewMaterials2026Edition")?;
        Ok(input_hwnd)
    }
}

fn verify_image_and_text_tab_returns(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    list_hwnd: HWND,
    input_hwnd: HWND,
    cancel_hwnd: HWND,
    list: &IUIAutomationElement,
) -> TestResult {
    unsafe {
        invoke_btn(uia, root_hwnd, TABS)?;
        invoke_btn(uia, root_hwnd, TILE + 2)?;
        let image_view_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(IMAGE_VIEW)?)?;
        let image_title_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(IMAGE_TITLE)?)?;
        wait_for(
            "image_tab_restored_with_zoom",
            Duration::from_secs(5),
            || {
                (IsWindowVisible(image_view_hwnd).as_bool()
                    && read_text(image_title_hwnd).contains("150%"))
                .then_some(())
            },
        )?;
        invoke_btn(uia, root_hwnd, IMAGE_BACK)?;
        wait_for(
            "returned_to_folder_from_image",
            Duration::from_secs(5),
            || IsWindowVisible(list_hwnd).as_bool().then_some(()),
        )?;

        invoke_btn(uia, root_hwnd, TABS)?;
        invoke_btn(uia, root_hwnd, TILE + 1)?;
        wait_for("back_on_dirty_text_tab", Duration::from_secs(5), || {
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

        invoke_btn(uia, root_hwnd, TABS)?;
        invoke_btn(uia, root_hwnd, TILE)?;
        wait_for(
            "switched_back_to_work_materials",
            Duration::from_secs(5),
            || find_by_id(uia, list, "row:Work/Materials/budget.txt"),
        )?;
        Ok(())
    }
}

fn open_overview_and_verify_disambiguation(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    list_hwnd: HWND,
    list: &IUIAutomationElement,
) -> TestResult {
    let input_hwnd = seed_four_overview_tabs(uia, root_hwnd, list)?;
    unsafe {
        invoke_btn(uia, root_hwnd, TABS)?;
        let tile0 = GetDlgItem(Some(root_hwnd), i32::try_from(TILE)?)?;
        let tile1 = GetDlgItem(Some(root_hwnd), i32::try_from(TILE + 1)?)?;
        let tile2 = GetDlgItem(Some(root_hwnd), i32::try_from(TILE + 2)?)?;
        let tile3 = GetDlgItem(Some(root_hwnd), i32::try_from(TILE + 3)?)?;
        let close1 = GetDlgItem(Some(root_hwnd), i32::try_from(CLOSE + 1)?)?;
        wait_for(
            "overview_disambiguates_all_four_tiles",
            Duration::from_secs(5),
            || {
                let t0 = read_text(tile0);
                let t1 = read_text(tile1);
                let t2 = read_text(tile2);
                let t3 = read_text(tile3);
                let c1 = read_text(close1);
                (IsWindowVisible(tile0).as_bool()
                    && IsWindowVisible(tile3).as_bool()
                    && t0.contains("Materials, Work")
                    && t1.contains("notes.txt")
                    && t1.contains("Unsaved")
                    && t1.contains("Materials, Trip")
                    && t2.contains("sunset.png")
                    && t2.contains("Image")
                    && t2.contains("Vacation, Photos")
                    && t3.contains("Active tab 4")
                    && t3.contains("QuarterlyArchitectureReviewMaterials2026Edition")
                    && c1.contains("Close tab 2")
                    && c1.contains("notes.txt"))
                .then_some(())
            },
        )?;

        invoke_btn(uia, root_hwnd, CLOSE + 3)?;
        let restore_btn = GetDlgItem(Some(root_hwnd), i32::try_from(RESTORE)?)?;
        wait_for(
            "restore_enabled_after_close",
            Duration::from_secs(5),
            || {
                (!IsWindowVisible(tile3).as_bool() && IsWindowVisible(restore_btn).as_bool())
                    .then_some(())
            },
        )?;
        invoke_btn(uia, root_hwnd, RESTORE)?;
        wait_for("reopened_empty_long_folder", Duration::from_secs(5), || {
            IsWindowVisible(list_hwnd).as_bool().then_some(())
        })?;

        invoke_btn(uia, root_hwnd, TABS)?;
        invoke_btn(uia, root_hwnd, CLOSE + 1)?;
        let cancel_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(TEXT_CONFIRM_CANCEL)?)?;
        wait_for(
            "unsaved_close_confirm_shown",
            Duration::from_secs(5),
            || IsWindowVisible(cancel_hwnd).as_bool().then_some(()),
        )?;
        invoke_btn(uia, root_hwnd, TEXT_CONFIRM_CANCEL)?;
        wait_for(
            "unsaved_edit_preserved_after_cancel",
            Duration::from_secs(5),
            || {
                (IsWindowVisible(input_hwnd).as_bool()
                    && !IsWindowVisible(cancel_hwnd).as_bool()
                    && read_text(input_hwnd).contains("trip draft unsaved edit"))
                .then_some(())
            },
        )?;

        verify_image_and_text_tab_returns(uia, root_hwnd, list_hwnd, input_hwnd, cancel_hwnd, list)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tab_overview_previews_disambiguate_names_preserve_unsaved_and_reopen_closed_tabs()
-> TestResult {
    let _guard = UIA_TEST_LOCK.lock().await;
    let (root_dir, server, pair) = fixture("uia-tab-overview").await?;
    let storage = root_dir.0.join("storage");
    fs::create_dir_all(storage.join("Work/Materials"))?;
    fs::create_dir_all(storage.join("Trip/Materials"))?;
    fs::create_dir_all(storage.join("Photos/Vacation"))?;
    fs::create_dir_all(storage.join("QuarterlyArchitectureReviewMaterials2026Edition"))?;
    fs::write(storage.join("Work/Materials/budget.txt"), b"budget Q4\n")?;
    fs::write(storage.join("Trip/Materials/notes.txt"), b"trip draft\n")?;
    fs::write(
        storage.join("Photos/Vacation/sunset.png"),
        make_test_png(160, 100),
    )?;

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
            wait_for("initial_root_loaded", Duration::from_secs(10), || {
                find_by_id(&uia, &list, "row:Work")
            })?;
            open_overview_and_verify_disambiguation(&uia, root_hwnd, list_hwnd, &list)?;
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
