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
            GetDlgItem, GetWindowTextW, IsWindowVisible, PostMessageW, WM_CLOSE,
        },
    },
};

use super::editors::{
    ASSOC_BACK, ASSOC_CHANGE_BASE, ASSOC_RESET_BASE, OPEN_WITH_CANCEL, OPEN_WITH_ZEEX_ALWAYS,
    OPEN_WITH_ZEEX_ONCE, SETTINGS_ASSOCIATIONS, SETTINGS_BACK, SETTINGS_OPEN, TEXT_BACK,
    TEXT_INPUT,
};
use super::uia_test::UIA_TEST_LOCK;
use super::{STATUS_LABEL, run_for_test};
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

fn read_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    let count = usize::try_from(len).unwrap_or(0).min(buf.len());
    buf.get(..count)
        .map(String::from_utf16_lossy)
        .unwrap_or_default()
}

struct EnvGuard {
    key: &'static str,
    prev: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &std::ffi::OsStr) -> Self {
        let prev = std::env::var_os(key);
        unsafe {
            std::env::set_var(key, value);
        }
        Self { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

fn verify_chooser_save_switch_and_reset(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    list_hwnd: HWND,
    list_elem: &IUIAutomationElement,
) -> TestResult {
    let input_hwnd = unsafe { GetDlgItem(Some(root_hwnd), i32::try_from(TEXT_INPUT)?)? };
    let zeex_once = unsafe { GetDlgItem(Some(root_hwnd), i32::try_from(OPEN_WITH_ZEEX_ONCE)?)? };
    let status_hwnd = unsafe { GetDlgItem(Some(root_hwnd), i32::try_from(STATUS_LABEL)?)? };

    invoke_row(uia, list_elem, "spec.md")?;
    wait_for("chooser_shown", Duration::from_secs(5), || unsafe {
        IsWindowVisible(zeex_once).as_bool().then_some(())
    })?;
    invoke_btn(uia, root_hwnd, OPEN_WITH_ZEEX_ONCE)?;
    wait_for(
        "md_opened_in_text_editor_once",
        Duration::from_secs(5),
        || unsafe {
            (IsWindowVisible(input_hwnd).as_bool() && read_text(input_hwnd).contains("# Spec"))
                .then_some(())
        },
    )?;
    invoke_btn(uia, root_hwnd, TEXT_BACK)?;
    wait_for("back_after_just_once", Duration::from_secs(5), || unsafe {
        IsWindowVisible(list_hwnd).as_bool().then_some(())
    })?;

    invoke_row(uia, list_elem, "spec.md")?;
    wait_for(
        "chooser_shown_again_after_once",
        Duration::from_secs(5),
        || unsafe { IsWindowVisible(zeex_once).as_bool().then_some(()) },
    )?;
    invoke_btn(uia, root_hwnd, OPEN_WITH_ZEEX_ALWAYS)?;
    wait_for(
        "md_opened_after_always",
        Duration::from_secs(5),
        || unsafe { IsWindowVisible(input_hwnd).as_bool().then_some(()) },
    )?;
    invoke_btn(uia, root_hwnd, TEXT_BACK)?;
    wait_for("back_after_always", Duration::from_secs(5), || unsafe {
        IsWindowVisible(list_hwnd).as_bool().then_some(())
    })?;

    invoke_row(uia, list_elem, "spec.md")?;
    wait_for(
        "md_skips_chooser_on_remembered_default",
        Duration::from_secs(5),
        || unsafe {
            (IsWindowVisible(input_hwnd).as_bool() && !IsWindowVisible(zeex_once).as_bool())
                .then_some(())
        },
    )?;
    invoke_btn(uia, root_hwnd, TEXT_BACK)?;
    wait_for("back_before_settings", Duration::from_secs(5), || unsafe {
        IsWindowVisible(list_hwnd).as_bool().then_some(())
    })?;

    invoke_btn(uia, root_hwnd, SETTINGS_OPEN)?;
    invoke_btn(uia, root_hwnd, SETTINGS_ASSOCIATIONS)?;
    invoke_btn(uia, root_hwnd, ASSOC_CHANGE_BASE)?;
    invoke_btn(uia, root_hwnd, ASSOC_BACK)?;
    invoke_btn(uia, root_hwnd, SETTINGS_BACK)?;
    wait_for(
        "list_visible_after_settings_switch",
        Duration::from_secs(5),
        || unsafe { IsWindowVisible(list_hwnd).as_bool().then_some(()) },
    )?;

    invoke_row(uia, list_elem, "spec.md")?;
    wait_for("external_copy_notice_shown", Duration::from_secs(5), || {
        let s = read_text(status_hwnd);
        (s.contains("temporary copy") && s.contains("not automatically synced")).then_some(())
    })?;

    invoke_btn(uia, root_hwnd, SETTINGS_OPEN)?;
    invoke_btn(uia, root_hwnd, SETTINGS_ASSOCIATIONS)?;
    invoke_btn(uia, root_hwnd, ASSOC_RESET_BASE)?;
    invoke_btn(uia, root_hwnd, ASSOC_BACK)?;
    invoke_btn(uia, root_hwnd, SETTINGS_BACK)?;
    wait_for(
        "list_visible_after_reset",
        Duration::from_secs(5),
        || unsafe { IsWindowVisible(list_hwnd).as_bool().then_some(()) },
    )?;

    invoke_row(uia, list_elem, "spec.md")?;
    wait_for(
        "chooser_restored_after_reset",
        Duration::from_secs(5),
        || unsafe { IsWindowVisible(zeex_once).as_bool().then_some(()) },
    )?;
    invoke_btn(uia, root_hwnd, OPEN_WITH_CANCEL)?;
    wait_for(
        "list_visible_after_cancel",
        Duration::from_secs(5),
        || unsafe { IsWindowVisible(list_hwnd).as_bool().then_some(()) },
    )?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_uia_unknown_file_chooser_remembered_defaults_and_settings_reset() -> TestResult {
    let _guard = UIA_TEST_LOCK.lock().await;
    let (root_dir, server, pair) = fixture("uia-open-with").await?;
    let prefs_file = root_dir.0.join("prefs.txt");
    let temp_open = root_dir.0.join("temp-open");
    let _prefs_env = EnvGuard::set("ZEEX_FILE_OPEN_PREFS_PATH", prefs_file.as_os_str());
    let _temp_env = EnvGuard::set("ZEEX_TEMP_OPEN_DIR", temp_open.as_os_str());
    let _launch_env = EnvGuard::set("ZEEX_DISABLE_EXTERNAL_LAUNCH", std::ffi::OsStr::new("1"));

    let storage = root_dir.0.join("storage");
    fs::write(storage.join("spec.md"), b"# Spec\nMarkdown body.\n")?;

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
            wait_for("folder_loaded", Duration::from_secs(10), || {
                find_by_id(&uia, &list_elem, "row:spec.md")
            })?;
            verify_chooser_save_switch_and_reset(&uia, root_hwnd, list_hwnd, &list_elem)?;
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
