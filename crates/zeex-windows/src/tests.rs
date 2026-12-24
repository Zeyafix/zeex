use super::connection::{
    Connection, FolderUpdate, Input, Pairing, TextOpenUpdate, TransportMode, Update,
};
use super::qr::QrCode;
use std::{
    fs,
    net::{Ipv4Addr, TcpListener},
    path::PathBuf,
    time::Duration,
};
use zeex_core::{
    ConflictPolicy, ConflictResolution, CoreCommand, CoreEvent, CoreRuntime, FolderContextAction,
    RotationDirection, SelectionContextAction, SessionAction, SessionId, TextDocumentSaveMode,
    TransportSecurityMode,
};
use zeex_server::{
    auth::QrPairingPayload,
    server::{PcAccessCoordinator, PcAccessServer},
    transport::NetworkIdentity,
};
use zeex_ui::FolderWindow;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) struct Root(pub(super) PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) async fn issue_code(server: &PcAccessServer) -> Result<String> {
    let CoreEvent::PcPairingCodeIssued { pairing_code, .. } = server
        .execute_phone_command(CoreCommand::IssuePcPairingCode {
            session_id: SessionId::new("phone")?,
        })
        .await?
    else {
        return Err("missing code".into());
    };
    Ok(pairing_code.code)
}

pub(super) async fn fixture(name: &str) -> Result<(Root, PcAccessServer, Pairing)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../temp")
        .join(format!("windows-{name}-{}", std::process::id()));
    fs::create_dir_all(root.parent().ok_or("missing temp")?)?;
    fs::create_dir(&root)?;
    let root = Root(root);
    let storage = root.0.join("storage");
    fs::create_dir(&storage)?;
    fs::create_dir(storage.join("Documents"))?;
    for n in 0..300 {
        fs::write(storage.join(format!("Заявка-{n:03}.txt")), "draft")?;
    }
    let server = PcAccessServer::new(
        PcAccessCoordinator::with_state_dir(root.0.join("state"))?,
        CoreRuntime::open(&storage)?,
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
    let code = issue_code(&server).await?;
    let pair = Pairing::with_code(
        format!(
            "https://{}",
            server.local_addr().await.ok_or("missing endpoint")?
        ),
        server
            .leaf_sha256_fingerprint()
            .await
            .ok_or("missing fingerprint")?,
        code,
    );
    Ok((root, server, pair))
}

fn next(client: &Connection) -> Result<Update> {
    Ok(client.updates.recv_timeout(Duration::from_secs(10))?)
}

fn folder_update(client: &Connection) -> Result<FolderUpdate> {
    loop {
        match next(client)? {
            Update::Folder(data) => return Ok(*data),
            Update::Connected(_)
            | Update::Notice(_)
            | Update::TransferProgress { .. }
            | Update::TransferFinished(_)
            | Update::UndoAvailable { .. } => {}
            Update::Trash(_) => return Err("unexpected trash update".into()),
            Update::Conflict(_) => return Err("unexpected conflict".into()),
            Update::QrChallenge(_) => return Err("unexpected qr challenge".into()),
            Update::TextOpened(_)
            | Update::TextWindow(_)
            | Update::TextSynced(_)
            | Update::TextRestored(_)
            | Update::TextSaved { .. }
            | Update::TextConflict { .. }
            | Update::TextError { .. }
            | Update::ImageLoaded(_)
            | Update::ImageError { .. } => return Err("unexpected editor update".into()),
            Update::Rejected => return Err("action rejected".into()),
            Update::Ended(message) => return Err(message.into()),
        }
    }
}

