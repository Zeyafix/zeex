use std::fs;
use std::net::{IpAddr, Ipv4Addr};

use serde_json::Value;
use zeex_server::server::PcAccessServer;
use zeex_server::transport::NetworkIdentity;

use crate::support::{TempTestDir, TestResult, data_str, run_session_script};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scripted_downloads_cancel_retry_and_continue_without_leaking_tokens() -> TestResult {
    let state = TempTestDir::create("download-state")?;
    let storage = TempTestDir::create("download-files")?;
    let local = TempTestDir::create("download-client")?;
    fs::write(storage.path().join("file"), b"0123456789")?;
    let server = PcAccessServer::with_state_and_storage_dir(state.path(), storage.path())?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:download",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, 15))],
        )?)
        .await?;
    let port = server.local_addr().await.ok_or("no listener")?.port();
    let commands = [
        r#"{"type":"download_file","path":"file","destination":"discard"}"#,
        r#"{"type":"cancel_download"}"#,
        r#"{"type":"download_file","path":"file","destination":"saved","offset":3}"#,
        r#"{"type":"download_folder","path":"","destination":"all.zip"}"#,
        r#"{"type":"session","action":{"type":"get_snapshot"}}"#,
    ];
    let output =
        run_session_script(&server, port, None, &commands, Some(local.path()), None).await?;
    assert!(output.status.success(), "{}", output.trailing_stderr);
    assert_eq!(output.trailing_stderr, "");
    assert!(!output.stdout.contains("zx_dl_"));
    assert!(!output.stdout.contains("bearerToken"));
    let results = output
        .stdout
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let kinds = results
        .iter()
        .filter_map(|v| data_str(v, "type"))
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            "download_cancelled",
            "download_progress",
            "file_downloaded",
            "download_progress",
            "folder_downloaded",
            "session_state"
        ]
    );
    assert_eq!(
        results
            .get(2)
            .and_then(|v| v.pointer("/data/progress/receivedBytes"))
            .and_then(Value::as_u64),
        Some(7)
    );
    assert_eq!(fs::read(local.path().join("saved"))?, b"3456789");
    assert!(fs::read(local.path().join("all.zip"))?.starts_with(b"PK\x03\x04"));
    assert!(!local.path().join("discard").exists());
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scripted_uploads_require_read_access_and_round_trip_in_one_session() -> TestResult {
    let state = TempTestDir::create("upload-state")?;
    let storage = TempTestDir::create("upload-phone")?;
    let local = TempTestDir::create("upload-pc")?;
    fs::write(storage.path().join("file"), b"original")?;
    fs::write(local.path().join("source"), b"from PC")?;
    let server = PcAccessServer::with_state_and_storage_dir(state.path(), storage.path())?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:upload",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, 15))],
        )?)
        .await?;
    let port = server.local_addr().await.ok_or("no listener")?.port();
    let commands = [
        r#"{"type":"upload_file","path":"source","destination":"discard"}"#,
        r#"{"type":"cancel_upload"}"#,
        r#"{"type":"upload_file","path":"source","destination":"file","onConflict":"rename"}"#,
        r#"{"type":"download_file","path":"file (1)","destination":"copy"}"#,
    ];
    let root = Some(local.path());
    let denied = run_session_script(&server, port, None, &commands, root, None).await?;
    assert_eq!(denied.status.code(), Some(1));
    assert_eq!(
        data_str(&serde_json::from_str(&denied.trailing_stderr)?, "code"),
        Some("missing_upload_root")
    );
    let output = run_session_script(&server, port, None, &commands, root, root).await?;
    assert!(output.status.success(), "{}", output.trailing_stderr);
    assert_eq!(output.trailing_stderr, "");
    let results = output
        .stdout
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let kinds = results
        .iter()
        .filter_map(|v| data_str(v, "type"))
        .filter(|kind| *kind != "session_update")
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            "upload_cancelled",
            "upload_progress",
            "upload_finished",
            "download_progress",
            "file_downloaded"
        ]
    );
    assert!(
        results
            .iter()
            .any(|v| v.pointer("/data/outcome/path").and_then(Value::as_str) == Some("file (1)"))
    );
    assert_eq!(fs::read(local.path().join("copy"))?, b"from PC");
    assert_eq!(fs::read(storage.path().join("file"))?, b"original");
    assert!(!storage.path().join("discard").exists());
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scripted_folder_and_batch_uploads_handle_conflicts_and_cancel() -> TestResult {
    let state = TempTestDir::create("folder-upload-state")?;
    let storage = TempTestDir::create("folder-upload-phone")?;
    let local = TempTestDir::create("folder-upload-pc")?;
    fs::create_dir_all(storage.path().join("docs/sub"))?;
    fs::write(storage.path().join("docs/a.txt"), b"phone-a")?;
    fs::write(storage.path().join("docs/sub/old.txt"), b"phone-sub")?;
    fs::create_dir_all(local.path().join("pack/empty"))?;
    fs::write(local.path().join("pack/note.txt"), b"pc-pack")?;
    fs::write(local.path().join("a.txt"), b"pc-a")?;
    fs::create_dir_all(local.path().join("sub"))?;
    fs::write(local.path().join("sub/new.txt"), b"pc-sub")?;
    let server = PcAccessServer::with_state_and_storage_dir(state.path(), storage.path())?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:folder-upload",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, 17))],
        )?)
        .await?;
    let port = server.local_addr().await.ok_or("no listener")?.port();
    let commands = [
        r#"{"type":"upload_folder","path":"pack","destination":"discard"}"#,
        r#"{"type":"cancel_upload"}"#,
        r#"{"type":"upload_folder","path":"pack","destination":"docs/sub","onConflict":"overwrite"}"#,
        r#"{"type":"upload_entries","sources":["a.txt","sub"],"destinationDir":"docs","conflictResolution":{"policy":"rename","applyToAll":true}}"#,
        r#"{"type":"upload_entries","sources":["a.txt","sub"],"destinationDir":"docs"}"#,
        r#"{"type":"download_folder","path":"docs","destination":"docs.zip"}"#,
    ];
    let root = Some(local.path());
    let output = run_session_script(&server, port, None, &commands, root, root).await?;
    assert!(output.status.success(), "{}", output.trailing_stderr);
    assert_eq!(output.trailing_stderr, "");
    assert!(!output.stdout.contains("bearerToken") && !output.stdout.contains("zx_dl_"));
    let results = output
        .stdout
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let finished: Vec<&Value> = results
        .iter()
        .filter(|v| {
            matches!(
                data_str(v, "type"),
                Some(
                    "upload_cancelled"
                        | "upload_finished"
                        | "uploads_finished"
                        | "folder_downloaded"
                )
            )
        })
        .collect();
    let kinds: Vec<_> = finished
        .iter()
        .filter_map(|v| data_str(v, "type"))
        .collect();
    assert_eq!(
        kinds,
        [
            "upload_cancelled",
            "upload_finished",
            "uploads_finished",
            "uploads_finished",
            "folder_downloaded"
        ]
    );
    let ptr = |i: usize, p: &str| {
        finished
            .get(i)
            .and_then(|v| v.pointer(p))
            .and_then(Value::as_str)
    };
    assert!(ptr(1, "/data/outcome/overwrittenTrashItemId").is_some());
    assert_eq!(ptr(2, "/data/outcome/appliedToAllPolicy"), Some("rename"));
    assert_eq!(ptr(3, "/data/outcome/status"), Some("conflict_required"));
    assert_eq!(
        fs::read(storage.path().join("docs/sub/note.txt"))?,
        b"pc-pack"
    );
    assert!(storage.path().join("docs/sub/empty").is_dir());
    assert_eq!(fs::read(storage.path().join("docs/a (1).txt"))?, b"pc-a");
    assert_eq!(
        fs::read(storage.path().join("docs/sub (1)/new.txt"))?,
        b"pc-sub"
    );
    assert!(!storage.path().join("discard").exists());
    assert!(fs::read(local.path().join("docs.zip"))?.starts_with(b"PK\x03\x04"));
    server.disable().await;
    Ok(())
}
