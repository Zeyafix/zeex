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
        WindowsAndMessaging::{GetDlgItem, IsWindowVisible, PostMessageW, WM_CLOSE},
    },
};
use zeex_core::SessionAction;

use super::clipboard::{
    CLIPBOARD_BACK, CLIPBOARD_INSPECT, CLIPBOARD_PANEL_CLEAR, CLIPBOARD_REMOVE,
};
use super::editors::{
    APPEARANCE_BACK, SETTINGS_APPEARANCE, SETTINGS_BACK, SETTINGS_OPEN, SETTINGS_THEME_TOGGLE,
};
use super::run_for_test;
use super::uia_test::UIA_TEST_LOCK;
use crate::connection::Input;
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

fn verify_clipboard_panel_and_clear(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    list_hwnd: HWND,
    list: &IUIAutomationElement,
) -> TestResult {
    unsafe {
        let inspect_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(CLIPBOARD_INSPECT)?)?;
        wait_for("inspect_button_visible", Duration::from_secs(5), || {
            IsWindowVisible(inspect_hwnd).as_bool().then_some(())
        })?;

        invoke_btn(uia, root_hwnd, CLIPBOARD_INSPECT)?;
        let remove_notes = GetDlgItem(Some(root_hwnd), i32::try_from(CLIPBOARD_REMOVE + 1)?)?;
        wait_for("clipboard_panel_open", Duration::from_secs(5), || {
            let name = uia
                .ElementFromHandle(remove_notes)
                .ok()?
                .CurrentName()
                .ok()?
                .display()
                .to_string();
            (IsWindowVisible(remove_notes).as_bool() && name.contains("notes.txt")).then_some(())
        })?;

        invoke_btn(uia, root_hwnd, CLIPBOARD_REMOVE + 1)?;
        wait_for("notes_removed_from_panel", Duration::from_secs(5), || {
            let name = uia
                .ElementFromHandle(remove_notes)
                .ok()?
                .CurrentName()
                .ok()?
                .display()
                .to_string();
            name.contains("spec.md").then_some(())
        })?;

        invoke_btn(uia, root_hwnd, CLIPBOARD_BACK)?;
        wait_for("notes_cut_marker_cleared", Duration::from_secs(5), || {
            let notes_name = find_by_id(uia, list, "row:notes.txt")?
                .CurrentName()
                .ok()?
                .display()
                .to_string();
            let spec_name = find_by_id(uia, list, "row:spec.md")?
                .CurrentName()
                .ok()?
                .display()
                .to_string();
            (!notes_name.contains("cut to clipboard") && spec_name.contains("cut to clipboard"))
                .then_some(())
        })?;

        invoke_btn(uia, root_hwnd, SETTINGS_OPEN)?;
        invoke_btn(uia, root_hwnd, SETTINGS_APPEARANCE)?;
        invoke_btn(uia, root_hwnd, SETTINGS_THEME_TOGGLE)?;
        invoke_btn(uia, root_hwnd, APPEARANCE_BACK)?;
        invoke_btn(uia, root_hwnd, SETTINGS_BACK)?;
        wait_for("back_in_dark_list", Duration::from_secs(5), || {
            IsWindowVisible(list_hwnd).as_bool().then_some(())
        })?;

        invoke_btn(uia, root_hwnd, CLIPBOARD_INSPECT)?;
        invoke_btn(uia, root_hwnd, CLIPBOARD_PANEL_CLEAR)?;
        wait_for("clipboard_cleared", Duration::from_secs(5), || {
            let spec_name = find_by_id(uia, list, "row:spec.md")?
                .CurrentName()
                .ok()?
                .display()
                .to_string();
            (!spec_name.contains("cut to clipboard") && !IsWindowVisible(inspect_hwnd).as_bool())
                .then_some(())
        })?;

        invoke_btn(uia, root_hwnd, SETTINGS_OPEN)?;
        invoke_btn(uia, root_hwnd, SETTINGS_APPEARANCE)?;
        invoke_btn(uia, root_hwnd, SETTINGS_THEME_TOGGLE)?;
        invoke_btn(uia, root_hwnd, APPEARANCE_BACK)?;
        invoke_btn(uia, root_hwnd, SETTINGS_BACK)?;
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clipboard_queue_panel_and_row_markers_work_end_to_end() -> TestResult {
    let _guard = UIA_TEST_LOCK.lock().await;
    let (root_dir, server, pair) = fixture("uia-clipboard-queue").await?;
    let storage = root_dir.0.join("storage");
    fs::create_dir_all(storage.join("Archive/Sub"))?;
    fs::create_dir_all(storage.join("Design"))?;
    fs::write(storage.join("Archive/a.txt"), b"a")?;
    fs::write(storage.join("Archive/b.txt"), b"b")?;
    fs::write(storage.join("landscape_photo.png"), make_test_png(128, 86))?;
    fs::write(storage.join("notes.txt"), b"hello world\n")?;
    fs::write(storage.join("quarterly_report_2026.txt"), b"report\n")?;
    fs::write(storage.join("spec.md"), b"# spec\n")?;
    fs::write(storage.join("square_cover.png"), make_test_png(64, 64))?;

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
            wait_for("dims_loaded", Duration::from_secs(10), || {
                let name = find_by_id(&uia, &list, "row:landscape_photo.png")?
                    .CurrentName()
                    .ok()?
                    .display()
                    .to_string();
                name.contains("128 by 86").then_some(())
            })?;

            if let Ok(guard) = handle.uia.actions.lock()
                && let Some(sender) = guard.as_ref()
            {
                let _ = sender.try_send(Input::Action(SessionAction::SelectMany {
                    paths: vec!["Archive".into(), "notes.txt".into(), "spec.md".into()],
                }));
                let _ = sender.try_send(Input::Action(SessionAction::CutSelected));
                let _ = sender.try_send(Input::Action(SessionAction::ClearSelection));
            }

            wait_for("cut_marker_visible", Duration::from_secs(10), || {
                let name = find_by_id(&uia, &list, "row:notes.txt")?
                    .CurrentName()
                    .ok()?
                    .display()
                    .to_string();
                name.contains("cut to clipboard").then_some(())
            })?;

            verify_clipboard_panel_and_clear(&uia, root_hwnd, list_hwnd, &list)?;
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