fn folder(client: &Connection) -> Result<FolderWindow> {
    Ok(folder_update(client)?.window)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_browses_the_live_phone_and_loses_access_on_revocation() -> Result {
    let (root, server, pair) = fixture("events").await?;
    let wrong = Connection::start(Pairing::with_code(
        pair.url.clone(),
        "00".repeat(32),
        "000000",
    ))?;
    let Update::Ended(wrong_message) = next(&wrong)? else {
        return Err("expected fingerprint rejection".into());
    };
    assert!(wrong_message.to_lowercase().contains("fingerprint"));
    wrong.close();
    let client = Connection::start(pair)?;
    let first = folder(&client)?;
    assert_eq!(first.total, 301);
    assert_eq!(first.rows.len(), 96);
    assert_eq!(first.actions.selection_actions, Vec::new());
    assert!(
        first
            .actions
            .folder_actions
            .contains(&FolderContextAction::CreateFile)
    );
    let documents = first.rows.first().ok_or("missing documents")?.clone();
    assert_eq!(documents.name, "Documents");
    client.input.try_send(Input::Scroll(280, 16))?;
    let tail = folder(&client)?;
    assert_eq!(tail.offset, 264);
    assert_eq!(tail.rows.len(), 37);
    client.input.try_send(Input::Action(documents.toggle()))?;
    let selected_update = folder_update(&client)?;
    assert!(!selected_update.revision_changed);
    assert!(selected_update.scroll_to.is_none());
    let selected = selected_update.window;
    assert_eq!(selected.revision, tail.revision);
    assert_eq!(selected.offset, tail.offset);
    assert_eq!(selected.selected, 1);
    assert!(
        selected
            .actions
            .selection_actions
            .contains(&SelectionContextAction::Rename)
    );
    client.input.try_send(Input::Action(FolderWindow::back()))?;
    let cleared = folder(&client)?;
    assert_eq!(cleared.selected, 0);
    assert_eq!(cleared.actions.selection_actions, Vec::new());

    for n in 20..300 {
        fs::remove_file(root.0.join("storage").join(format!("Заявка-{n:03}.txt")))?;
    }
    server
        .execute_phone_command(CoreCommand::CreateFile {
            session_id: SessionId::new("phone")?,
            path: "after-shrink.txt".into(),
        })
        .await?;
    let shrunk_update = folder_update(&client)?;
    assert!(shrunk_update.revision_changed);
    assert!(shrunk_update.scroll_to.is_none());
    let shrunk = shrunk_update.window;
    assert_eq!(shrunk.total, 22);
    assert_eq!(shrunk.offset, 0);

    client.input.try_send(Input::Action(documents.activate()))?;
    assert_eq!(folder(&client)?.total, 0);
    server
        .execute_phone_command(CoreCommand::CreateFile {
            session_id: SessionId::new("phone")?,
            path: "Documents/note.txt".into(),
        })
        .await?;
    let changed = folder(&client)?;
    assert_eq!(changed.rows.first().ok_or("missing edit")?.name, "note.txt");
    client
        .input
        .try_send(Input::Action(zeex_core::SessionAction::NavigateTo {
            path: "missing".into(),
        }))?;
    assert!(matches!(next(&client)?, Update::Rejected));
    assert_eq!(folder(&client)?.path, "Documents");
    server.disable().await;
    assert!(matches!(next(&client)?, Update::Ended(_)));
    client.close();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tabs_keep_the_connection_and_restore_independent_selection_and_scroll() -> Result {
    use zeex_ui::NavigationAction as Nav;
    let (_root, server, pair) = fixture("tabs").await?;
    let client = Connection::start(pair)?;
    let initial = folder_update(&client)?;
    let original = initial.navigation.active;
    let docs = initial.window.rows.first().ok_or("Documents")?;
    client.input.try_send(Input::Action(docs.toggle()))?;
    assert_eq!(folder(&client)?.selected, 1);
    let act = |action, first| -> Result<FolderUpdate> {
        client.input.try_send(Input::Navigate(action, first))?;
        folder_update(&client)
    };
    let second = act(Nav::New, 123)?;
    assert_eq!(second.navigation.tabs.len(), 2);
    assert_eq!(second.window.selected, 0);
    assert_eq!(second.first, 0);
    client.input.try_send(Input::Action(docs.activate()))?;
    let inner = folder_update(&client)?;
    assert_eq!(
        inner.navigation.breadcrumbs,
        ["Internal storage", "Documents"]
    );
    let returned = act(
        Nav::Switch {
            id: original.clone(),
        },
        0,
    )?;
    assert_eq!(returned.first, 123);
    assert_eq!(returned.window.selected, 1);
    assert_eq!(act(Nav::Next, 123)?.window.path, "Documents");
    let closed = act(
        Nav::Close {
            id: second.navigation.active,
        },
        0,
    )?;
    assert_eq!(closed.navigation.active, original);
    assert!(closed.navigation.can_restore);
    let restored = act(Nav::Restore, 123)?;
    assert_eq!(restored.window.path, "Documents");
    assert!(!restored.navigation.can_restore);
    assert_eq!(act(Nav::Breadcrumb { index: 0 }, 0)?.window.path, "");
    assert_eq!(act(Nav::Previous, 0)?.window.selected, 1);
    act(Nav::Close { id: original }, 123)?;
    let last = act(
        Nav::Close {
            id: restored.navigation.active,
        },
        0,
    )?;
    assert_eq!(last.navigation.tabs.len(), 1);
    assert_eq!(last.window.path, "");
    assert_eq!(act(Nav::Restore, 0)?.navigation.tabs.len(), 2);
    let phone = server
        .with_runtime(|runtime| {
            runtime
                .sessions()
                .session_snapshot(&SessionId::new("phone")?)
        })
        .await?;
    assert_eq!(phone.tabs.len(), 1);
    client.close();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn qr_pairing_approves_rejects_cancels_and_requires_fresh_confirmation() -> Result {
    let (_root, server, pair) = fixture("qr").await?;
    let qr_client =
        Connection::start(Pairing::with_qr(pair.url.clone(), pair.fingerprint.clone()))?;
    let Update::QrChallenge(display) = next(&qr_client)? else {
        return Err("expected qr challenge".into());
    };
    assert_eq!(display.transport, TransportMode::Https);
    assert!(display.transport.label().contains("HTTPS"));
    assert!(TransportMode::TrustedHttp.label().contains("Trusted HTTP"));
    assert!(TransportMode::Invalid.label().contains("https://"));
    assert!(display.expires_at_unix_secs > 0);
    assert!(QrCode::encode(display.payload.as_bytes()).is_some());
    let parsed = QrPairingPayload::parse(&display.payload)?;
    server
        .execute_phone_command(CoreCommand::ApprovePcQrPairing {
            session_id: SessionId::new("phone")?,
            challenge_id: parsed.challenge_id,
            verification_nonce: parsed.verification_nonce,
            client_label: None,
        })
        .await?;
    let loaded = folder(&qr_client)?;
    assert_eq!(loaded.total, 301);
    qr_client.close();

    let rejected = Connection::start(Pairing::with_qr(pair.url.clone(), pair.fingerprint.clone()))?;
    let Update::QrChallenge(rejected_display) = next(&rejected)? else {
        return Err("expected second qr challenge".into());
    };
    let rejected_payload = QrPairingPayload::parse(&rejected_display.payload)?;
    server
        .execute_phone_command(CoreCommand::RejectPcQrPairing {
            session_id: SessionId::new("phone")?,
            challenge_id: rejected_payload.challenge_id,
        })
        .await?;
    let Update::Ended(reason) = next(&rejected)? else {
        return Err("expected rejection".into());
    };
    assert!(reason.to_lowercase().contains("rejected"));
    rejected.close();

    let cancelled = Connection::start(Pairing::with_qr(pair.url, pair.fingerprint))?;
    assert!(matches!(next(&cancelled)?, Update::QrChallenge(_)));
    cancelled.close();
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trusted_http_reset_ends_session_and_reconnecting_requires_fresh_code() -> Result {
    let (_root, server, pair) = fixture("http-reset").await?;

    let bad_code = Connection::start(Pairing::with_code(
        pair.url.clone(),
        pair.fingerprint.clone(),
        "999999",
    ))?;
    let Update::Ended(bad_reason) = next(&bad_code)? else {
        return Err("expected invalid code rejection".into());
    };
    assert!(bad_reason.to_lowercase().contains("code"));
    bad_code.close();

    let first_code = issue_code(&server).await?;
    let first = Connection::start(Pairing::with_code(
        pair.url.clone(),
        pair.fingerprint.clone(),
        first_code.clone(),
    ))?;
    assert_eq!(folder(&first)?.total, 301);
    first.close();

    let reused = Connection::start(Pairing::with_code(
        pair.url.clone(),
        pair.fingerprint.clone(),
        first_code,
    ))?;
    assert!(matches!(next(&reused)?, Update::Ended(_)));
    reused.close();

    let mut http_settings = server.settings().await;
    http_settings.security_mode = TransportSecurityMode::HttpTrustedNetwork;
    http_settings.allow_http_override_acknowledged = true;
    server
        .execute_phone_command(CoreCommand::UpdatePcAccessTransport {
            session_id: SessionId::new("phone")?,
            settings: http_settings,
        })
        .await?;
    let http_addr = server.local_addr().await.ok_or("missing http endpoint")?;
    let http_code = issue_code(&server).await?;
    let http_client = Connection::start(Pairing::with_code(
        format!("http://{http_addr}"),
        "",
        http_code,
    ))?;
    assert_eq!(folder(&http_client)?.total, 301);

    server
        .execute_phone_command(CoreCommand::ResetPcAccessTransport {
            session_id: SessionId::new("phone")?,
        })
        .await?;
    assert!(matches!(next(&http_client)?, Update::Ended(_)));
    http_client.close();

    let tls_addr = server.local_addr().await.ok_or("missing https endpoint")?;
    let tls_fp = server
        .leaf_sha256_fingerprint()
        .await
        .ok_or("missing fingerprint")?;
    let fresh_code = issue_code(&server).await?;
    let reconnected = Connection::start(Pairing::with_code(
        format!("https://{tls_addr}"),
        tls_fp,
        fresh_code,
    ))?;
    assert_eq!(folder(&reconnected)?.total, 301);
    reconnected.close();
    server.disable().await;
    Ok(())
}

fn verify_overwrite_and_trash_cycle(client: &Connection) -> Result {
    client.input.try_send(Input::Paste)?;
    assert!(matches!(next(client)?, Update::Conflict(_)));
    client
        .input
        .try_send(Input::ResolveConflict(ConflictResolution {
            policy: ConflictPolicy::Overwrite,
            apply_to_all: false,
        }))?;
    let mut saw_undo = false;
    loop {
        match next(client)? {
            Update::UndoAvailable { message, item_ids } => {
                assert_ne!(message, "");
                assert_eq!(item_ids.len(), 1);
                saw_undo = true;
            }
            Update::Folder(_) => break,
            _ => {}
        }
    }
    assert!(saw_undo);

    client
        .input
        .try_send(Input::Action(SessionAction::NavigateUp))?;
    assert_eq!(folder(client)?.total, 5);
    client
        .input
        .try_send(Input::Action(SessionAction::SelectOnly {
            path: "Work/note.txt".into(),
        }))?;
    let _ = folder(client)?;

    client.input.try_send(Input::DeleteSelected)?;
    let mut deleted_ids = Vec::new();
    loop {
        match next(client)? {
            Update::UndoAvailable { item_ids, .. } => deleted_ids = item_ids,
            Update::Folder(data) => {
                assert_eq!(data.window.total, 4);
                break;
            }
            _ => {}
        }
    }
    assert_eq!(deleted_ids.len(), 1);

    client.input.try_send(Input::ListTrash)?;
    let Update::Trash(items) = next(client)? else {
        return Err("expected trash list".into());
    };
    assert_eq!(items.len(), 2);
    let permanent_id = items
        .iter()
        .find(|item| !deleted_ids.contains(&item.id))
        .ok_or("missing overwritten trash item")?
        .id
        .clone();

    client.input.try_send(Input::RestoreTrash(deleted_ids))?;
    loop {
        match next(client)? {
            Update::Folder(data) => {
                assert_eq!(data.window.total, 5);
                break;
            }
            Update::Trash(_) => {}
            Update::Notice(msg) => assert_ne!(msg, ""),
            _ => return Err("unexpected restore event".into()),
        }
    }

    client
        .input
        .try_send(Input::DeleteTrashPermanent(permanent_id))?;
    loop {
        match next(client)? {
            Update::Trash(after_delete) => {
                assert_eq!(after_delete.len(), 0);
                break;
            }
            Update::Notice(msg) => assert_ne!(msg, ""),
            _ => return Err("unexpected permanent delete response".into()),
        }
    }

    client.input.try_send(Input::EmptyTrash)?;
    loop {
        match next(client)? {
            Update::Trash(after_empty) => {
                assert_eq!(after_empty.len(), 0);
                break;
            }
            Update::Notice(msg) => assert_ne!(msg, ""),
            _ => return Err("unexpected empty trash response".into()),
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_operations_conflicts_cancel_clipboard_and_trash_roundtrip() -> Result {
    let (_root, server, pair) = fixture("ops").await?;
    let client = Connection::start(pair)?;
    let _ = folder(&client)?;

    client.input.try_send(Input::CreateFolder("Work".into()))?;
    let _ = folder(&client)?;
    client
        .input
        .try_send(Input::Action(SessionAction::NavigateTo {
            path: "Work".into(),
        }))?;
    assert_eq!(folder(&client)?.total, 0);

    for name in ["alpha.txt", "beta.txt", "gamma.txt"] {
        client.input.try_send(Input::CreateFile(name.into()))?;
        let _ = folder(&client)?;
    }

    client.input.try_send(Input::SelectRange(0, 2))?;
    let ranged = folder_update(&client)?;
    assert_eq!(ranged.window.selected, 3);
    assert_eq!(ranged.toolbar.selected_paths.len(), 3);

    client
        .input
        .try_send(Input::Action(SessionAction::SelectOnly {
            path: "Work/alpha.txt".into(),
        }))?;
    let _ = folder(&client)?;
    client.input.try_send(Input::Rename {
        from_path: "Work/alpha.txt".into(),
        new_name: "note.txt".into(),
    })?;
    let renamed = folder_update(&client)?;
    assert!(renamed.window.rows.iter().any(|r| r.name == "note.txt"));

    client
        .input
        .try_send(Input::Action(SessionAction::CopySelected))?;
    assert_eq!(folder_update(&client)?.toolbar.clipboard_count, 1);

    client.input.try_send(Input::ClearClipboard)?;
    assert_eq!(folder_update(&client)?.toolbar.clipboard_count, 0);

    client
        .input
        .try_send(Input::Action(SessionAction::CopySelected))?;
    let _ = folder(&client)?;

    client.input.try_send(Input::Paste)?;
    let Update::Conflict(conflict_one) = next(&client)? else {
        return Err("expected paste conflict".into());
    };
    assert_eq!(
        conflict_one.suggested_rename.as_deref(),
        Some("note (1).txt")
    );
    client.input.try_send(Input::CancelConflict)?;
    assert_eq!(folder(&client)?.total, 3);

    client.input.try_send(Input::Paste)?;
    assert!(matches!(next(&client)?, Update::Conflict(_)));
    client
        .input
        .try_send(Input::ResolveConflict(ConflictResolution {
            policy: ConflictPolicy::Rename,
            apply_to_all: false,
        }))?;
    assert_eq!(folder(&client)?.total, 4);

    client
        .input
        .try_send(Input::CreateFolder("Target".into()))?;
    let _ = folder(&client)?;
    client
        .input
        .try_send(Input::Action(SessionAction::NavigateTo {
            path: "Work/Target".into(),
        }))?;
    assert_eq!(folder(&client)?.total, 0);
    client
        .input
        .try_send(Input::CreateFile("note.txt".into()))?;
    let _ = folder(&client)?;

    verify_overwrite_and_trash_cycle(&client)?;
    client.close();
    server.disable().await;
    Ok(())
}

fn verify_downloads_and_cancel(
    client: &Connection,
    storage_dir: &std::path::Path,
    dl_dir: &std::path::Path,
    long_name: &str,
) -> Result {
    let dl_file = dl_dir.join("downloaded.txt");
    client.input.try_send(Input::DownloadEntry {
        remote_path: long_name.to_owned(),
        folder: false,
        local_destination: dl_file.clone(),
    })?;
    loop {
        match next(client)? {
            Update::TransferFinished(msg) => {
                assert!(msg.contains("Saved"));
                break;
            }
            Update::TransferProgress { .. } | Update::Folder(_) => {}
            _ => return Err("expected file download finish".into()),
        }
    }
    assert_eq!(fs::read(&dl_file)?, b"hello from windows long file");

    let dl_zip = dl_dir.join("Bundle.zip");
    client.input.try_send(Input::DownloadEntry {
        remote_path: "Bundle".into(),
        folder: true,
        local_destination: dl_zip.clone(),
    })?;
    loop {
        match next(client)? {
            Update::TransferFinished(msg) => {
                assert!(msg.contains("Saved"));
                break;
            }
            Update::TransferProgress { .. } | Update::Folder(_) => {}
            _ => return Err("expected zip download finish".into()),
        }
    }
    let zip_bytes = fs::read(&dl_zip)?;
    assert_eq!(zip_bytes.get(..4), Some(b"PK\x03\x04".as_slice()));

    fs::write(storage_dir.join("big.bin"), vec![0x5a_u8; 4 * 1024 * 1024])?;
    client.input.try_send(Input::DownloadEntry {
        remote_path: "big.bin".into(),
        folder: false,
        local_destination: dl_dir.join("cancelled.bin"),
    })?;
    client.cancel_active_transfer();
    loop {
        if let Update::TransferFinished(msg) = next(client)? {
            assert!(msg.contains("cancelled") || msg.contains("Saved"));
            break;
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uploads_downloads_streaming_zip_conflicts_cancellation_and_long_paths() -> Result {
    let (root, server, pair) = fixture("transfers").await?;
    let client = Connection::start(pair)?;
    let _ = folder(&client)?;

    let local_dir = root.0.join("local");
    fs::create_dir(&local_dir)?;
    let long_name = format!("{}.txt", "long_transfer_segment_".repeat(6));
    let long_file = local_dir.join(&long_name);
    fs::write(&long_file, b"hello from windows long file")?;
    let nested_dir = local_dir.join("Bundle");
    fs::create_dir(&nested_dir)?;
    fs::write(nested_dir.join("inside.txt"), b"nested folder payload")?;

    client
        .input
        .try_send(Input::UploadPaths(vec![long_file.clone(), nested_dir]))?;
    let mut saw_progress = false;
    let mut saw_finished = false;
    loop {
        match next(&client)? {
            Update::TransferProgress {
                label,
                done_bytes,
                total_bytes,
            } => {
                assert_ne!(label, "");
                assert!(total_bytes == 0 || done_bytes <= total_bytes);
                saw_progress = true;
            }
            Update::TransferFinished(msg) => {
                assert!(msg.contains("Uploaded 2"));
                saw_finished = true;
            }
            Update::Folder(_) if saw_finished => break,
            _ => {}
        }
    }
    assert!(saw_progress);
    assert!(root.0.join("storage").join(&long_name).is_file());
    assert!(root.0.join("storage/Bundle/inside.txt").is_file());

    client.input.try_send(Input::UploadPaths(vec![long_file]))?;
    loop {
        match next(&client)? {
            Update::Conflict(view) => {
                assert!(view.title.contains("Upload"));
                break;
            }
            Update::TransferProgress { .. } | Update::Folder(_) => {}
            _ => return Err("expected upload conflict".into()),
        }
    }
    client
        .input
        .try_send(Input::ResolveConflict(ConflictResolution {
            policy: ConflictPolicy::Rename,
            apply_to_all: true,
        }))?;
    loop {
        match next(&client)? {
            Update::TransferFinished(msg) => {
                assert!(msg.contains("Uploaded 1"));
                break;
            }
            Update::TransferProgress { .. } | Update::Folder(_) => {}
            _ => return Err("expected upload finish after rename".into()),
        }
    }
    let _ = folder(&client)?;

    let dl_dir = root.0.join("downloads");
    fs::create_dir(&dl_dir)?;
    verify_downloads_and_cancel(&client, &root.0.join("storage"), &dl_dir, &long_name)?;
    client.close();
    server.disable().await;
    Ok(())
}

pub(super) fn make_test_png(width: u32, height: u32) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xffff_ffff_u32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        !crc
    }
    fn adler32(bytes: &[u8]) -> u32 {
        const MOD: u32 = 65_521;
        let mut s1 = 1_u32;
        let mut s2 = 0_u32;
        for &byte in bytes {
            s1 = (s1 + u32::from(byte)) % MOD;
            s2 = (s2 + s1) % MOD;
        }
        (s2 << 16) | s1
    }
    fn push_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
        let len = u32::try_from(data.len()).unwrap_or(0);
        out.extend_from_slice(&len.to_be_bytes());
        let start = out.len();
        out.extend_from_slice(&kind);
        out.extend_from_slice(data);
        let checksum = crc32(out.get(start..).unwrap_or(&[]));
        out.extend_from_slice(&checksum.to_be_bytes());
    }
    let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_chunk(&mut out, *b"IHDR", &ihdr);
    let mut raw = Vec::new();
    for y in 0..height {
        raw.push(0);
        for x in 0..width {
            raw.push(u8::try_from((x * 45) % 256).unwrap_or(0));
            raw.push(u8::try_from((y * 70) % 256).unwrap_or(0));
            raw.push(160);
        }
    }
    let raw_len = u16::try_from(raw.len()).unwrap_or(0);
    let mut zlib = Vec::with_capacity(raw.len() + 11);
    zlib.extend_from_slice(&[0x78, 0x01, 0x01]);
    zlib.extend_from_slice(&raw_len.to_le_bytes());
    zlib.extend_from_slice(&(!raw_len).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    push_chunk(&mut out, *b"IDAT", &zlib);
    push_chunk(&mut out, *b"IEND", &[]);
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn text_editor_edits_undo_redo_saves_handles_conflicts_binary_and_oversized() -> Result {
    let (root, server, pair) = fixture("editors-text").await?;
    let storage = root.0.join("storage");
    fs::write(storage.join("notes.txt"), b"alpha\r\nbeta")?;
    fs::write(storage.join("binary.txt"), b"bad\0bytes")?;
    fs::write(storage.join("big.txt"), vec![b'x'; 2 * 1024 * 1024 + 64])?;

    let expected_url = pair.url.clone();
    let expected_fp = pair.fingerprint.clone();
    let client = Connection::start(pair)?;
    let Update::Connected(policy) = next(&client)? else {
        return Err("expected connected policy".into());
    };
    assert_eq!(policy.url, expected_url);
    assert_eq!(policy.transport, TransportMode::Https);
    assert_eq!(policy.fingerprint.as_deref(), Some(expected_fp.as_str()));
    assert_ne!(policy.session_id, "");
    let _ = folder(&client)?;

    client.input.try_send(Input::OpenText("notes.txt".into()))?;
    let doc_id = loop {
        if let Update::TextOpened(opened) = next(&client)? {
            let TextOpenUpdate::Editable {
                document_id,
                snapshot,
                meta,
            } = *opened
            else {
                return Err("expected editable text".into());
            };
            assert_eq!(meta.line_ending_label, "CRLF");
            assert_eq!(snapshot.content, "alpha\nbeta");
            break document_id;
        }
    };

    client.input.try_send(Input::UpdateText {
        document_id: doc_id.clone(),
        content: "alpha\nupdated".into(),
    })?;
    loop {
        if let Update::TextSynced(snap) = next(&client)? {
            assert!(snap.is_dirty);
            assert!(snap.can_undo);
            break;
        }
    }

    client.input.try_send(Input::UndoText(doc_id.clone()))?;
    loop {
        if let Update::TextRestored(snap) = next(&client)? {
            assert_eq!(snap.content, "alpha\nbeta");
            assert!(snap.can_redo);
            break;
        }
    }

    client.input.try_send(Input::RedoText(doc_id.clone()))?;
    loop {
        if let Update::TextRestored(snap) = next(&client)? {
            assert_eq!(snap.content, "alpha\nupdated");
            break;
        }
    }

    client.input.try_send(Input::SaveText {
        document_id: doc_id.clone(),
        mode: TextDocumentSaveMode::StrictRevision,
        close_after: false,
    })?;
    loop {
        if let Update::TextSaved {
            snapshot,
            close_after,
        } = next(&client)?
        {
            assert!(!snapshot.is_dirty);
            assert!(!close_after);
            break;
        }
    }
    assert_eq!(fs::read(storage.join("notes.txt"))?, b"alpha\r\nupdated");
    verify_text_conflict_overwrite(&client, &storage, &doc_id)?;
    client.input.try_send(Input::CloseText(doc_id))?;
    verify_binary_and_oversized_text(&client)?;

    client.close();
    server.disable().await;
    Ok(())
}

fn verify_text_conflict_overwrite(
    client: &Connection,
    storage: &std::path::Path,
    doc_id: &str,
) -> Result {
    fs::write(storage.join("notes.txt"), b"external\r\nedit")?;
    client.input.try_send(Input::UpdateText {
        document_id: doc_id.to_owned(),
        content: "pc\noverwrite".into(),
    })?;
    loop {
        if matches!(next(client)?, Update::TextSynced(_)) {
            break;
        }
    }
    client.input.try_send(Input::SaveText {
        document_id: doc_id.to_owned(),
        mode: TextDocumentSaveMode::StrictRevision,
        close_after: false,
    })?;
    loop {
        if let Update::TextConflict {
            document_id,
            deleted,
            close_after,
        } = next(client)?
        {
            assert_eq!(document_id, doc_id);
            assert!(!deleted);
            assert!(!close_after);
            break;
        }
    }
    client.input.try_send(Input::SaveText {
        document_id: doc_id.to_owned(),
        mode: TextDocumentSaveMode::ForceOverwrite,
        close_after: false,
    })?;
    loop {
        if matches!(next(client)?, Update::TextSaved { .. }) {
            break;
        }
    }
    assert_eq!(fs::read(storage.join("notes.txt"))?, b"pc\r\noverwrite");
    Ok(())
}

fn verify_binary_and_oversized_text(client: &Connection) -> Result {
    client
        .input
        .try_send(Input::OpenText("binary.txt".into()))?;
    loop {
        if let Update::TextError { file_name, message } = next(client)? {
            assert_eq!(file_name, "binary.txt");
            assert!(message.contains("binary"));
            break;
        }
    }

    client.input.try_send(Input::OpenText("big.txt".into()))?;
    let next_offset = loop {
        if let Update::TextOpened(opened) = next(client)? {
            let TextOpenUpdate::ReadOnly {
                document,
                window,
                meta,
            } = *opened
            else {
                return Err("expected oversized read-only".into());
            };
            assert_eq!(document.relative_path, "big.txt");
            assert!(meta.read_only_banner.is_some());
            assert!(window.has_more);
            break window.next_byte_offset;
        }
    };
    client.input.try_send(Input::ReadTextWindow {
        path: "big.txt".into(),
        offset_bytes: next_offset,
    })?;
    loop {
        if let Update::TextWindow(win) = next(client)? {
            assert_eq!(win.window.byte_offset, next_offset);
            assert!(win.window_label.starts_with("Showing "));
            break;
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn image_viewer_loads_previews_and_rotates_reversibly_with_autosave() -> Result {
    let (root, server, pair) = fixture("editors-image").await?;
    let storage = root.0.join("storage");
    fs::write(storage.join("diagram.png"), make_test_png(6, 4))?;

    let client = Connection::start(pair)?;
    let _ = folder(&client)?;

    client.input.try_send(Input::OpenImage {
        path: "diagram.png".into(),
        max_width: 800,
        max_height: 600,
    })?;
    loop {
        if let Update::ImageLoaded(view) = next(&client)? {
            assert_eq!(view.path, "diagram.png");
            assert_eq!(view.meta.file_name, "diagram.png");
            assert_eq!(view.width, 6);
            assert_eq!(view.height, 4);
            assert_eq!(view.rgba_bytes.len(), 6 * 4 * 4);
            break;
        }
    }

    client.input.try_send(Input::RotateImage {
        path: "diagram.png".into(),
        direction: RotationDirection::Right90,
        max_width: 800,
        max_height: 600,
    })?;
    loop {
        if let Update::ImageLoaded(view) = next(&client)? {
            assert_eq!(view.width, 4);
            assert_eq!(view.height, 6);
            assert!(view.notice.as_deref().is_some_and(|n| n.contains("right")));
            break;
        }
    }

    client.input.try_send(Input::RotateImage {
        path: "diagram.png".into(),
        direction: RotationDirection::Left90,
        max_width: 800,
        max_height: 600,
    })?;
    loop {
        if let Update::ImageLoaded(view) = next(&client)? {
            assert_eq!(view.width, 6);
            assert_eq!(view.height, 4);
            assert!(view.notice.as_deref().is_some_and(|n| n.contains("left")));
            break;
        }
    }

    client.input.try_send(Input::OpenImage {
        path: "missing.png".into(),
        max_width: 800,
        max_height: 600,
    })?;
    loop {
        if let Update::ImageError { file_name, message } = next(&client)? {
            assert_eq!(file_name, "missing.png");
            assert_ne!(message, "");
            break;
        }
    }

    fs::write(storage.join("corrupt.png"), b"not-a-png")?;
    client.input.try_send(Input::OpenImage {
        path: "corrupt.png".into(),
        max_width: 800,
        max_height: 600,
    })?;
    loop {
        if let Update::ImageError { file_name, message } = next(&client)? {
            assert_eq!(file_name, "corrupt.png");
            assert!(message.contains("damaged or unreadable"));
            break;
        }
    }

    client.close();
    server.disable().await;
    Ok(())
}
