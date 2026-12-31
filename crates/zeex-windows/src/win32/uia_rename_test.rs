use std::fs;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    System::{
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        Variant::VARIANT,
    },
    UI::{
        Accessibility::{
            CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
            IUIAutomationSelectionItemPattern, TreeScope_Subtree, UIA_AutomationIdPropertyId,
            UIA_InvokePatternId, UIA_SelectionItemPatternId,
        },
        Controls::EM_GETSEL,
        Input::KeyboardAndMouse::VK_F2,
        WindowsAndMessaging::{
            GetDlgItem, GetWindowTextW, IsWindowVisible, PostMessageW, SendMessageW, WM_CHAR,
            WM_CLOSE, WM_KEYDOWN,
        },
    },
};
use windows::core::Interface;

use super::STATUS_LABEL;
use super::operations::{PROMPT_CANCEL, PROMPT_INPUT, PROMPT_OK};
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

fn read_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    let count = usize::try_from(len).unwrap_or(0).min(buf.len());
    buf.get(..count)
        .map(String::from_utf16_lossy)
        .unwrap_or_default()
}

fn edit_selection(hwnd: HWND) -> (u32, u32) {
    let mut start = 0_u32;
    let mut end = 0_u32;
    unsafe {
        let _ = SendMessageW(
            hwnd,
            EM_GETSEL,
            Some(WPARAM((&raw mut start) as usize)),
            Some(LPARAM((&raw mut end) as isize)),
        );
    }
    (start, end)
}

fn select_row_and_open_rename(
    uia: &IUIAutomation,
    list: &IUIAutomationElement,
    list_hwnd: HWND,
    prompt_input: HWND,
    name: &str,
) -> TestResult {
    let row_id = format!("row:{name}");
    let row = wait_for(&row_id, Duration::from_secs(5), || {
        find_by_id(uia, list, &row_id)
    })?;
    unsafe {
        let select: IUIAutomationSelectionItemPattern =
            row.GetCurrentPattern(UIA_SelectionItemPatternId)?.cast()?;
        select.Select()?;
        let _ = wait_for("row_selected", Duration::from_secs(5), || {
            select.CurrentIsSelected().ok().filter(|b| b.as_bool())
        })?;
        let _ = PostMessageW(
            Some(list_hwnd),
            WM_KEYDOWN,
            WPARAM(usize::from(VK_F2.0)),
            LPARAM(0),
        );
        wait_for("rename_prompt_visible", Duration::from_secs(5), || {
            IsWindowVisible(prompt_input).as_bool().then_some(())
        })?;
    }
    Ok(())
}

fn close_prompt_with_button(uia: &IUIAutomation, btn_hwnd: HWND, prompt_input: HWND) -> TestResult {
    unsafe {
        let btn = uia.ElementFromHandle(btn_hwnd)?;
        let invoke: IUIAutomationInvokePattern =
            btn.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        invoke.Invoke()?;
        wait_for("rename_prompt_closed", Duration::from_secs(5), || {
            (!IsWindowVisible(prompt_input).as_bool()).then_some(())
        })?;
    }
    Ok(())
}

fn selection_pattern(
    uia: &IUIAutomation,
    list: &IUIAutomationElement,
    name: &str,
) -> TestResult<IUIAutomationSelectionItemPattern> {
    let row_id = format!("row:{name}");
    let row = wait_for(&row_id, Duration::from_secs(5), || {
        find_by_id(uia, list, &row_id)
    })?;
    let pattern: IUIAutomationSelectionItemPattern =
        unsafe { row.GetCurrentPattern(UIA_SelectionItemPatternId)?.cast()? };
    Ok(pattern)
}

