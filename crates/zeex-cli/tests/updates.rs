use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn run_cli_json(args: &[&str]) -> TestResult<(bool, Value)> {
    let output = Command::new(env!("CARGO_BIN_EXE_zeex-cli"))
        .args(args)
        .output()?;
    let raw = if output.stdout.is_empty() {
        &output.stderr
    } else {
        &output.stdout
    };
    let parsed: Value = serde_json::from_slice(raw)?;
    Ok((output.status.success(), parsed))
}

struct MockServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn spawn_release_fixture(body_json: String) -> TestResult<MockServer> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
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
            let _ = stream.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_json.len(),
                body_json
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    Ok(MockServer {
        addr,
        stop,
        handle: Some(handle),
    })
}

#[test]
fn cli_version_and_update_check_json_cover_upgrade_up_to_date_and_downgrade() -> TestResult {
    let (ok, version_json) = run_cli_json(&["--json", "version"])?;
    assert!(ok, "version failed: {version_json}");
    assert_eq!(
        version_json
            .pointer("/data/version")
            .and_then(Value::as_str),
        Some(zeex_core::APP_VERSION)
    );
    assert_eq!(
        version_json
            .pointer("/data/repository")
            .and_then(Value::as_str),
        Some("Zeyafix/zeex")
    );

    let fixture = json!({
        "tag_name": "v0.2.0",
        "draft": false,
        "prerelease": false,
        "published_at": "2026-12-26T16:30:00Z",
        "body": "## Fixed\n- Keep open tabs after restart\n\n## Added\n- Verified in-app updates\n",
        "assets": [
            {
                "name": "ZeEx-0.2.0-android-arm.apk",
                "browser_download_url": "https://github.com/Zeyafix/zeex/releases/download/v0.2.0/ZeEx-0.2.0-android-arm.apk",
                "size": 10_485_760_u64
            },
            {
                "name": "ZeEx-0.2.0-android-arm.apk.sha256",
                "browser_download_url": "https://github.com/Zeyafix/zeex/releases/download/v0.2.0/ZeEx-0.2.0-android-arm.apk.sha256",
                "size": 96_u64
            }
        ]
    })
    .to_string();

    let server = spawn_release_fixture(fixture)?;
    let url = format!("http://{}/releases/latest", server.addr);

    let (ok, available) = run_cli_json(&[
        "--json",
        "update-check",
        "--platform",
        "android",
        "--current-version",
        "0.1.0",
        "--releases-url",
        &url,
        "--allow-insecure-local-http",
    ])?;
    assert!(ok, "update-check available failed: {available}");
    assert_eq!(
        available.pointer("/data/status").and_then(Value::as_str),
        Some("update_available")
    );
    assert_eq!(
        available
            .pointer("/data/release/version")
            .and_then(Value::as_str),
        Some("0.2.0")
    );
    assert_eq!(
        available
            .pointer("/data/release/changelog/sections/0/title")
            .and_then(Value::as_str),
        Some("Fixed")
    );

    let (ok, up_to_date) = run_cli_json(&[
        "--json",
        "update-check",
        "--platform",
        "android",
        "--current-version",
        "0.2.0",
        "--releases-url",
        &url,
        "--allow-insecure-local-http",
    ])?;
    assert!(ok, "update-check up_to_date failed: {up_to_date}");
    assert_eq!(
        up_to_date.pointer("/data/status").and_then(Value::as_str),
        Some("up_to_date")
    );

    let (ok, downgrade) = run_cli_json(&[
        "--json",
        "update-check",
        "--platform",
        "android",
        "--current-version",
        "0.3.0",
        "--releases-url",
        &url,
        "--allow-insecure-local-http",
    ])?;
    assert!(ok, "update-check downgrade failed: {downgrade}");
    assert_eq!(
        downgrade.pointer("/data/status").and_then(Value::as_str),
        Some("downgrade_blocked")
    );

    drop(server);
    Ok(())
}
