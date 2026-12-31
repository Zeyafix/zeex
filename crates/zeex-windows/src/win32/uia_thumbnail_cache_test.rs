use std::fs;
use std::net::{Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    },
    UI::{
        Accessibility::{
            CUIAutomation, IUIAutomation, IUIAutomationInvokePattern, UIA_InvokePatternId,
        },
        Input::KeyboardAndMouse::IsWindowEnabled,
        WindowsAndMessaging::{
            GetDlgItem, GetWindowTextW, IsWindowVisible, PostMessageW, WM_CLOSE,
        },
    },
};
use zeex_core::{CoreCommand, CoreEvent, CoreRuntime, SessionAction, SessionId};
use zeex_server::server::{PcAccessCoordinator, PcAccessServer};
use zeex_server::transport::NetworkIdentity;

use super::editors::{
    SETTINGS_OPEN, SETTINGS_THUMB_CACHE, THUMB_CACHE_BACK, THUMB_CACHE_CLEAR,
    THUMB_CACHE_PRESET_BASE, THUMB_CACHE_STATUS, THUMB_CACHE_SUMMARY, THUMB_CACHE_TOGGLE,
};
use super::run_for_test;
use super::uia_test::UIA_TEST_LOCK;
use crate::connection::Pairing;
use crate::tests::{approve_next_manual_pairing, make_test_png};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

struct ScratchRoot(PathBuf);

impl Drop for ScratchRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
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
        if let Some(val) = check() {
            return Ok(val);
        }
        thread::sleep(Duration::from_millis(step_ms));
        step_ms = (step_ms * 2).min(25);
    }
    Err(format!("timed out waiting for: {label}").into())
}

fn read_text(hwnd: HWND) -> String {
    let mut buf = [0_u16; 1024];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    let count = usize::try_from(len).unwrap_or(0).min(buf.len());
    buf.get(..count)
        .map(String::from_utf16_lossy)
        .unwrap_or_default()
}

fn invoke_btn(uia: &IUIAutomation, root: HWND, id: usize) -> TestResult {
    let hwnd = wait_for(
        "button_visible_enabled",
        Duration::from_secs(5),
        || unsafe {
            let h = GetDlgItem(Some(root), i32::try_from(id).ok()?).ok()?;
            (IsWindowVisible(h).as_bool() && IsWindowEnabled(h).as_bool()).then_some(h)
        },
    )?;
    unsafe {
        let elem = uia.ElementFromHandle(hwnd)?;
        let pattern: IUIAutomationInvokePattern = elem.GetCurrentPatternAs(UIA_InvokePatternId)?;
        pattern.Invoke()?;
    }
    Ok(())
}

