use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::{VERSION, dispatch};

static TRANSFER_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TransferTempDir {
    path: PathBuf,
}

impl TransferTempDir {
    fn create(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .ok_or("missing workspace root")?
            .to_path_buf();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let seq = TRANSFER_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = root.join("temp").join(format!(
            "zeex-android-transfer-{label}-{}-{nanos}-{seq}",
            process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for TransferTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn bridge_start_transfer_progress_and_cancel_run_asynchronously_without_blocking()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = super::tests::BRIDGE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let temp = TransferTempDir::create("bridge-transfer")?;
    let state = temp.path.join("state");
    let storage = temp.path.join("storage");
    fs::create_dir_all(&state)?;
    fs::create_dir_all(storage.join("src"))?;
    fs::create_dir_all(storage.join("dst"))?;
    fs::write(storage.join("src/a.txt"), b"android-copy-a")?;
    fs::write(
        storage.join("src/large.bin"),
        vec![0x6B_u8; 48 * 1024 * 1024],
    )?;

    let open = serde_json::to_vec(&json!({
        "op": "open",
        "state": state,
        "storage": storage,
    }))?;
    assert_eq!(
        dispatch(VERSION, &open)?.get("version"),
        Some(&json!(VERSION))
    );

    let clip = serde_json::to_vec(&json!({
        "op": "command",
        "command": {
            "type": "set_clipboard",
            "sessionId": "android-main",
            "mode": "copy",
            "paths": ["src/a.txt", "src/large.bin"]
        }
    }))?;
    assert_eq!(
        dispatch(VERSION, &clip)?.get("type"),
        Some(&json!("clipboard_updated"))
    );

    let start = serde_json::to_vec(&json!({
        "op": "command",
        "command": {
            "type": "start_transfer",
            "sessionId": "android-main",
            "source": { "kind": "clipboard" },
            "destinationDir": "dst",
            "conflictResolution": null
        }
    }))?;
    let started = dispatch(VERSION, &start)?;
    assert_eq!(started.get("type"), Some(&json!("transfer_started")));
    let transfer_id = started
        .pointer("/progress/transferId")
        .and_then(Value::as_str)
        .ok_or("missing transferId")?
        .to_owned();

    let cancel = serde_json::to_vec(&json!({
        "op": "cancel_transfer",
        "transferId": transfer_id
    }))?;
    let cancel_reply = dispatch(VERSION, &cancel)?;
    let did_cancel = cancel_reply
        .get("cancelled")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let deadline = Instant::now() + Duration::from_secs(10);
    let final_result = loop {
        let poll = serde_json::to_vec(&json!({
            "op": "transfer_progress",
            "transferId": transfer_id
        }))?;
        let polled = dispatch(VERSION, &poll)?;
        let status = polled
            .pointer("/progress/status")
            .and_then(Value::as_str)
            .unwrap_or("");
        if matches!(status, "completed" | "cancelled" | "failed")
            && let Some(result) = polled.get("result")
            && !result.is_null()
        {
            break result.clone();
        }
        assert!(Instant::now() < deadline, "bridge transfer did not finish");
        std::thread::sleep(Duration::from_millis(20));
    };

    if did_cancel {
        assert_eq!(final_result.get("type"), Some(&json!("transfer_cancelled")));
        assert!(!storage.join("dst/a.txt").exists());
        assert!(!storage.join("dst/large.bin").exists());
    } else {
        assert_eq!(final_result.get("type"), Some(&json!("transfer_completed")));
    }

    let _ = dispatch(VERSION, br#"{"op":"close"}"#)?;
    Ok(())
}