fn verify_rename_selections_and_typing(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    list_hwnd: HWND,
    list: &IUIAutomationElement,
) -> TestResult {
    let (prompt_input, prompt_ok, prompt_cancel, status_hwnd) = unsafe {
        (
            GetDlgItem(Some(root_hwnd), i32::try_from(PROMPT_INPUT)?)?,
            GetDlgItem(Some(root_hwnd), i32::try_from(PROMPT_OK)?)?,
            GetDlgItem(Some(root_hwnd), i32::try_from(PROMPT_CANCEL)?)?,
            GetDlgItem(Some(root_hwnd), i32::try_from(STATUS_LABEL)?)?,
        )
    };
    let expected_folder_status = wait_for("initial_folder_status", Duration::from_secs(5), || {
        let value = read_text(status_hwnd);
        value.ends_with(" items").then_some(value)
    })?;

    for (name, expected_sel) in [
        ("zelda.jpg", (0_u32, 5_u32)),
        ("archive.tar.gz", (0, 11)),
        (".gitignore", (0, 10)),
        ("README", (0, 6)),
        ("000-фото_🎉.png", (0, 11)),
        ("000-Release v0.2.0", (0, 18)),
    ] {
        select_row_and_open_rename(uia, list, list_hwnd, prompt_input, name)?;
        assert_eq!(read_text(prompt_input), name);
        assert_eq!(
            edit_selection(prompt_input),
            expected_sel,
            "unexpected EM_GETSEL for {name}"
        );
        close_prompt_with_button(uia, prompt_cancel, prompt_input)?;
        let select = selection_pattern(uia, list, name)?;
        assert!(
            unsafe { select.CurrentIsSelected()?.as_bool() },
            "cancelling rename must preserve selection for {name}"
        );
    }

    select_row_and_open_rename(uia, list, list_hwnd, prompt_input, "zelda.jpg")?;
    close_prompt_with_button(uia, prompt_ok, prompt_input)?;
    let unchanged_select = selection_pattern(uia, list, "zelda.jpg")?;
    assert!(unsafe { unchanged_select.CurrentIsSelected()?.as_bool() });

    select_row_and_open_rename(uia, list, list_hwnd, prompt_input, "zelda.jpg")?;
    for ch in "link".encode_utf16() {
        unsafe {
            let _ = SendMessageW(
                prompt_input,
                WM_CHAR,
                Some(WPARAM(usize::from(ch))),
                Some(LPARAM(0)),
            );
        }
    }
    assert_eq!(read_text(prompt_input), "link.jpg");
    close_prompt_with_button(uia, prompt_ok, prompt_input)?;
    let renamed_select = selection_pattern(uia, list, "link.jpg")?;
    unsafe {
        let _ = wait_for("renamed_row_unselected", Duration::from_secs(5), || {
            renamed_select
                .CurrentIsSelected()
                .ok()
                .filter(|b| !b.as_bool())
        })?;
        let _ = wait_for("status_exited_selection", Duration::from_secs(5), || {
            let text = read_text(status_hwnd);
            (text == expected_folder_status).then_some(text)
        })?;
        renamed_select.Select()?;
        let _ = wait_for("renamed_row_reselected", Duration::from_secs(5), || {
            renamed_select
                .CurrentIsSelected()
                .ok()
                .filter(|b| b.as_bool())
        })?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_uia_rename_selects_filename_stem_and_full_folder_name() -> TestResult {
    let _guard = UIA_TEST_LOCK.lock().await;
    let (root_dir, server, pair) = fixture("uia-rename-stem").await?;
    let storage = root_dir.0.join("storage");
    fs::write(storage.join("zelda.jpg"), b"x")?;
    fs::write(storage.join("archive.tar.gz"), b"x")?;
    fs::write(storage.join(".gitignore"), b"x")?;
    fs::write(storage.join("README"), b"x")?;
    fs::write(storage.join("000-фото_🎉.png"), b"x")?;
    fs::create_dir_all(storage.join("000-Release v0.2.0"))?;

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
                find_by_id(&uia, &list, "row:zelda.jpg")
            })?;
            let res = verify_rename_selections_and_typing(&uia, root_hwnd, list_hwnd, &list);
            CoUninitialize();
            res
        }
    }
    .await;

    unsafe {
        let _ = PostMessageW(Some(root_hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    let _ = gui_thread.join();
    server.disable().await;
    result?;
    assert!(storage.join("link.jpg").is_file());
    assert!(!storage.join("zelda.jpg").exists());
    assert!(storage.join("000-Release v0.2.0").is_dir());
    Ok(())
}
