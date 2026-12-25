use std::fs;

use serde_json::Value;
use zeex_client::{Client, RemoteFailure};
use zeex_core::{CoreCommand, CoreEvent, OpenedTextDocument, SessionId, StorageRoot, ZeexError};
use zeex_server::server::PcAccessServer;

use crate::support::{
    CliSession, TestResult, assert_cli_command_rejected, pair_windows_client_via_qr,
    start_tls_server,
};

async fn verify_cross_client_hidden_listing(
    server: &PcAccessServer,
    phone_id: &SessionId,
    windows: &Client,
    cli: &mut CliSession,
) -> TestResult {
    let phone_tab = server
        .with_runtime(|runtime| {
            Ok::<_, ZeexError>(runtime.sessions().session_snapshot(phone_id)?.active_tab_id)
        })
        .await?;
    let CoreEvent::DirectoryListed {
        entries: phone_entries,
        ..
    } = server
        .execute_phone_command(CoreCommand::ListDirectory {
            session_id: phone_id.clone(),
            tab_id: phone_tab,
            path: String::new(),
        })
        .await?
    else {
        return Err("expected phone root listing".into());
    };
    let win_tab = server
        .with_runtime(|runtime| {
            Ok::<_, ZeexError>(
                runtime
                    .sessions()
                    .session_snapshot(windows.session_id())?
                    .active_tab_id,
            )
        })
        .await?;
    let CoreEvent::DirectoryListed {
        entries: win_entries,
        ..
    } = windows
        .execute(&CoreCommand::ListDirectory {
            session_id: windows.session_id().clone(),
            tab_id: win_tab,
            path: String::new(),
        })
        .await?
    else {
        return Err("expected windows root listing".into());
    };
    let cli_snap = cli
        .send_and_recv(r#"{"type":"session","action":{"type":"get_snapshot"}}"#)
        .await?;
    let cli_tab = cli_snap
        .pointer("/data/snapshot/activeTabId")
        .and_then(Value::as_str)
        .ok_or("missing cli active tab")?;
    let cli_list = cli
        .send_and_recv(&format!(
            r#"{{"type":"list_directory","tabId":"{cli_tab}","path":""}}"#
        ))
        .await?;
    let cli_names: Vec<&str> = cli_list
        .pointer("/data/entries")
        .and_then(Value::as_array)
        .ok_or("missing cli entries")?
        .iter()
        .filter_map(|item| item.get("name").and_then(Value::as_str))
        .collect();
    let phone_names: Vec<&str> = phone_entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    let win_names: Vec<&str> = win_entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(phone_names, win_names);
    assert_eq!(phone_names, cli_names);
    for required in [".nomedia", ".zeex-temp", ".zeex-trash"] {
        assert!(phone_names.contains(&required), "missing {required}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hidden_and_read_only_critical_paths_match_across_phone_windows_and_cli() -> TestResult {
    let (dir, server, url, pin, phone_id) = start_tls_server("hidden-readonly").await?;
    let storage = dir.path().join("storage");
    let pc_local = dir.path().join("pc-local");
    fs::create_dir(&pc_local)?;
    fs::write(storage.join(".nomedia"), b"")?;
    fs::create_dir_all(storage.join(".zeex-temp"))?;
    fs::write(storage.join(".zeex-temp/note.txt"), b"internal-note")?;
    fs::write(storage.join("temp-trash.txt"), b"bye")?;
    server
        .execute_phone_command(CoreCommand::MoveToTrash {
            session_id: phone_id.clone(),
            paths: vec!["temp-trash.txt".into()],
        })
        .await?;

    let windows = pair_windows_client_via_qr(&server, &url, &phone_id).await?;
    let mut cli = CliSession::spawn_and_approve(
        &server,
        &phone_id,
        &url,
        Some(&pin),
        Some(&pc_local),
        Some(&pc_local),
    )
    .await?;

    verify_cross_client_hidden_listing(&server, &phone_id, &windows, &mut cli).await?;

    assert!(matches!(
        server
            .execute_phone_command(CoreCommand::CreateFile {
                session_id: phone_id.clone(),
                path: ".zeex-temp/blocked.txt".into(),
            })
            .await,
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    assert!(matches!(
        windows
            .execute(&CoreCommand::MoveToTrash {
                session_id: windows.session_id().clone(),
                paths: vec![".zeex-trash".into()],
            })
            .await,
        Err(RemoteFailure::Core(ZeexError::ReadOnlyPath { .. }))
    ));
    assert_cli_command_rejected(
        &server,
        &phone_id,
        &url,
        &pin,
        r#"{"type":"create_file","path":".zeex-temp/cli-blocked.txt"}"#,
        Some(&pc_local),
        "read_only_path",
    )
    .await?;

    let CoreEvent::TextDocumentOpened {
        outcome: OpenedTextDocument::ReadOnlyProtected { document, .. },
        ..
    } = windows
        .execute(&CoreCommand::OpenTextDocument {
            session_id: windows.session_id().clone(),
            path: ".zeex-temp/note.txt".into(),
            max_editable_bytes: None,
            window_bytes: None,
        })
        .await?
    else {
        return Err("expected ReadOnlyProtected text outcome".into());
    };
    assert!(document.readonly);

    let win_local = StorageRoot::new(&pc_local)?;
    windows
        .download_file(
            ".zeex-temp/note.txt",
            &win_local,
            "copied-note.txt",
            None,
            |_| Ok(()),
        )
        .await?;
    assert_eq!(
        fs::read(pc_local.join("copied-note.txt"))?,
        b"internal-note"
    );

    windows
        .execute(&CoreCommand::RenameEntry {
            session_id: windows.session_id().clone(),
            from_path: ".nomedia".into(),
            to_path: ".nomedia-renamed".into(),
        })
        .await?;
    assert!(storage.join(".nomedia-renamed").is_file());

    let _ = cli.send(r#"{"type":"disconnect"}"#);
    let _ = cli.finish_async().await?;
    windows.disconnect().await;
    server.disable().await;
    Ok(())
}
