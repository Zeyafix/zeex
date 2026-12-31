use std::fs;
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::{
    Foundation::{HWND, LPARAM, RECT, WPARAM},
    Graphics::Gdi::{
        CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC, DeleteObject,
        FillRect, GetDC, GetPixel, HBRUSH, ReleaseDC, SelectObject,
    },
    System::{
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        Ole::{SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound},
        Variant::{VARIANT, VT_BSTR},
    },
    UI::{
        Accessibility::{
            CUIAutomation, IRawElementProviderFragmentRoot, IRawElementProviderSimple,
            IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
            IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, ToggleState_Off,
            ToggleState_On, TreeScope_Subtree, UIA_AutomationIdPropertyId,
            UIA_CheckBoxControlTypeId, UIA_HasKeyboardFocusPropertyId, UIA_InvokePatternId,
            UIA_ListControlTypeId, UIA_ListItemControlTypeId, UIA_SelectionItemPatternId,
            UIA_TogglePatternId,
        },
        Input::KeyboardAndMouse::{
            VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F2, VK_HOME, VK_LEFT, VK_RIGHT,
            VK_SPACE,
        },
        WindowsAndMessaging::{
            GCLP_HBRBACKGROUND, GetClassLongPtrW, GetClientRect, GetDlgItem, IsIconic,
            IsWindowVisible, PostMessageW, SW_MINIMIZE, SW_RESTORE, SendMessageW, ShowWindow,
            WM_CLOSE, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_ERASEBKGND,
            WM_KEYDOWN, WM_PRINTCLIENT,
        },
    },
};
use windows::core::{BOOL, Interface};
use zeex_core::{CoreCommand, SessionAction, SessionId};
use zeex_server::server::PcAccessServer;
use zeex_ui::Palette;

use super::editors::{
    APPEARANCE_BACK, IMAGE_BACK, IMAGE_ROTATE_LEFT, IMAGE_ROTATE_RIGHT, IMAGE_TITLE, IMAGE_VIEW,
    PC_ACCESS_BACK, SETTINGS_APPEARANCE, SETTINGS_ASSOCIATIONS, SETTINGS_BACK, SETTINGS_DISCONNECT,
    SETTINGS_OPEN, SETTINGS_POLICY_NOTE, SETTINGS_POLICY_SUMMARY, SETTINGS_THEME_TOGGLE,
    SETTINGS_THUMB_CACHE, SETTINGS_UPDATES, TEXT_BACK, TEXT_CONFIRM_CANCEL, TEXT_CONFIRM_PRIMARY,
    TEXT_DIRTY, TEXT_ERROR_BACK, TEXT_ERROR_LABEL, TEXT_INPUT, TEXT_NEXT_WINDOW, TEXT_REDO,
    TEXT_SAVE, TEXT_UNDO, TEXT_WINDOW_LABEL, THUMB_CACHE_BACK, THUMB_CACHE_TOGGLE,
};
use super::operations::{
    CONFLICT_CANCEL, CONFLICT_OVERWRITE, PROMPT_INPUT, PROMPT_OK, TRASH_BACK, TRASH_OPEN,
    TRASH_RESTORE, UNDO_BTN,
};
use super::pairing::{ADDRESS_INPUT, PAIR, PAIR_QR, QR_VIEW, SAS_VIEW, TRANSPORT_LABEL};
use super::theme::bgr;
use super::toolbar::{TOOLBAR_DANGER, TOOLBAR_PRIMARY};
use super::uia::UiaBridge;
use super::{EXIT, PC_STATUS, STATUS_LABEL, run_for_test, text};
use crate::connection::Input;
use crate::tests::{
    approve_next_manual_pairing, fixture, fixture_large, make_test_png, wait_pending_manual_pairing,
};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) static UIA_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn read_runtime_id(element: &IUIAutomationElement) -> TestResult<Vec<i32>> {
    unsafe {
        let array = element.GetRuntimeId()?;
        let lower = SafeArrayGetLBound(array, 1)?;
        let upper = SafeArrayGetUBound(array, 1)?;
        let mut out = Vec::new();
        for idx in lower..=upper {
            let mut val = 0_i32;
            SafeArrayGetElement(array, &raw const idx, (&raw mut val).cast())?;
            out.push(val);
        }
        Ok(out)
    }
}

fn find_by_automation_id(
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

fn variant_string(value: &VARIANT) -> Option<String> {
    unsafe {
        if value.Anonymous.Anonymous.vt == VT_BSTR {
            Some(
                value
                    .Anonymous
                    .Anonymous
                    .Anonymous
                    .bstrVal
                    .display()
                    .to_string(),
            )
        } else {
            None
        }
    }
}

fn focused_automation_id(bridge: &UiaBridge) -> Option<String> {
    unsafe {
        let root: IRawElementProviderFragmentRoot = bridge.root_provider().cast().ok()?;
        let focused: IRawElementProviderSimple = root.GetFocus().ok()?.cast().ok()?;
        let has_focus = focused
            .GetPropertyValue(UIA_HasKeyboardFocusPropertyId)
            .ok()?;
        if !bool::try_from(&has_focus).unwrap_or(false) {
            return None;
        }
        let id = focused.GetPropertyValue(UIA_AutomationIdPropertyId).ok()?;
        variant_string(&id)
    }
}

fn wait_until<T>(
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
    Err(format!("timed out waiting for UIA condition: {label}").into())
}

fn send_key(hwnd: HWND, key: u16) {
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(usize::from(key)), LPARAM(0));
    }
}

fn verify_tab_controls(uia: &IUIAutomation, root: HWND, list: &IUIAutomationElement) -> TestResult {
    use super::navigation::{CLOSE, CRUMB, NEW, RESTORE, TABS, TILE};
    let invoke = |id: usize, label: &str| -> TestResult {
        let button = wait_until(label, Duration::from_secs(5), || unsafe {
            let hwnd = GetDlgItem(Some(root), i32::try_from(id).ok()?).ok()?;
            if !IsWindowVisible(hwnd).as_bool() {
                return None;
            }
            let control = uia.ElementFromHandle(hwnd).ok()?;
            (control.CurrentName().ok()? == label).then_some(control)
        })?;
        unsafe {
            let pattern: IUIAutomationInvokePattern =
                button.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
            pattern.Invoke()?;
        }
        Ok(())
    };
    invoke(TABS, "Tabs (1)")?;
    invoke(NEW, "New tab")?;
    invoke(TABS, "Tabs (2)")?;
    invoke(TILE, "Tab 1, Documents, Internal storage")?;
    wait_until("switch to Documents", Duration::from_secs(5), || {
        find_by_automation_id(uia, list, "row:Documents/inside.txt")
    })?;
    invoke(CRUMB, "Internal storage")?;
    wait_until("breadcrumb to root", Duration::from_secs(5), || {
        find_by_automation_id(uia, list, "row:Documents")
    })?;
    invoke(TABS, "Tabs (2)")?;
    invoke(CLOSE + 1, "Close tab 2, Internal storage")?;
    invoke(RESTORE, "Reopen tab")?;
    invoke(TABS, "Tabs (2)")?;
    invoke(TILE + 1, "Active tab 2, Internal storage")?;
    Ok(())
}