async fn setup_server_with_disk_cache() -> TestResult<(ScratchRoot, PcAccessServer, Pairing)> {
    let root_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../temp")
        .join(format!("windows-uia-thumb-cache-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root_path);
    fs::create_dir_all(&root_path)?;
    let root = ScratchRoot(root_path);
    let storage = root.0.join("storage");
    let state_dir = root.0.join("state");
    fs::create_dir_all(&storage)?;
    fs::write(storage.join("a.png"), make_test_png(160, 120))?;
    fs::write(storage.join("b.png"), make_test_png(120, 160))?;

    let mut runtime = CoreRuntime::open_with_state_dir(&storage, &state_dir)?;
    runtime.enable_internal_thumbnail_disk_cache()?;
    let phone_session = SessionId::new("phone-seed")?;
    let tab_id = match runtime.execute(CoreCommand::Session {
        session_id: phone_session.clone(),
        action: SessionAction::GetSnapshot,
    })? {
        CoreEvent::SessionState { snapshot } => snapshot.active_tab_id,
        other => return Err(format!("unexpected event: {other:?}").into()),
    };
    for name in ["a.png", "b.png"] {
        let _ = runtime.execute(CoreCommand::LoadEntryThumbnail {
            session_id: phone_session.clone(),
            tab_id: tab_id.clone(),
            path: name.into(),
            max_size: 160,
        })?;
    }
    runtime.flush_thumbnail_disk_cache()?;

    let server = PcAccessServer::new(
        PcAccessCoordinator::with_state_dir(root.0.join("pc-state"))?,
        runtime,
    );
    let mut settings = server.settings().await;
    settings.bind_host = Ipv4Addr::LOCALHOST.to_string();
    settings.port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port();
    server.update_settings(settings).await?;
    server
        .enable(NetworkIdentity::new(
            "test",
            vec![Ipv4Addr::LOCALHOST.into()],
        )?)
        .await?;
    let url = format!(
        "https://{}",
        server.local_addr().await.ok_or("missing endpoint")?
    );
    Ok((root, server, Pairing::with_manual(url)))
}

fn verify_thumbnail_cache_panel(uia: &IUIAutomation, root: HWND) -> TestResult {
    invoke_btn(uia, root, SETTINGS_OPEN)?;
    invoke_btn(uia, root, SETTINGS_THUMB_CACHE)?;

    let summary_hwnd = unsafe { GetDlgItem(Some(root), i32::try_from(THUMB_CACHE_SUMMARY)?)? };
    let status_hwnd = unsafe { GetDlgItem(Some(root), i32::try_from(THUMB_CACHE_STATUS)?)? };
    let toggle_hwnd = unsafe { GetDlgItem(Some(root), i32::try_from(THUMB_CACHE_TOGGLE)?)? };
    let clear_hwnd = unsafe { GetDlgItem(Some(root), i32::try_from(THUMB_CACHE_CLEAR)?)? };

    wait_for("initial_usage_loaded", Duration::from_secs(6), || {
        let text = read_text(summary_hwnd);
        (text.contains("128 MiB") && text.contains("thumbnail") && !text.contains("0 thumbnails"))
            .then_some(())
    })?;
    assert!(read_text(toggle_hwnd).contains("Turn off"));

    invoke_btn(uia, root, THUMB_CACHE_TOGGLE)?;
    wait_for("disabled_state_rendered", Duration::from_secs(6), || {
        let summary = read_text(summary_hwnd);
        let toggle = read_text(toggle_hwnd);
        (summary.contains("Off") && toggle.contains("Turn on")).then_some(())
    })?;
    assert!(unsafe { IsWindowEnabled(clear_hwnd).as_bool() });

    invoke_btn(uia, root, THUMB_CACHE_PRESET_BASE + 2)?;
    wait_for("limit_64_mib_rendered", Duration::from_secs(6), || {
        read_text(summary_hwnd).contains("64 MiB").then_some(())
    })?;

    invoke_btn(uia, root, THUMB_CACHE_CLEAR)?;
    wait_for("cleared_while_disabled", Duration::from_secs(6), || {
        let summary = read_text(summary_hwnd);
        let feedback = read_text(status_hwnd);
        (summary.contains("0 B")
            && summary.contains("0 thumbnails")
            && feedback.contains("Cleared "))
        .then_some(())
    })
    .map_err(|err| {
        format!(
            "{err}; summary={:?}; feedback={:?}",
            read_text(summary_hwnd),
            read_text(status_hwnd)
        )
    })?;

    invoke_btn(uia, root, THUMB_CACHE_TOGGLE)?;
    wait_for("re_enabled_rendered", Duration::from_secs(6), || {
        read_text(toggle_hwnd).contains("Turn off").then_some(())
    })?;

    invoke_btn(uia, root, THUMB_CACHE_BACK)?;
    let thumb_nav_hwnd = unsafe { GetDlgItem(Some(root), i32::try_from(SETTINGS_THUMB_CACHE)?)? };
    wait_for(
        "returned_to_settings_hub",
        Duration::from_secs(5),
        || unsafe { IsWindowVisible(thumb_nav_hwnd).as_bool().then_some(()) },
    )?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_uia_thumbnail_disk_cache_controls_toggle_limit_and_clear_while_disabled()
-> TestResult {
    let _guard = UIA_TEST_LOCK.lock().await;
    let (_root_dir, pc_server, pair) = setup_server_with_disk_cache().await?;
    let (tx, rx) = mpsc::channel();
    let ui_thread = thread::spawn(move || {
        let _ = run_for_test(Some(pair), tx);
    });

    let handle = rx.recv_timeout(Duration::from_secs(10))?;
    let _ = approve_next_manual_pairing(&pc_server).await?;
    let root = HWND(handle.root as *mut _);

    let result = unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        let res = verify_thumbnail_cache_panel(&uia, root);
        let _ = PostMessageW(Some(root), WM_CLOSE, WPARAM(0), LPARAM(0));
        CoUninitialize();
        res
    };

    let _ = ui_thread.join();
    if let Err(err) = result {
        pc_server.disable().await;
        return Err(err);
    }

    let server_status = pc_server
        .execute_phone_command(CoreCommand::GetThumbnailDiskCacheStatus {
            session_id: SessionId::new("phone-verify")?,
        })
        .await?;
    let CoreEvent::ThumbnailDiskCacheStatusReported { status, .. } = server_status else {
        pc_server.disable().await;
        return Err("expected phone status".into());
    };
    assert!(status.enabled);
    assert_eq!(status.max_bytes, 64 * 1024 * 1024);
    assert_eq!(status.entry_count, 0);
    assert_eq!(status.used_bytes, 0);

    pc_server.disable().await;
    Ok(())
}
