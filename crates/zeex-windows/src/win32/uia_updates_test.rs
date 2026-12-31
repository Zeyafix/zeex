use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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
        WindowsAndMessaging::{
            GetDlgItem, GetWindowTextW, IsWindowVisible, PostMessageW, WM_CLOSE,
        },
    },
};

use super::editors::{
    SETTINGS_OPEN, SETTINGS_UPDATES, UPDATES_BACK, UPDATES_CHANGELOG, UPDATES_CHECK, UPDATES_META,
    UPDATES_PRIMARY, UPDATES_SECONDARY, UPDATES_STATUS,
};
use super::run_for_test;
use super::uia_test::UIA_TEST_LOCK;
use crate::tests::{approve_next_manual_pairing, fixture};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

struct EnvRestore {
    key: &'static str,
    prev: Option<std::ffi::OsString>,
}

impl EnvRestore {
    fn set(key: &'static str, value: &str) -> Self {
        let prev = std::env::var_os(key);
        unsafe {
            std::env::set_var(key, value);
        }
        Self { key, prev }
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        unsafe {
            match &self.prev {
                Some(val) => std::env::set_var(self.key, val),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

struct MockUpdateServer {
    addr: SocketAddr,
    corrupt_sha: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for MockUpdateServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn spawn_mock_update_server() -> TestResult<MockUpdateServer> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let stop = Arc::new(AtomicBool::new(false));
    let corrupt_sha = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let corrupt_bg = Arc::clone(&corrupt_sha);
    let payload: Vec<u8> = b"MZ-zeex-0.2.0-portable-update-test-payload".to_vec();
    let computed_sha = zeex_client::update::sha256_hex(&payload);

    let handle = thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            if stop_bg.load(Ordering::SeqCst) {
                break;
            }
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0_u8; 4096];
            let read_len = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(buf.get(..read_len).unwrap_or(&[]));
            let path = req
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/");
            let (content_type, body): (&str, Vec<u8>) = match path {
                "/releases/latest" => {
                    let json = format!(
                        concat!(
                            "{{",
                            "\"tag_name\":\"v0.2.0\",",
                            "\"draft\":false,",
                            "\"prerelease\":false,",
                            "\"published_at\":\"2026-12-26T16:45:00Z\",",
                            "\"body\":\"## Fixed\\n- Restore open tabs after restart\\n\\n## Added\\n- In-app updates with changelog\\n\\n## Changed\\n- Faster folder previews\\n\\n## Removed\\n- Legacy web client\\n\",",
                            "\"assets\":[",
                            "{{\"name\":\"ZeEx-0.2.0-windows-x64.exe\",\"browser_download_url\":\"http://{addr}/assets/ZeEx-0.2.0-windows-x64.exe\",\"size\":{size}}},",
                            "{{\"name\":\"ZeEx-0.2.0-windows-x64.exe.sha256\",\"browser_download_url\":\"http://{addr}/assets/ZeEx-0.2.0-windows-x64.exe.sha256\",\"size\":96}}",
                            "]}}"
                        ),
                        addr = addr,
                        size = payload.len()
                    );
                    ("application/json", json.into_bytes())
                }
                "/assets/ZeEx-0.2.0-windows-x64.exe" => {
                    ("application/octet-stream", payload.clone())
                }
                "/assets/ZeEx-0.2.0-windows-x64.exe.sha256" => {
                    let hash = if corrupt_bg.load(Ordering::SeqCst) {
                        "0".repeat(64)
                    } else {
                        computed_sha.clone()
                    };
                    (
                        "text/plain",
                        format!("{hash}  ZeEx-0.2.0-windows-x64.exe\n").into_bytes(),
                    )
                }
                _ => ("text/plain", b"not found".to_vec()),
            };
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });

    Ok(MockUpdateServer {
        addr,
        corrupt_sha,
        stop,
        handle: Some(handle),
    })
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

fn verify_updates_panel_flow(
    uia: &IUIAutomation,
    root: HWND,
    server: &MockUpdateServer,
) -> TestResult {
    invoke_btn(uia, root, SETTINGS_OPEN)?;
    let updates_btn = wait_for("settings_updates_btn", Duration::from_secs(5), || unsafe {
        let h = GetDlgItem(Some(root), i32::try_from(SETTINGS_UPDATES).ok()?).ok()?;
        IsWindowVisible(h).as_bool().then_some(h)
    })?;
    assert!(read_text(updates_btn).contains("v0.1.0"));

    invoke_btn(uia, root, SETTINGS_UPDATES)?;
    let status_hwnd = unsafe { GetDlgItem(Some(root), i32::try_from(UPDATES_STATUS)?)? };
    let meta_hwnd = unsafe { GetDlgItem(Some(root), i32::try_from(UPDATES_META)?)? };
    let notes_hwnd = unsafe { GetDlgItem(Some(root), i32::try_from(UPDATES_CHANGELOG)?)? };

    wait_for("update_available_rendered", Duration::from_secs(6), || {
        let status = read_text(status_hwnd);
        let meta = read_text(meta_hwnd);
        let notes = read_text(notes_hwnd);
        (status.contains("v0.2.0")
            && meta.contains("2026-12-26")
            && notes.contains("Fixed")
            && notes.contains("Restore open tabs after restart")
            && notes.contains("Added")
            && notes.contains("Removed"))
        .then_some(())
    })?;

    invoke_btn(uia, root, UPDATES_SECONDARY)?;
    wait_for("update_dismissed", Duration::from_secs(5), || unsafe {
        (!IsWindowVisible(notes_hwnd).as_bool()).then_some(())
    })?;

    invoke_btn(uia, root, UPDATES_CHECK)?;
    wait_for("update_rechecked", Duration::from_secs(6), || unsafe {
        (IsWindowVisible(notes_hwnd).as_bool() && read_text(status_hwnd).contains("v0.2.0"))
            .then_some(())
    })?;

    invoke_btn(uia, root, UPDATES_PRIMARY)?;
    wait_for("update_verified_sha256", Duration::from_secs(6), || {
        read_text(status_hwnd)
            .contains("verified (SHA-256)")
            .then_some(())
    })?;

    server.corrupt_sha.store(true, Ordering::SeqCst);
    invoke_btn(uia, root, UPDATES_CHECK)?;
    wait_for("recheck_before_bad_sha", Duration::from_secs(6), || {
        read_text(status_hwnd)
            .contains("Update available: ZeEx v0.2.0")
            .then_some(())
    })?;
    invoke_btn(uia, root, UPDATES_PRIMARY)?;
    wait_for("bad_sha_refused", Duration::from_secs(6), || {
        let t = read_text(status_hwnd);
        (t.contains("failed") && t.contains("checksum")).then_some(())
    })?;

    invoke_btn(uia, root, UPDATES_BACK)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_uia_settings_version_updates_changelog_dismiss_and_sha256_verification()
-> TestResult {
    let _guard = UIA_TEST_LOCK.lock().await;
    let server = spawn_mock_update_server()?;
    let url = format!("http://{}/releases/latest", server.addr);
    let _env_url = EnvRestore::set("ZEEX_UPDATES_URL", &url);
    let _env_http = EnvRestore::set("ZEEX_UPDATES_ALLOW_LOCAL_HTTP", "1");
    let _env_ver = EnvRestore::set("ZEEX_UPDATES_CURRENT_VERSION", "0.1.0");
    let _env_no_relaunch = EnvRestore::set("ZEEX_UPDATES_NO_RELAUNCH", "1");

    let (_root_dir, pc_server, pair) = fixture("win-uia-updates").await?;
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
        let res = verify_updates_panel_flow(&uia, root, &server);
        let _ = PostMessageW(Some(root), WM_CLOSE, WPARAM(0), LPARAM(0));
        CoUninitialize();
        res
    };

    let _ = ui_thread.join();
    pc_server.disable().await;
    result
}