fn verify_uia_toggle_roundtrip(uia: &IUIAutomation, list: &IUIAutomationElement) -> TestResult {
    let file_row = wait_until("file_row", Duration::from_secs(5), || {
        find_by_automation_id(uia, list, "row:Заявка-000.txt")
    })?;
    let file_toggle = wait_until("file_toggle", Duration::from_secs(5), || {
        find_by_automation_id(uia, list, "toggle:Заявка-000.txt")
    })?;
    let file_row_name = unsafe { file_row.CurrentName()? }.display().to_string();
    assert!(
        file_row_name.starts_with("File, Заявка-000.txt, ") && file_row_name.contains(" B"),
        "expected file row accessible name with size metadata, got: {file_row_name}"
    );
    assert_eq!(
        unsafe { file_toggle.CurrentName()? }.display().to_string(),
        "Select Заявка-000.txt"
    );
    assert_ne!(read_runtime_id(&file_row)?, read_runtime_id(&file_toggle)?);

    let toggle_pattern: IUIAutomationTogglePattern =
        unsafe { file_toggle.GetCurrentPattern(UIA_TogglePatternId)? }.cast()?;
    let select_pattern: IUIAutomationSelectionItemPattern =
        unsafe { file_row.GetCurrentPattern(UIA_SelectionItemPatternId)? }.cast()?;
    assert_eq!(
        unsafe { toggle_pattern.CurrentToggleState()? },
        ToggleState_Off
    );
    assert!(!unsafe { select_pattern.CurrentIsSelected()? }.as_bool());

    unsafe { toggle_pattern.Toggle()? };
    wait_until("toggle_on", Duration::from_secs(5), || {
        let toggle_on = unsafe { toggle_pattern.CurrentToggleState() }.ok() == Some(ToggleState_On);
        let row_sel = unsafe { select_pattern.CurrentIsSelected() }.is_ok_and(BOOL::as_bool);
        (toggle_on && row_sel).then_some(())
    })?;

    unsafe { toggle_pattern.Toggle()? };
    wait_until("toggle_off", Duration::from_secs(5), || {
        let toggle_off =
            unsafe { toggle_pattern.CurrentToggleState() }.ok() == Some(ToggleState_Off);
        let row_unsel =
            unsafe { select_pattern.CurrentIsSelected() }.is_ok_and(|value| !value.as_bool());
        (toggle_off && row_unsel).then_some(())
    })?;
    Ok(())
}

async fn verify_selection_and_focus_recovery(
    uia: &IUIAutomation,
    list: &IUIAutomationElement,
    bridge: &UiaBridge,
    list_hwnd: HWND,
    storage_dir: &Path,
    server: &PcAccessServer,
) -> TestResult {
    verify_uia_toggle_roundtrip(uia, list)?;

    let second_toggle = wait_until("second_toggle", Duration::from_secs(5), || {
        find_by_automation_id(uia, list, "toggle:Заявка-001.txt")
    })?;
    let second_toggle_rid = read_runtime_id(&second_toggle)?;
    let second_pattern: IUIAutomationTogglePattern =
        unsafe { second_toggle.GetCurrentPattern(UIA_TogglePatternId)? }.cast()?;

    send_key(list_hwnd, VK_DOWN.0);
    wait_until("focus_second_toggle", Duration::from_secs(5), || {
        (focused_automation_id(bridge).as_deref() == Some("toggle:Заявка-001.txt")).then_some(())
    })?;
    send_key(list_hwnd, VK_LEFT.0);
    wait_until("focus_second_row", Duration::from_secs(5), || {
        (focused_automation_id(bridge).as_deref() == Some("row:Заявка-001.txt")).then_some(())
    })?;
    send_key(list_hwnd, VK_RIGHT.0);
    wait_until("focus_second_toggle_again", Duration::from_secs(5), || {
        (focused_automation_id(bridge).as_deref() == Some("toggle:Заявка-001.txt")).then_some(())
    })?;

    send_key(list_hwnd, VK_SPACE.0);
    wait_until("space_toggle_on", Duration::from_secs(5), || {
        (unsafe { second_pattern.CurrentToggleState() }.ok() == Some(ToggleState_On)).then_some(())
    })?;
    send_key(list_hwnd, VK_SPACE.0);
    wait_until("space_toggle_off", Duration::from_secs(5), || {
        (unsafe { second_pattern.CurrentToggleState() }.ok() == Some(ToggleState_Off)).then_some(())
    })?;

    if let Ok(guard) = bridge.actions.lock()
        && let Some(sender) = guard.as_ref()
    {
        let _ = sender.try_send(Input::Action(SessionAction::NavigateTo {
            path: "missing-folder".into(),
        }));
    }
    thread::sleep(Duration::from_millis(120));
    assert_eq!(
        focused_automation_id(bridge).as_deref(),
        Some("toggle:Заявка-001.txt")
    );

    fs::write(storage_dir.join("000-inserted.txt"), b"x")?;
    server
        .execute_phone_command(CoreCommand::CreateFile {
            session_id: SessionId::new("phone")?,
            path: "001-live.txt".into(),
        })
        .await?;
    let shifted_toggle = wait_until("focus_after_live_insert", Duration::from_secs(5), || {
        let _ = find_by_automation_id(uia, list, "row:001-live.txt")?;
        let node = find_by_automation_id(uia, list, "toggle:Заявка-001.txt")?;
        (focused_automation_id(bridge).as_deref() == Some("toggle:Заявка-001.txt")).then_some(node)
    })?;
    assert_eq!(read_runtime_id(&shifted_toggle)?, second_toggle_rid);

    send_key(list_hwnd, VK_END.0);
    wait_until("focus_end_after_scroll", Duration::from_secs(5), || {
        let _ = find_by_automation_id(uia, list, "toggle:Заявка-299.txt")?;
        (focused_automation_id(bridge).as_deref() == Some("toggle:Заявка-299.txt")).then_some(())
    })?;

    send_key(list_hwnd, VK_HOME.0);
    wait_until("focus_home_row", Duration::from_secs(5), || {
        (focused_automation_id(bridge).as_deref() == Some("row:Documents")).then_some(())
    })?;
    Ok(())
}

