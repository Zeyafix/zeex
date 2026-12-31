use std::fs;
use std::path::Path;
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
use zeex_core::{INTERNAL_TEMP_DIR_NAME, SessionAction};

use super::operations::{CONFLICT_OVERWRITE, UNDO_BTN};
use super::run_for_test;
use super::transfer::TRANSFER_PROGRESS_BAR;
use super::uia_test::UIA_TEST_LOCK;
use crate::connection::Input;
use crate::tests::{approve_next_manual_pairing, fixture};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

const RESERVED_TEMP_FILES: &[&str] = &["staging-coord.lock", "trash.lock"];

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
        step_ms = (step_ms * 2).min(20);
    }
    Err(format!("timed out waiting for: {label}").into())
}

fn control_name(uia: &IUIAutomation, hwnd: HWND) -> Option<String> {
    unsafe {
        Some(
            uia.ElementFromHandle(hwnd)
                .ok()?
                .CurrentName()
                .ok()?
                .display()
                .to_string(),
        )
    }
}

fn invoke_btn(uia: &IUIAutomation, root: HWND, id: usize) -> TestResult {
    let hwnd = wait_for("button_visible", Duration::from_secs(20), || unsafe {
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

fn send_action(
    uia_actions: &std::sync::Mutex<Option<tokio::sync::mpsc::Sender<Input>>>,
    input: Input,
) -> TestResult {
    if let Ok(guard) = uia_actions.lock()
        && let Some(sender) = guard.as_ref()
    {
        sender.try_send(input)?;
        return Ok(());
    }
    Err("missing UIA action channel".into())
}

fn assert_no_staging_leftovers(storage: &Path) -> TestResult {
    let temp_dir = storage.join(INTERNAL_TEMP_DIR_NAME);
    if !temp_dir.exists() {
        return Ok(());
    }
    let leftovers: Vec<String> = fs::read_dir(&temp_dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !RESERVED_TEMP_FILES.contains(&name.as_str()))
        .collect();
    assert!(
        leftovers.is_empty(),
        "unexpected staging leftovers in {temp_dir:?}: {leftovers:?}"
    );
    Ok(())
}

fn populate_transfer_fixture(storage: &Path) -> TestResult {
    fs::create_dir_all(storage.join("src/02_payload"))?;
    fs::create_dir_all(storage.join("dst"))?;
    fs::write(storage.join("src/00_first.txt"), b"first-item-body")?;
    fs::write(storage.join("src/01_conflict.txt"), b"replacement-body")?;
    fs::write(storage.join("src/done.txt"), b"completed-payload")?;
    let payload_chunk = vec![b'z'; 2 * 1024 * 1024];
    for idx in 0..48_u32 {
        fs::write(
            storage.join(format!("src/02_payload/f-{idx:04}.bin")),
            &payload_chunk,
        )?;
    }
    fs::write(storage.join("dst/01_conflict.txt"), b"original-keep-me")?;
    Ok(())
}

fn verify_transfer_progress_cancel_and_completion(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    list: &IUIAutomationElement,
    actions: &std::sync::Mutex<Option<tokio::sync::mpsc::Sender<Input>>>,
    storage: &Path,
) -> TestResult {
    unsafe {
        let bar_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(TRANSFER_PROGRESS_BAR)?)?;
        let cancel_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(UNDO_BTN)?)?;

        send_action(
            actions,
            Input::Action(SessionAction::NavigateTo { path: "src".into() }),
        )?;
        wait_for("src_loaded", Duration::from_secs(10), || {
            find_by_id(uia, list, "row:src/00_first.txt")
        })?;
        send_action(
            actions,
            Input::Action(SessionAction::SelectMany {
                paths: vec![
                    "src/00_first.txt".into(),
                    "src/01_conflict.txt".into(),
                    "src/02_payload".into(),
                ],
            }),
        )?;
        send_action(actions, Input::Action(SessionAction::CopySelected))?;
        send_action(
            actions,
            Input::Action(SessionAction::NavigateTo { path: "dst".into() }),
        )?;
        wait_for("dst_loaded", Duration::from_secs(10), || {
            find_by_id(uia, list, "row:dst/01_conflict.txt")
        })?;

        send_action(actions, Input::Paste)?;
        invoke_btn(uia, root_hwnd, CONFLICT_OVERWRITE)?;

        let bar_name = wait_for("transfer_bar_visible", Duration::from_secs(10), || {
            if !IsWindowVisible(bar_hwnd).as_bool() || !IsWindowVisible(cancel_hwnd).as_bool() {
                return None;
            }
            let btn_name = control_name(uia, cancel_hwnd)?;
            if !btn_name.contains("Cancel") {
                return None;
            }
            control_name(uia, bar_hwnd)
        })?;
        assert!(
            bar_name.contains("Copying")
                || bar_name.contains("Preparing")
                || bar_name.contains("Transfer"),
            "unexpected transfer bar accessible name: {bar_name}"
        );

        invoke_btn(uia, root_hwnd, UNDO_BTN)?;
        wait_for("transfer_bar_hidden", Duration::from_secs(20), || {
            (!IsWindowVisible(bar_hwnd).as_bool()).then_some(())
        })?;

        assert!(!storage.join("dst/00_first.txt").exists());
        assert!(!storage.join("dst/02_payload").exists());
        assert_eq!(
            fs::read(storage.join("dst/01_conflict.txt"))?,
            b"original-keep-me"
        );
        assert_no_staging_leftovers(storage)?;

        send_action(
            actions,
            Input::Action(SessionAction::NavigateTo { path: "src".into() }),
        )?;
        wait_for("src_reloaded", Duration::from_secs(10), || {
            find_by_id(uia, list, "row:src/done.txt")
        })?;
        send_action(
            actions,
            Input::Action(SessionAction::SelectMany {
                paths: vec!["src/done.txt".into()],
            }),
        )?;
        send_action(actions, Input::Action(SessionAction::CopySelected))?;
        send_action(
            actions,
            Input::Action(SessionAction::NavigateTo { path: "dst".into() }),
        )?;
        wait_for("dst_reloaded", Duration::from_secs(10), || {
            find_by_id(uia, list, "row:dst/01_conflict.txt")
        })?;
        send_action(actions, Input::Paste)?;

        wait_for("done_file_copied", Duration::from_secs(10), || {
            find_by_id(uia, list, "row:dst/done.txt")
        })?;
        assert!(!IsWindowVisible(bar_hwnd).as_bool());
        assert_eq!(
            fs::read(storage.join("dst/done.txt"))?,
            b"completed-payload"
        );
        assert_no_staging_leftovers(storage)?;
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_transfer_progress_bar_supports_cancel_rollback_and_completion() -> TestResult {
    let _guard = UIA_TEST_LOCK.lock().await;
    let (root_dir, server, pair) = fixture("uia-transfer-progress").await?;
    let storage = root_dir.0.join("storage");
    populate_transfer_fixture(&storage)?;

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
            wait_for("root_loaded", Duration::from_secs(10), || {
                find_by_id(&uia, &list, "row:src")
            })?;
            let res = verify_transfer_progress_cancel_and_completion(
                &uia,
                root_hwnd,
                &list,
                &handle.uia.actions,
                &storage,
            );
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
    result
}