fn verify_pc_status_toolbar_and_backspace(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    list_hwnd: HWND,
    list: &IUIAutomationElement,
) -> TestResult {
    unsafe {
        let pc_status_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(PC_STATUS)?)?;
        wait_until("pc_status_visible", Duration::from_secs(5), || {
            IsWindowVisible(pc_status_hwnd).as_bool().then_some(())
        })?;
        let pc_name = uia
            .ElementFromHandle(pc_status_hwnd)?
            .CurrentName()?
            .display()
            .to_string();
        assert!(pc_name.contains("PC access: HTTPS"));
        invoke_dialog_button(uia, root_hwnd, PC_STATUS)?;
        let settings_summary =
            GetDlgItem(Some(root_hwnd), i32::try_from(SETTINGS_POLICY_SUMMARY)?)?;
        wait_until("pc_status_opened_settings", Duration::from_secs(5), || {
            IsWindowVisible(settings_summary).as_bool().then_some(())
        })?;
        invoke_dialog_button(uia, root_hwnd, PC_ACCESS_BACK)?;
        wait_until("returned_from_pc_settings", Duration::from_secs(5), || {
            IsWindowVisible(list_hwnd).as_bool().then_some(())
        })?;

        let primary_0 = GetDlgItem(Some(root_hwnd), i32::try_from(TOOLBAR_PRIMARY)?)?;
        wait_until("normal_toolbar_visible", Duration::from_secs(5), || {
            IsWindowVisible(primary_0).as_bool().then_some(())
        })?;
        assert_eq!(
            uia.ElementFromHandle(primary_0)?
                .CurrentName()?
                .display()
                .to_string(),
            "Create file"
        );

        let inside_toggle = wait_until("inside_toggle", Duration::from_secs(5), || {
            find_by_automation_id(uia, list, "toggle:Documents/inside.txt")
        })?;
        let inside_toggle_pat: IUIAutomationTogglePattern = inside_toggle
            .GetCurrentPattern(UIA_TogglePatternId)?
            .cast()?;
        inside_toggle_pat.Toggle()?;
        let danger_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(TOOLBAR_DANGER)?)?;
        wait_until("selection_toolbar_danger", Duration::from_secs(5), || {
            IsWindowVisible(danger_hwnd).as_bool().then_some(())
        })?;
        assert_eq!(
            uia.ElementFromHandle(danger_hwnd)?
                .CurrentName()?
                .display()
                .to_string(),
            "Delete"
        );

        send_key(list_hwnd, VK_ESCAPE.0);
        wait_until("escape_clears_selection", Duration::from_secs(5), || {
            (!IsWindowVisible(danger_hwnd).as_bool()).then_some(())
        })?;
        assert!(find_by_automation_id(uia, list, "row:Documents/inside.txt").is_some());

        inside_toggle_pat.Toggle()?;
        wait_until("reselected_before_back", Duration::from_secs(5), || {
            IsWindowVisible(danger_hwnd).as_bool().then_some(())
        })?;
        send_key(list_hwnd, VK_BACK.0);
        wait_until("backspace_navigates_up", Duration::from_secs(5), || {
            find_by_automation_id(uia, list, "row:Documents")
        })?;
        wait_until("backspace_exits_selection", Duration::from_secs(5), || {
            (!IsWindowVisible(danger_hwnd).as_bool()).then_some(())
        })?;
        let docs_again = wait_until("docs_again", Duration::from_secs(5), || {
            find_by_automation_id(uia, list, "row:Documents")
        })?;
        let invoke_docs_again: IUIAutomationInvokePattern =
            docs_again.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        invoke_docs_again.Invoke()?;
        wait_until("reopened_docs", Duration::from_secs(5), || {
            find_by_automation_id(uia, list, "row:Documents/inside.txt")
        })?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_uia_exercises_open_reversible_selection_and_focus_recovery() -> TestResult {
    let _guard = UIA_TEST_LOCK.lock().await;
    let (root_dir, server, pair) = fixture_large("uia").await?;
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
            assert_eq!(list.CurrentControlType()?, UIA_ListControlTypeId);
            assert_eq!(
                list.CurrentAutomationId()?.display().to_string(),
                "folder-list"
            );

            let docs_row = wait_until("docs_row", Duration::from_secs(10), || {
                find_by_automation_id(&uia, &list, "row:Documents")
            })?;
            let docs_toggle = wait_until("docs_toggle", Duration::from_secs(5), || {
                find_by_automation_id(&uia, &list, "toggle:Documents")
            })?;
            assert_eq!(docs_row.CurrentControlType()?, UIA_ListItemControlTypeId);
            assert_eq!(
                docs_row.CurrentName()?.display().to_string(),
                "Folder, Documents"
            );
            assert_eq!(docs_toggle.CurrentControlType()?, UIA_CheckBoxControlTypeId);
            assert_eq!(
                docs_toggle.CurrentName()?.display().to_string(),
                "Select Documents"
            );

            let row_rect = docs_row.CurrentBoundingRectangle()?;
            let toggle_rect = docs_toggle.CurrentBoundingRectangle()?;
            assert!(row_rect.right - row_rect.left > 0 && row_rect.bottom - row_rect.top >= 48);
            assert!(
                toggle_rect.right - toggle_rect.left >= 48
                    && toggle_rect.bottom - toggle_rect.top >= 48
            );
            assert!(row_rect.right <= toggle_rect.left + 1);

            let root_fragment: IRawElementProviderFragmentRoot =
                handle.uia.root_provider().cast()?;
            let hit_toggle: IRawElementProviderSimple = root_fragment
                .ElementProviderFromPoint(
                    f64::from(toggle_rect.left + 10),
                    f64::from(toggle_rect.top + 10),
                )?
                .cast()?;
            let hit_id = hit_toggle.GetPropertyValue(UIA_AutomationIdPropertyId)?;
            assert_eq!(variant_string(&hit_id).as_deref(), Some("toggle:Documents"));

            verify_selection_and_focus_recovery(
                &uia,
                &list,
                &handle.uia,
                list_hwnd,
                &root_dir.0.join("storage"),
                &server,
            )
            .await?;

            let invoke_docs: IUIAutomationInvokePattern =
                docs_row.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
            invoke_docs.Invoke()?;
            wait_until("docs_opened", Duration::from_secs(5), || {
                find_by_automation_id(&uia, &list, "row:Documents")
                    .is_none()
                    .then_some(())
            })?;

            server
                .execute_phone_command(CoreCommand::CreateFile {
                    session_id: SessionId::new("phone")?,
                    path: "Documents/inside.txt".into(),
                })
                .await?;
            let inside = wait_until("inside_file", Duration::from_secs(5), || {
                find_by_automation_id(&uia, &list, "row:Documents/inside.txt")
            })?;
            let inside_name = inside.CurrentName()?.display().to_string();
            assert!(
                inside_name.starts_with("File, inside.txt, 0 B"),
                "unexpected file accessibility name: {inside_name}"
            );

            verify_pc_status_toolbar_and_backspace(&uia, root_hwnd, list_hwnd, &list)?;
            verify_tab_controls(&uia, root_hwnd, &list)?;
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

fn verify_empty_and_invalid_address_validation(
    uia: &IUIAutomation,
    address_hwnd: HWND,
    pair_hwnd: HWND,
    pair_qr_hwnd: HWND,
    qr_hwnd: HWND,
    status_hwnd: HWND,
) -> TestResult {
    unsafe {
        let show_qr = uia.ElementFromHandle(pair_qr_hwnd)?;
        let invoke_qr: IUIAutomationInvokePattern =
            show_qr.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        invoke_qr.Invoke()?;

        let pair_elem = uia.ElementFromHandle(pair_hwnd)?;
        assert_eq!(
            pair_elem.CurrentName()?.display().to_string(),
            "Request pairing"
        );
        assert_eq!(show_qr.CurrentName()?.display().to_string(), "Show QR code");
        assert!(!IsWindowVisible(qr_hwnd).as_bool());
        assert!(IsWindowVisible(address_hwnd).as_bool());
        let status = uia
            .ElementFromHandle(status_hwnd)?
            .CurrentName()?
            .display()
            .to_string();
        assert!(status.contains("https://"));

        text(address_hwnd, "192.168.1.42:8443");
        let invoke_pair: IUIAutomationInvokePattern =
            pair_elem.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        invoke_pair.Invoke()?;
        assert_eq!(
            pair_elem.CurrentName()?.display().to_string(),
            "Request pairing"
        );
        assert!(!IsWindowVisible(qr_hwnd).as_bool());
        let invalid_status = uia
            .ElementFromHandle(status_hwnd)?
            .CurrentName()?
            .display()
            .to_string();
        assert!(invalid_status.contains("https://"));
    }
    Ok(())
}

fn verify_qr_show_and_cancel(
    uia: &IUIAutomation,
    pair_hwnd: HWND,
    pair_qr_hwnd: HWND,
    qr_hwnd: HWND,
) -> TestResult {
    unsafe {
        let show_qr = uia.ElementFromHandle(pair_qr_hwnd)?;
        let invoke_qr: IUIAutomationInvokePattern =
            show_qr.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        invoke_qr.Invoke()?;
        wait_until("qr_visible", Duration::from_secs(5), || {
            IsWindowVisible(qr_hwnd).as_bool().then_some(())
        })?;
        let qr_control = uia.ElementFromHandle(qr_hwnd)?;
        assert!(
            qr_control
                .CurrentName()?
                .display()
                .to_string()
                .contains("QR pairing")
        );

        let cancel_btn = uia.ElementFromHandle(pair_hwnd)?;
        let invoke_cancel: IUIAutomationInvokePattern =
            cancel_btn.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        invoke_cancel.Invoke()?;
        wait_until("qr_hidden", Duration::from_secs(5), || {
            (!IsWindowVisible(qr_hwnd).as_bool()).then_some(())
        })?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_uia_pairing_validates_synchronously_shows_qr_and_sas_and_connects() -> TestResult {
    let _guard = UIA_TEST_LOCK.lock().await;
    let (_root_dir, server, pair) = fixture("uia-pair").await?;
    let (ready_tx, ready_rx) = mpsc::channel();
    let gui_thread = thread::spawn(move || {
        let _ = run_for_test(None, ready_tx);
    });
    let handle = ready_rx.recv_timeout(Duration::from_secs(10))?;
    let root_hwnd = HWND(handle.root as *mut _);
    let list_hwnd = HWND(handle.list as *mut _);

    let result: TestResult = async {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let address_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(ADDRESS_INPUT)?)?;
            let transport_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(TRANSPORT_LABEL)?)?;
            let qr_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(QR_VIEW)?)?;
            let sas_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(SAS_VIEW)?)?;
            let status_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(STATUS_LABEL)?)?;
            let pair_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(PAIR)?)?;
            let pair_qr_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(PAIR_QR)?)?;

            verify_empty_and_invalid_address_validation(
                &uia,
                address_hwnd,
                pair_hwnd,
                pair_qr_hwnd,
                qr_hwnd,
                status_hwnd,
            )?;

            text(address_hwnd, "http://127.0.0.1:8080");
            wait_until("http_transport", Duration::from_secs(5), || {
                let control = uia.ElementFromHandle(transport_hwnd).ok()?;
                control
                    .CurrentName()
                    .ok()?
                    .display()
                    .to_string()
                    .contains("Trusted HTTP")
                    .then_some(())
            })?;

            text(address_hwnd, &pair.url);
            wait_until("https_transport", Duration::from_secs(5), || {
                let control = uia.ElementFromHandle(transport_hwnd).ok()?;
                control
                    .CurrentName()
                    .ok()?
                    .display()
                    .to_string()
                    .contains("HTTPS")
                    .then_some(())
            })?;

            verify_qr_show_and_cancel(&uia, pair_hwnd, pair_qr_hwnd, qr_hwnd)?;

            invoke_dialog_button(&uia, root_hwnd, PAIR)?;
            wait_until("sas_visible", Duration::from_secs(5), || {
                IsWindowVisible(sas_hwnd).as_bool().then_some(())
            })?;
            let phone_pending = wait_pending_manual_pairing(&server).await?;
            let expected_code = phone_pending
                .verification_code
                .as_deref()
                .ok_or("missing expected sas code")?;
            let sas_name = uia
                .ElementFromHandle(sas_hwnd)?
                .CurrentName()?
                .display()
                .to_string();
            assert!(sas_name.contains(expected_code));

            let _ = approve_next_manual_pairing(&server).await?;
            let list = uia.ElementFromHandle(list_hwnd)?;
            wait_until("connected_folder", Duration::from_secs(10), || {
                find_by_automation_id(&uia, &list, "row:Documents")
            })?;

            invoke_dialog_button(&uia, root_hwnd, EXIT)?;
            wait_until("returned_to_pairing", Duration::from_secs(5), || {
                IsWindowVisible(address_hwnd).as_bool().then_some(())
            })?;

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

fn verify_uia_trash_restore(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    list: &IUIAutomationElement,
) -> TestResult {
    unsafe {
        let trash_open = GetDlgItem(Some(root_hwnd), i32::try_from(TRASH_OPEN)?)?;
        let trash_btn = uia.ElementFromHandle(trash_open)?;
        let invoke_trash: IUIAutomationInvokePattern =
            trash_btn.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        invoke_trash.Invoke()?;

        let restore_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(TRASH_RESTORE)?)?;
        wait_until("trash_item_visible", Duration::from_secs(5), || {
            IsWindowVisible(restore_hwnd).as_bool().then_some(())
        })?;
        let restore_btn = uia.ElementFromHandle(restore_hwnd)?;
        assert!(
            restore_btn
                .CurrentName()?
                .display()
                .to_string()
                .contains("000-renamed.txt")
        );
        let invoke_restore: IUIAutomationInvokePattern =
            restore_btn.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        invoke_restore.Invoke()?;
        wait_until("trash_empty_after_restore", Duration::from_secs(5), || {
            (!IsWindowVisible(restore_hwnd).as_bool()).then_some(())
        })?;

        let back_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(TRASH_BACK)?)?;
        let back_btn = uia.ElementFromHandle(back_hwnd)?;
        let invoke_back: IUIAutomationInvokePattern =
            back_btn.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        invoke_back.Invoke()?;

        wait_until("restored_back_in_list", Duration::from_secs(5), || {
            find_by_automation_id(uia, list, "row:000-renamed.txt")
        })?;
    }
    Ok(())
}

fn verify_rename_clears_and_reselect_row(
    uia: &IUIAutomation,
    list: &IUIAutomationElement,
    row_id: &str,
) -> TestResult {
    let renamed = wait_until("renamed_in_list", Duration::from_secs(5), || {
        find_by_automation_id(uia, list, row_id)
    })?;
    unsafe {
        let select_renamed: IUIAutomationSelectionItemPattern = renamed
            .GetCurrentPattern(UIA_SelectionItemPatternId)?
            .cast()?;
        let _ = wait_until("renamed_unselected", Duration::from_secs(5), || {
            select_renamed
                .CurrentIsSelected()
                .ok()
                .filter(|b| !b.as_bool())
        })?;
        select_renamed.Select()?;
        let _ = wait_until("renamed_reselected", Duration::from_secs(5), || {
            select_renamed
                .CurrentIsSelected()
                .ok()
                .filter(|b| b.as_bool())
        })?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_uia_file_operations_trash_undo_and_focus_restoration() -> TestResult {
    let _guard = UIA_TEST_LOCK.lock().await;
    let (_root_dir, server, pair) = fixture("uia-ops").await?;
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
            let _ = wait_until("initial_docs", Duration::from_secs(10), || {
                find_by_automation_id(&uia, &list, "row:Documents")
            })?;

            if let Ok(guard) = handle.uia.actions.lock()
                && let Some(sender) = guard.as_ref()
            {
                let _ = sender.try_send(Input::CreateFile("000-win-ops.txt".into()));
            }
            let created = wait_until("created_file", Duration::from_secs(5), || {
                find_by_automation_id(&uia, &list, "row:000-win-ops.txt")
            })?;
            let select_created: IUIAutomationSelectionItemPattern = created
                .GetCurrentPattern(UIA_SelectionItemPatternId)?
                .cast()?;
            select_created.Select()?;
            let _ = wait_until("selected_created", Duration::from_secs(5), || {
                select_created
                    .CurrentIsSelected()
                    .ok()
                    .filter(|b| b.as_bool())
            })?;

            send_key(list_hwnd, VK_F2.0);
            let prompt_input = GetDlgItem(Some(root_hwnd), i32::try_from(PROMPT_INPUT)?)?;
            let prompt_ok = GetDlgItem(Some(root_hwnd), i32::try_from(PROMPT_OK)?)?;
            wait_until("rename_prompt_visible", Duration::from_secs(5), || {
                IsWindowVisible(prompt_input).as_bool().then_some(())
            })?;
            text(prompt_input, "000-renamed.txt");
            let ok_btn = uia.ElementFromHandle(prompt_ok)?;
            let invoke_ok: IUIAutomationInvokePattern =
                ok_btn.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
            invoke_ok.Invoke()?;
            verify_rename_clears_and_reselect_row(&uia, &list, "row:000-renamed.txt")?;

            if let Ok(guard) = handle.uia.actions.lock()
                && let Some(sender) = guard.as_ref()
            {
                let _ = sender.try_send(Input::Action(SessionAction::CopySelected));
                let _ = sender.try_send(Input::Paste);
            }
            let conflict_ow = GetDlgItem(Some(root_hwnd), i32::try_from(CONFLICT_OVERWRITE)?)?;
            let conflict_cancel = GetDlgItem(Some(root_hwnd), i32::try_from(CONFLICT_CANCEL)?)?;
            wait_until("conflict_visible", Duration::from_secs(5), || {
                IsWindowVisible(conflict_ow).as_bool().then_some(())
            })?;
            let cancel_btn = uia.ElementFromHandle(conflict_cancel)?;
            let invoke_cancel: IUIAutomationInvokePattern =
                cancel_btn.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
            invoke_cancel.Invoke()?;
            wait_until("conflict_closed", Duration::from_secs(5), || {
                (!IsWindowVisible(conflict_ow).as_bool()).then_some(())
            })?;

            send_key(list_hwnd, VK_DELETE.0);
            let undo_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(UNDO_BTN)?)?;
            wait_until("undo_visible", Duration::from_secs(5), || {
                IsWindowVisible(undo_hwnd).as_bool().then_some(())
            })?;
            wait_until("removed_from_list", Duration::from_secs(5), || {
                find_by_automation_id(&uia, &list, "row:000-renamed.txt")
                    .is_none()
                    .then_some(())
            })?;

            verify_uia_trash_restore(&uia, root_hwnd, &list)?;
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

fn invoke_dialog_button(uia: &IUIAutomation, root: HWND, id: usize) -> TestResult {
    unsafe {
        let hwnd = GetDlgItem(Some(root), i32::try_from(id)?)?;
        wait_until("button_visible", Duration::from_secs(5), || {
            IsWindowVisible(hwnd).as_bool().then_some(())
        })?;
        let elem = uia.ElementFromHandle(hwnd)?;
        let pattern: IUIAutomationInvokePattern =
            elem.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        pattern.Invoke()?;
    }
    Ok(())
}

fn verify_uia_text_editor(
    uia: &IUIAutomation,
    root: HWND,
    list: &IUIAutomationElement,
    storage_dir: &Path,
) -> TestResult {
    let notes_row = wait_until("notes_row", Duration::from_secs(5), || {
        find_by_automation_id(uia, list, "row:000-notes.txt")
    })?;
    unsafe {
        let invoke: IUIAutomationInvokePattern =
            notes_row.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        invoke.Invoke()?;

        let input_hwnd = GetDlgItem(Some(root), i32::try_from(TEXT_INPUT)?)?;
        let dirty_hwnd = GetDlgItem(Some(root), i32::try_from(TEXT_DIRTY)?)?;
        let confirm_primary = GetDlgItem(Some(root), i32::try_from(TEXT_CONFIRM_PRIMARY)?)?;
        wait_until("richedit_visible", Duration::from_secs(5), || {
            IsWindowVisible(input_hwnd).as_bool().then_some(())
        })?;
        assert!(!IsWindowVisible(dirty_hwnd).as_bool());

        text(input_hwnd, "first\r\nedited");
        wait_until("unsaved_indicator_visible", Duration::from_secs(5), || {
            IsWindowVisible(dirty_hwnd).as_bool().then_some(())
        })?;

        invoke_dialog_button(uia, root, TEXT_BACK)?;
        wait_until("unsaved_prompt_visible", Duration::from_secs(5), || {
            IsWindowVisible(confirm_primary).as_bool().then_some(())
        })?;
        invoke_dialog_button(uia, root, TEXT_CONFIRM_CANCEL)?;
        wait_until("unsaved_prompt_closed", Duration::from_secs(5), || {
            (!IsWindowVisible(confirm_primary).as_bool()).then_some(())
        })?;

        invoke_dialog_button(uia, root, TEXT_UNDO)?;
        wait_until("text_undone", Duration::from_secs(5), || {
            (!IsWindowVisible(dirty_hwnd).as_bool()).then_some(())
        })?;
        invoke_dialog_button(uia, root, TEXT_REDO)?;
        wait_until("text_redone", Duration::from_secs(5), || {
            IsWindowVisible(dirty_hwnd).as_bool().then_some(())
        })?;
        invoke_dialog_button(uia, root, TEXT_SAVE)?;
        wait_until("text_saved", Duration::from_secs(5), || {
            (!IsWindowVisible(dirty_hwnd).as_bool()).then_some(())
        })?;
        assert_eq!(
            fs::read(storage_dir.join("000-notes.txt"))?,
            b"first\r\nedited"
        );

        fs::write(storage_dir.join("000-notes.txt"), b"external\r\nchange")?;
        text(input_hwnd, "pc\r\nfinal");
        wait_until("dirty_before_conflict", Duration::from_secs(5), || {
            IsWindowVisible(dirty_hwnd).as_bool().then_some(())
        })?;
        invoke_dialog_button(uia, root, TEXT_SAVE)?;
        wait_until("conflict_banner_visible", Duration::from_secs(5), || {
            IsWindowVisible(confirm_primary).as_bool().then_some(())
        })?;
        invoke_dialog_button(uia, root, TEXT_CONFIRM_PRIMARY)?;
        wait_until("conflict_overwritten", Duration::from_secs(5), || {
            (!IsWindowVisible(dirty_hwnd).as_bool()).then_some(())
        })?;
        assert_eq!(fs::read(storage_dir.join("000-notes.txt"))?, b"pc\r\nfinal");
        invoke_dialog_button(uia, root, TEXT_BACK)?;
    }

    verify_uia_binary_and_oversized_text(uia, root, list)
}

fn verify_uia_binary_and_oversized_text(
    uia: &IUIAutomation,
    root: HWND,
    list: &IUIAutomationElement,
) -> TestResult {
    let binary_row = wait_until("binary_row", Duration::from_secs(5), || {
        find_by_automation_id(uia, list, "row:001-binary.txt")
    })?;
    unsafe {
        let invoke: IUIAutomationInvokePattern =
            binary_row.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        invoke.Invoke()?;
        let err_hwnd = GetDlgItem(Some(root), i32::try_from(TEXT_ERROR_LABEL)?)?;
        wait_until("binary_error_visible", Duration::from_secs(5), || {
            IsWindowVisible(err_hwnd).as_bool().then_some(())
        })?;
        invoke_dialog_button(uia, root, TEXT_ERROR_BACK)?;
    }

    let big_row = wait_until("big_row", Duration::from_secs(5), || {
        find_by_automation_id(uia, list, "row:002-large.txt")
    })?;
    unsafe {
        let invoke: IUIAutomationInvokePattern =
            big_row.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        invoke.Invoke()?;
        let win_label = GetDlgItem(Some(root), i32::try_from(TEXT_WINDOW_LABEL)?)?;
        wait_until("oversized_pager_visible", Duration::from_secs(5), || {
            IsWindowVisible(win_label).as_bool().then_some(())
        })?;
        invoke_dialog_button(uia, root, TEXT_NEXT_WINDOW)?;
        invoke_dialog_button(uia, root, TEXT_BACK)?;
    }
    Ok(())
}

fn verify_uia_image_and_settings(
    uia: &IUIAutomation,
    root: HWND,
    list: &IUIAutomationElement,
) -> TestResult {
    let img_row = wait_until("img_row", Duration::from_secs(5), || {
        find_by_automation_id(uia, list, "row:003-photo.png")
    })?;
    unsafe {
        let invoke: IUIAutomationInvokePattern =
            img_row.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        invoke.Invoke()?;
        let view_hwnd = GetDlgItem(Some(root), i32::try_from(IMAGE_VIEW)?)?;
        let title_hwnd = GetDlgItem(Some(root), i32::try_from(IMAGE_TITLE)?)?;
        wait_until("image_view_visible", Duration::from_secs(5), || {
            if !IsWindowVisible(view_hwnd).as_bool() {
                return None;
            }
            let title = uia.ElementFromHandle(title_hwnd).ok()?.CurrentName().ok()?;
            title.display().to_string().contains("6 × 4").then_some(())
        })?;
        invoke_dialog_button(uia, root, IMAGE_ROTATE_RIGHT)?;
        wait_until("image_rotated_right", Duration::from_secs(5), || {
            let title = uia.ElementFromHandle(title_hwnd).ok()?.CurrentName().ok()?;
            title.display().to_string().contains("4 × 6").then_some(())
        })?;
        invoke_dialog_button(uia, root, IMAGE_ROTATE_LEFT)?;
        wait_until("image_rotated_left", Duration::from_secs(5), || {
            let title = uia.ElementFromHandle(title_hwnd).ok()?.CurrentName().ok()?;
            title.display().to_string().contains("6 × 4").then_some(())
        })?;
        invoke_dialog_button(uia, root, IMAGE_BACK)?;
    }
    verify_uia_settings_and_pc_access(uia, root)
}

fn verify_uia_settings_and_pc_access(uia: &IUIAutomation, root: HWND) -> TestResult {
    unsafe {
        invoke_dialog_button(uia, root, SETTINGS_OPEN)?;
        let summary_hwnd = GetDlgItem(Some(root), i32::try_from(SETTINGS_POLICY_SUMMARY)?)?;
        let note_hwnd = GetDlgItem(Some(root), i32::try_from(SETTINGS_POLICY_NOTE)?)?;
        let disconnect_hwnd = GetDlgItem(Some(root), i32::try_from(SETTINGS_DISCONNECT)?)?;
        let appearance_hwnd = GetDlgItem(Some(root), i32::try_from(SETTINGS_APPEARANCE)?)?;
        let theme_hwnd = GetDlgItem(Some(root), i32::try_from(SETTINGS_THEME_TOGGLE)?)?;
        let assoc_hwnd = GetDlgItem(Some(root), i32::try_from(SETTINGS_ASSOCIATIONS)?)?;
        let thumb_hwnd = GetDlgItem(Some(root), i32::try_from(SETTINGS_THUMB_CACHE)?)?;
        let updates_hwnd = GetDlgItem(Some(root), i32::try_from(SETTINGS_UPDATES)?)?;
        wait_until("settings_hub_visible", Duration::from_secs(5), || {
            IsWindowVisible(appearance_hwnd).as_bool().then_some(())
        })?;
        assert!(IsWindowVisible(assoc_hwnd).as_bool());
        assert!(IsWindowVisible(thumb_hwnd).as_bool());
        assert!(IsWindowVisible(updates_hwnd).as_bool());
        assert!(!IsWindowVisible(theme_hwnd).as_bool());
        assert!(!IsWindowVisible(summary_hwnd).as_bool());
        assert!(!IsWindowVisible(note_hwnd).as_bool());
        assert!(!IsWindowVisible(disconnect_hwnd).as_bool());

        invoke_dialog_button(uia, root, SETTINGS_APPEARANCE)?;
        wait_until(
            "appearance_subscreen_visible",
            Duration::from_secs(5),
            || IsWindowVisible(theme_hwnd).as_bool().then_some(()),
        )?;
        assert!(!IsWindowVisible(appearance_hwnd).as_bool());
        assert!(!IsWindowVisible(assoc_hwnd).as_bool());
        assert!(!IsWindowVisible(thumb_hwnd).as_bool());
        assert!(!IsWindowVisible(updates_hwnd).as_bool());

        invoke_dialog_button(uia, root, SETTINGS_THEME_TOGGLE)?;
        wait_until("dark_theme_enabled", Duration::from_secs(5), || {
            let name = uia.ElementFromHandle(theme_hwnd).ok()?.CurrentName().ok()?;
            name.display()
                .to_string()
                .contains("Light theme")
                .then_some(())
        })?;
        invoke_dialog_button(uia, root, SETTINGS_THEME_TOGGLE)?;
        wait_until("light_theme_restored", Duration::from_secs(5), || {
            let name = uia.ElementFromHandle(theme_hwnd).ok()?.CurrentName().ok()?;
            name.display()
                .to_string()
                .contains("Dark theme")
                .then_some(())
        })?;
        invoke_dialog_button(uia, root, APPEARANCE_BACK)?;
        wait_until("returned_to_settings_hub", Duration::from_secs(5), || {
            (IsWindowVisible(appearance_hwnd).as_bool() && !IsWindowVisible(theme_hwnd).as_bool())
                .then_some(())
        })?;
        invoke_dialog_button(uia, root, SETTINGS_BACK)?;
        wait_until("settings_closed_to_list", Duration::from_secs(5), || {
            (!IsWindowVisible(appearance_hwnd).as_bool()).then_some(())
        })?;

        invoke_dialog_button(uia, root, super::PC_STATUS)?;
        wait_until("pc_access_visible", Duration::from_secs(5), || {
            IsWindowVisible(summary_hwnd).as_bool().then_some(())
        })?;
        assert!(!IsWindowVisible(appearance_hwnd).as_bool());
        assert!(!IsWindowVisible(theme_hwnd).as_bool());
        assert!(!IsWindowVisible(assoc_hwnd).as_bool());
        assert!(!IsWindowVisible(thumb_hwnd).as_bool());
        assert!(!IsWindowVisible(updates_hwnd).as_bool());
        let summary = uia
            .ElementFromHandle(summary_hwnd)?
            .CurrentName()?
            .display()
            .to_string();
        assert!(summary.contains("HTTPS"));
        assert!(summary.contains("Pinned TLS SHA-256"));
        let note = uia
            .ElementFromHandle(note_hwnd)?
            .CurrentName()?
            .display()
            .to_string();
        assert!(note.contains("exclusively on the phone"));

        invoke_dialog_button(uia, root, PC_ACCESS_BACK)?;
        wait_until("pc_access_closed_to_list", Duration::from_secs(5), || {
            (!IsWindowVisible(summary_hwnd).as_bool()).then_some(())
        })?;

        invoke_dialog_button(uia, root, super::PC_STATUS)?;
        wait_until("pc_access_reopened", Duration::from_secs(5), || {
            IsWindowVisible(disconnect_hwnd).as_bool().then_some(())
        })?;
        invoke_dialog_button(uia, root, SETTINGS_DISCONNECT)?;
        let address_hwnd = GetDlgItem(Some(root), i32::try_from(ADDRESS_INPUT)?)?;
        wait_until("settings_disconnected", Duration::from_secs(5), || {
            IsWindowVisible(address_hwnd).as_bool().then_some(())
        })?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_uia_text_editor_image_viewer_and_settings_parity() -> TestResult {
    let _guard = UIA_TEST_LOCK.lock().await;
    let (root_dir, server, pair) = fixture("uia-editors").await?;
    let storage = root_dir.0.join("storage");
    fs::write(storage.join("000-notes.txt"), b"first\r\nsecond")?;
    fs::write(storage.join("001-binary.txt"), b"bad\0data")?;
    fs::write(
        storage.join("002-large.txt"),
        vec![b'a'; 2 * 1024 * 1024 + 128],
    )?;
    fs::write(storage.join("003-photo.png"), make_test_png(6, 4))?;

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
            verify_uia_text_editor(&uia, root_hwnd, &list, &storage)?;
            verify_uia_image_and_settings(&uia, root_hwnd, &list)?;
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

fn verify_root_surface_and_brushes(root: HWND, expected_surface: u32) {
    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(root, &raw mut client);
        let width = (client.right - client.left).max(16);
        let height = (client.bottom - client.top).max(16);
        let screen = GetDC(None);
        let mem_dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, width, height);
        let prev_bmp = SelectObject(mem_dc, bmp.into());
        let sentinel = CreateSolidBrush(bgr(0x00ff_00ff));
        let full = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        let expected = bgr(expected_surface);

        for msg in [WM_ERASEBKGND, WM_PRINTCLIENT] {
            let _ = FillRect(mem_dc, &raw const full, sentinel);
            let handled = SendMessageW(root, msg, Some(WPARAM(mem_dc.0 as usize)), Some(LPARAM(0)));
            assert_eq!(handled.0, 1);
            assert_eq!(GetPixel(mem_dc, 8, 8), expected);
            assert_eq!(GetPixel(mem_dc, width - 8, height - 8), expected);
        }

        for msg in [WM_CTLCOLORSTATIC, WM_CTLCOLOREDIT, WM_CTLCOLORBTN] {
            let _ = FillRect(mem_dc, &raw const full, sentinel);
            let raw = SendMessageW(root, msg, Some(WPARAM(mem_dc.0 as usize)), Some(LPARAM(0)));
            let hbr = HBRUSH(raw.0 as *mut _);
            assert!(!hbr.is_invalid());
            let _ = FillRect(mem_dc, &raw const full, hbr);
            assert_eq!(GetPixel(mem_dc, 8, 8), expected);
        }

        let _ = DeleteObject(sentinel.into());
        let _ = SelectObject(mem_dc, prev_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen);
    }
}

fn verify_minimize_restore_preserves_surface(
    root: HWND,
    probe_control: HWND,
    expected_surface: u32,
) -> TestResult {
    unsafe {
        let mut before = RECT::default();
        let _ = GetClientRect(probe_control, &raw mut before);
        assert!(before.right - before.left > 1 && before.bottom - before.top > 1);

        let _ = ShowWindow(root, SW_MINIMIZE);
        wait_until("window_minimized", Duration::from_secs(5), || {
            IsIconic(root).as_bool().then_some(())
        })?;

        let mut minimized = RECT::default();
        let _ = GetClientRect(probe_control, &raw mut minimized);
        assert_eq!(minimized, before);

        let _ = ShowWindow(root, SW_RESTORE);
        wait_until("window_restored", Duration::from_secs(5), || {
            (!IsIconic(root).as_bool()).then_some(())
        })?;

        let mut after = RECT::default();
        let _ = GetClientRect(probe_control, &raw mut after);
        assert_eq!(after, before);
    }
    verify_root_surface_and_brushes(root, expected_surface);
    Ok(())
}

fn verify_connected_dark_screens_minimize_restore(
    uia: &IUIAutomation,
    root_hwnd: HWND,
    list_hwnd: HWND,
    list: &IUIAutomationElement,
) -> TestResult {
    verify_minimize_restore_preserves_surface(root_hwnd, list_hwnd, Palette::DARK.surface)?;

    invoke_dialog_button(uia, root_hwnd, TRASH_OPEN)?;
    let trash_back = unsafe { GetDlgItem(Some(root_hwnd), i32::try_from(TRASH_BACK)?)? };
    wait_until("dark_trash_visible", Duration::from_secs(5), || unsafe {
        IsWindowVisible(trash_back).as_bool().then_some(())
    })?;
    verify_minimize_restore_preserves_surface(root_hwnd, trash_back, Palette::DARK.surface)?;
    invoke_dialog_button(uia, root_hwnd, TRASH_BACK)?;

    let text_row = wait_until("dark_text_row", Duration::from_secs(5), || {
        find_by_automation_id(uia, list, "row:000-dark.txt")
    })?;
    unsafe {
        let invoke_text: IUIAutomationInvokePattern =
            text_row.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        invoke_text.Invoke()?;
        let text_input = GetDlgItem(Some(root_hwnd), i32::try_from(TEXT_INPUT)?)?;
        wait_until("dark_text_open", Duration::from_secs(5), || {
            IsWindowVisible(text_input).as_bool().then_some(())
        })?;
        verify_minimize_restore_preserves_surface(root_hwnd, text_input, Palette::DARK.surface)?;
    }
    invoke_dialog_button(uia, root_hwnd, TEXT_BACK)?;

    let image_row = wait_until("dark_image_row", Duration::from_secs(5), || {
        find_by_automation_id(uia, list, "row:001-dark.png")
    })?;
    unsafe {
        let invoke_image: IUIAutomationInvokePattern =
            image_row.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
        invoke_image.Invoke()?;
        let image_view = GetDlgItem(Some(root_hwnd), i32::try_from(IMAGE_VIEW)?)?;
        wait_until("dark_image_open", Duration::from_secs(5), || {
            IsWindowVisible(image_view).as_bool().then_some(())
        })?;
        verify_minimize_restore_preserves_surface(root_hwnd, image_view, Palette::DARK.surface)?;
    }
    invoke_dialog_button(uia, root_hwnd, IMAGE_BACK)
}

fn verify_disconnected_settings_and_dark_toggle(
    uia: &IUIAutomation,
    root_hwnd: HWND,
) -> TestResult<HWND> {
    unsafe {
        invoke_dialog_button(uia, root_hwnd, SETTINGS_OPEN)?;
        invoke_dialog_button(uia, root_hwnd, SETTINGS_THUMB_CACHE)?;
        let thumb_toggle_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(THUMB_CACHE_TOGGLE)?)?;
        wait_until(
            "disconnected_thumb_cache_open",
            Duration::from_secs(5),
            || IsWindowVisible(thumb_toggle_hwnd).as_bool().then_some(()),
        )?;
        assert!(
            !windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(thumb_toggle_hwnd)
                .as_bool()
        );
        invoke_dialog_button(uia, root_hwnd, THUMB_CACHE_BACK)?;

        invoke_dialog_button(uia, root_hwnd, SETTINGS_APPEARANCE)?;
        let theme_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(SETTINGS_THEME_TOGGLE)?)?;
        invoke_dialog_button(uia, root_hwnd, SETTINGS_THEME_TOGGLE)?;
        wait_until("dark_theme_active", Duration::from_secs(5), || {
            let name = uia.ElementFromHandle(theme_hwnd).ok()?.CurrentName().ok()?;
            name.display()
                .to_string()
                .contains("Light theme")
                .then_some(())
        })?;
        verify_minimize_restore_preserves_surface(root_hwnd, theme_hwnd, Palette::DARK.surface)?;

        invoke_dialog_button(uia, root_hwnd, APPEARANCE_BACK)?;
        invoke_dialog_button(uia, root_hwnd, SETTINGS_BACK)?;
        Ok(theme_hwnd)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_dark_theme_preserves_surface_across_minimize_restore_and_clicks() -> TestResult {
    let _guard = UIA_TEST_LOCK.lock().await;
    let (root_dir, server, pair) = fixture("uia-dark-theme").await?;
    let storage = root_dir.0.join("storage");
    fs::create_dir_all(storage.join("000-dir/Nested"))?;
    fs::create_dir_all(storage.join("000-empty"))?;
    fs::write(storage.join("000-dir/a.txt"), b"a")?;
    fs::write(storage.join("000-dir/b.txt"), b"b")?;
    fs::write(storage.join("000-dark.txt"), b"dark\r\nmode")?;
    fs::write(storage.join("001-dark.png"), make_test_png(6, 4))?;

    let (ready_tx, ready_rx) = mpsc::channel();
    let gui_thread = thread::spawn(move || {
        let _ = run_for_test(None, ready_tx);
    });
    let handle = ready_rx.recv_timeout(Duration::from_secs(10))?;
    let root_hwnd = HWND(handle.root as *mut _);
    let list_hwnd = HWND(handle.list as *mut _);

    let result: TestResult = async {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            assert_eq!(GetClassLongPtrW(root_hwnd, GCLP_HBRBACKGROUND), 0);

            let theme_hwnd = verify_disconnected_settings_and_dark_toggle(&uia, root_hwnd)?;
            let address_hwnd = GetDlgItem(Some(root_hwnd), i32::try_from(ADDRESS_INPUT)?)?;
            wait_until("pairing_visible_in_dark", Duration::from_secs(5), || {
                IsWindowVisible(address_hwnd).as_bool().then_some(())
            })?;
            verify_minimize_restore_preserves_surface(
                root_hwnd,
                address_hwnd,
                Palette::DARK.surface,
            )?;

            text(address_hwnd, &pair.url);
            invoke_dialog_button(&uia, root_hwnd, PAIR)?;
            let _ = approve_next_manual_pairing(&server).await?;
            let list = uia.ElementFromHandle(list_hwnd)?;
            let _ = wait_until("dark_folder_connected", Duration::from_secs(10), || {
                find_by_automation_id(&uia, &list, "row:000-dark.txt")
            })?;
            wait_until("dark_image_dims_inspected", Duration::from_secs(10), || {
                let row = find_by_automation_id(&uia, &list, "row:001-dark.png")?;
                let name = row.CurrentName().ok()?.display().to_string();
                name.contains("6 by 4").then_some(())
            })?;
            wait_until(
                "dark_folder_counts_inspected",
                Duration::from_secs(10),
                || {
                    let dir_row = find_by_automation_id(&uia, &list, "row:000-dir")?;
                    let empty_row = find_by_automation_id(&uia, &list, "row:000-empty")?;
                    let dir_name = dir_row.CurrentName().ok()?.display().to_string();
                    let empty_name = empty_row.CurrentName().ok()?.display().to_string();
                    (dir_name.contains("1 folder, 2 files") && empty_name.contains("Empty"))
                        .then_some(())
                },
            )?;
            verify_connected_dark_screens_minimize_restore(&uia, root_hwnd, list_hwnd, &list)?;

            invoke_dialog_button(&uia, root_hwnd, SETTINGS_OPEN)?;
            invoke_dialog_button(&uia, root_hwnd, SETTINGS_APPEARANCE)?;
            invoke_dialog_button(&uia, root_hwnd, SETTINGS_THEME_TOGGLE)?;
            wait_until("light_theme_active", Duration::from_secs(5), || {
                let name = uia.ElementFromHandle(theme_hwnd).ok()?.CurrentName().ok()?;
                name.display()
                    .to_string()
                    .contains("Dark theme")
                    .then_some(())
            })?;
            verify_minimize_restore_preserves_surface(
                root_hwnd,
                theme_hwnd,
                Palette::LIGHT.surface,
            )?;
            invoke_dialog_button(&uia, root_hwnd, APPEARANCE_BACK)?;
            invoke_dialog_button(&uia, root_hwnd, SETTINGS_BACK)?;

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
