use super::connection::{
    Connection, FolderUpdate, Input, Pairing, PairingFocusTarget, TextOpenUpdate, TransportMode,
    Update, validate_manual_address,
};
use super::qr::QrCode;
use std::{
    fs,
    net::{Ipv4Addr, TcpListener},
    path::PathBuf,
    time::{Duration, Instant},
};
use zeex_core::{
    ConflictPolicy, ConflictResolution, CoreCommand, CoreEvent, CoreRuntime, FolderContextAction,
    PendingPcPairingInfo, RotationDirection, SelectionContextAction, SessionAction, SessionId,
    TextDocumentSaveMode, TransportSecurityMode,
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

pub(super) async fn wait_pending_manual_pairing(
    server: &PcAccessServer,
) -> Result<PendingPcPairingInfo> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let CoreEvent::PendingPcPairingsListed { requests, .. } = server
            .execute_phone_command(CoreCommand::ListPendingPcPairings {
                session_id: SessionId::new("phone")?,
            })
            .await?
        else {
            return Err("unexpected pending pairings response".into());
        };
        if let Some(first) = requests.into_iter().next() {
            return Ok(first);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Err("timed out waiting for pending manual pairing".into())
}

pub(super) async fn approve_next_manual_pairing(
    server: &PcAccessServer,
) -> Result<PendingPcPairingInfo> {
    let pending = wait_pending_manual_pairing(server).await?;
    server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: SessionId::new("phone")?,
            challenge_id: pending.challenge_id.clone(),
            verification_nonce: None,
            observed_cert_sha256: None,
            client_label: None,
        })
        .await?;
    Ok(pending)
}

pub(super) async fn connect_manual_and_approve(
    server: &PcAccessServer,
    url: &str,
) -> Result<Connection> {
    let client = Connection::start(Pairing::with_manual(url))?;
    let Update::ManualPending(display) = next(&client)? else {
        return Err("expected manual pending update".into());
    };
    let approved = approve_next_manual_pairing(server).await?;
    assert_eq!(display.verification_code, approved.verification_code);
    Ok(client)
}

pub(super) async fn fixture(name: &str) -> Result<(Root, PcAccessServer, Pairing)> {
    fixture_with_files(name, 3).await
}

pub(super) async fn fixture_large(name: &str) -> Result<(Root, PcAccessServer, Pairing)> {
    fixture_with_files(name, 300).await
}

async fn fixture_with_files(
    name: &str,
    file_count: usize,
) -> Result<(Root, PcAccessServer, Pairing)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../temp")
        .join(format!("windows-{name}-{}", std::process::id()));
    fs::create_dir_all(root.parent().ok_or("missing temp")?)?;
    fs::create_dir(&root)?;
    let root = Root(root);
    let storage = root.0.join("storage");
    fs::create_dir(&storage)?;
    fs::create_dir(storage.join("Documents"))?;
    for n in 0..file_count {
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
    let url = format!(
        "https://{}",
        server.local_addr().await.ok_or("missing endpoint")?
    );
    let pair = Pairing::with_manual(url);
    Ok((root, server, pair))
}

pub(super) fn next(client: &Connection) -> Result<Update> {
    Ok(client.updates.recv_timeout(Duration::from_secs(10))?)
}

pub(super) fn folder_update(client: &Connection) -> Result<FolderUpdate> {
    loop {
        match next(client)? {
            Update::Folder(data) => return Ok(*data),
            Update::Connected(_)
            | Update::Navigation(_)
            | Update::EntryDetails { .. }
            | Update::ThumbnailLoaded { .. }
            | Update::ThumbnailFailed { .. }
            | Update::ThumbnailDiskCacheStatus(_)
            | Update::ThumbnailDiskCacheCleared { .. }
            | Update::ThumbnailDiskCacheError(_)
            | Update::Volumes(_)
            | Update::Notice(_)
            | Update::TransferProgress { .. }
            | Update::TransferFinished(_)
            | Update::RemoteTransferProgress(_)
            | Update::RemoteTransferCleared
            | Update::ExternalOpenReady { .. }
            | Update::UndoAvailable { .. } => {}
            Update::Trash(_) => return Err("unexpected trash update".into()),
            Update::TrashEmptyFinished { .. } => {
                return Err("unexpected trash empty finished update".into());
            }
            Update::Conflict(_) => return Err("unexpected conflict".into()),
            Update::QrChallenge(_) | Update::ManualPending(_) => {
                return Err("unexpected pairing update".into());
            }
            Update::TextOpened(_)
            | Update::TextWindow(_)
            | Update::TextSynced(_)
            | Update::TextRestored(_)
            | Update::TextSaved { .. }
            | Update::TextConflict { .. }
            | Update::TextError { .. }
            | Update::ImageLoaded(_)
            | Update::ImageBoundary { .. }
            | Update::ImageError { .. } => return Err("unexpected editor update".into()),
            Update::Rejected => return Err("action rejected".into()),
            Update::Ended(message) => return Err(message.into()),
        }
    }
}

pub(super) fn folder(client: &Connection) -> Result<FolderWindow> {
    Ok(folder_update(client)?.window)
}

#[test]
fn manual_address_validation_guides_missing_and_invalid_inputs_synchronously() -> Result {
    for empty in ["", "   "] {
        let Err(err) = validate_manual_address(empty) else {
            return Err("empty address must fail".into());
        };
        assert_eq!(err.focus, PairingFocusTarget::Address);
        assert!(err.message.contains("https://"));
    }
    let Err(bad_scheme) = validate_manual_address("192.168.1.42:8443") else {
        return Err("missing scheme must fail".into());
    };
    assert_eq!(bad_scheme.focus, PairingFocusTarget::Address);
    assert!(bad_scheme.message.contains("https://"));

    let Err(bad_host) = validate_manual_address("https://") else {
        return Err("missing host must fail".into());
    };
    assert_eq!(bad_host.focus, PairingFocusTarget::Address);

    let (tls_url, tls_mode) =
        validate_manual_address("  https://192.168.1.42:8443  ").map_err(|err| err.message)?;
    assert_eq!(tls_url, "https://192.168.1.42:8443");
    assert_eq!(tls_mode, TransportMode::Https);

    let (plain_url, plain_mode) =
        validate_manual_address("http://192.168.1.42:8443").map_err(|err| err.message)?;
    assert_eq!(plain_url, "http://192.168.1.42:8443");
    assert_eq!(plain_mode, TransportMode::TrustedHttp);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_browses_the_live_phone_and_loses_access_on_revocation() -> Result {
    let (root, server, pair) = fixture_large("events").await?;
    let wrong = Connection::start(
        Pairing::with_manual(pair.url.clone()).with_expected_fingerprint("00".repeat(32)),
    )?;
    let Update::Ended(wrong_message) = next(&wrong)? else {
        return Err("expected certificate verification failure".into());
    };
    assert!(wrong_message.to_lowercase().contains("certificate"));
    wrong.close();
    let client = connect_manual_and_approve(&server, &pair.url).await?;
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
    let at_root = folder(&client)?;
    assert_eq!(at_root.path, "");
    assert_eq!(at_root.selected, 1);

    client
        .input
        .try_send(Input::Action(FolderWindow::clear_selection()))?;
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
    let (_root, server, pair) = fixture_large("tabs").await?;
    let client = connect_manual_and_approve(&server, &pair.url).await?;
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
async fn qr_pairing_verifies_cert_approves_rejects_cancels_and_requires_fresh_confirmation()
-> Result {
    let (_root, server, pair) = fixture("qr").await?;
    let tampered_client = Connection::start(Pairing::with_qr(pair.url.clone(), None))?;
    let Update::QrChallenge(tampered_display) = next(&tampered_client)? else {
        return Err("expected tampered qr challenge".into());
    };
    let tampered_parsed = QrPairingPayload::parse(&tampered_display.payload)?;
    let tampered = server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: SessionId::new("phone")?,
            challenge_id: tampered_parsed.challenge_id,
            verification_nonce: Some(tampered_parsed.verification_nonce),
            observed_cert_sha256: Some("00".repeat(32)),
            client_label: None,
        })
        .await;
    assert!(tampered.is_err());
    assert!(matches!(next(&tampered_client)?, Update::Ended(_)));
    tampered_client.close();

    let qr_client = Connection::start(Pairing::with_qr(pair.url.clone(), Some("Phone".into())))?;
    let Update::QrChallenge(display) = next(&qr_client)? else {
        return Err("expected qr challenge".into());
    };
    assert_eq!(display.url, pair.url);
    assert_eq!(display.transport, TransportMode::Https);
    assert_eq!(display.device_name.as_deref(), Some("Phone"));
    assert!(display.transport.label().contains("HTTPS"));
    assert!(TransportMode::TrustedHttp.label().contains("Trusted HTTP"));
    assert!(TransportMode::Invalid.label().contains("https://"));
    assert!(display.expires_at_unix_secs > 0);
    assert!(QrCode::encode(display.payload.as_bytes()).is_some());
    let parsed = QrPairingPayload::parse(&display.payload)?;
    assert!(parsed.cert_sha256.is_some());

    server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: SessionId::new("phone")?,
            challenge_id: parsed.challenge_id,
            verification_nonce: Some(parsed.verification_nonce),
            observed_cert_sha256: parsed.cert_sha256,
            client_label: None,
        })
        .await?;
    let loaded = folder(&qr_client)?;
    assert_eq!(loaded.total, 4);
    qr_client.close();

    let rejected = Connection::start(Pairing::with_qr(pair.url.clone(), None))?;
    let Update::QrChallenge(rejected_display) = next(&rejected)? else {
        return Err("expected second qr challenge".into());
    };
    let rejected_payload = QrPairingPayload::parse(&rejected_display.payload)?;
    server
        .execute_phone_command(CoreCommand::RejectPcPairing {
            session_id: SessionId::new("phone")?,
            challenge_id: rejected_payload.challenge_id,
        })
        .await?;
    let Update::Ended(reason) = next(&rejected)? else {
        return Err("expected rejection".into());
    };
    assert!(reason.to_lowercase().contains("rejected"));
    rejected.close();

    let cancelled = Connection::start(Pairing::with_qr(pair.url, None))?;
    assert!(matches!(next(&cancelled)?, Update::QrChallenge(_)));
    cancelled.close();
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_sas_and_trusted_http_reset_require_fresh_confirmation() -> Result {
    let (_root, server, pair) = fixture("http-reset").await?;

    let cancelled = Connection::start(Pairing::with_manual(pair.url.clone()))?;
    let Update::ManualPending(pending_cancel) = next(&cancelled)? else {
        return Err("expected manual pending".into());
    };
    assert_eq!(pending_cancel.url, pair.url);
    assert_eq!(pending_cancel.transport, TransportMode::Https);
    assert!(pending_cancel.verification_code.is_some());
    assert!(pending_cancel.expires_at_unix_secs > 0);
    let phone_pending = wait_pending_manual_pairing(&server).await?;
    assert_eq!(
        pending_cancel.verification_code,
        phone_pending.verification_code
    );
    cancelled.close();
    let CoreEvent::PendingPcPairingsListed { requests, .. } = server
        .execute_phone_command(CoreCommand::ListPendingPcPairings {
            session_id: SessionId::new("phone")?,
        })
        .await?
    else {
        return Err("expected pending list".into());
    };
    assert_eq!(requests, Vec::new());

    let rejected = Connection::start(Pairing::with_manual(pair.url.clone()))?;
    assert!(matches!(next(&rejected)?, Update::ManualPending(_)));
    let phone_reject = wait_pending_manual_pairing(&server).await?;
    server
        .execute_phone_command(CoreCommand::RejectPcPairing {
            session_id: SessionId::new("phone")?,
            challenge_id: phone_reject.challenge_id,
        })
        .await?;
    let Update::Ended(reject_reason) = next(&rejected)? else {
        return Err("expected manual rejection".into());
    };
    assert!(reject_reason.to_lowercase().contains("rejected"));
    rejected.close();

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
    let http_client = connect_manual_and_approve(&server, &format!("http://{http_addr}")).await?;
    assert_eq!(folder(&http_client)?.total, 4);

    server
        .execute_phone_command(CoreCommand::ResetPcAccessTransport {
            session_id: SessionId::new("phone")?,
        })
        .await?;
    assert!(matches!(next(&http_client)?, Update::Ended(_)));
    http_client.close();

    let tls_addr = server.local_addr().await.ok_or("missing https endpoint")?;
    let reconnected = connect_manual_and_approve(&server, &format!("https://{tls_addr}")).await?;
    assert_eq!(folder(&reconnected)?.total, 4);
    reconnected.close();
    server.disable().await;
    Ok(())
}

fn next_conflict(client: &Connection) -> Result<zeex_ui::ConflictDialogView> {
    loop {
        match next(client)? {
            Update::Conflict(view) => return Ok(view),
            Update::RemoteTransferProgress(_) | Update::RemoteTransferCleared => {}
            _ => return Err("expected paste conflict".into()),
        }
    }
}

fn verify_overwrite_and_trash_cycle(client: &Connection) -> Result {
    client.input.try_send(Input::Paste)?;
    let _ = next_conflict(client)?;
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
    let mut saw_finished = false;
    loop {
        match next(client)? {
            Update::TrashEmptyFinished { ok, message } => {
                assert!(ok);
                assert_ne!(message, "");
                saw_finished = true;
            }
            Update::Trash(after_empty) => {
                assert!(saw_finished);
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
    let client = connect_manual_and_approve(&server, &pair.url).await?;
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
    assert_eq!(renamed.window.selected, 0);
    assert!(!renamed.toolbar.selection_mode);
    assert_eq!(renamed.toolbar.selected_paths, Vec::<String>::new());

    client
        .input
        .try_send(Input::Action(SessionAction::SelectOnly {
            path: "Work/note.txt".into(),
        }))?;
    let reselected = folder_update(&client)?;
    assert_eq!(reselected.window.selected, 1);
    assert!(reselected.toolbar.selection_mode);
    assert_eq!(reselected.toolbar.selected_paths, vec!["Work/note.txt"]);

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
    let conflict_one = next_conflict(&client)?;
    assert_eq!(
        conflict_one.suggested_rename.as_deref(),
        Some("note (1).txt")
    );
    client.input.try_send(Input::CancelConflict)?;
    assert_eq!(folder(&client)?.total, 3);

    client.input.try_send(Input::Paste)?;
    let _ = next_conflict(&client)?;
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

    let cancelled_dest = dl_dir.join("cancelled.bin");
    fs::File::create(storage_dir.join("big.bin"))?.set_len(16 * 1024 * 1024)?;
    client.input.try_send(Input::DownloadEntry {
        remote_path: "big.bin".into(),
        folder: false,
        local_destination: cancelled_dest.clone(),
    })?;
    let mut cancel_requested = false;
    loop {
        match next(client)? {
            Update::TransferProgress { .. } if !cancel_requested => {
                client.cancel_active_transfer();
                cancel_requested = true;
            }
            Update::TransferFinished(msg) => {
                assert!(
                    msg.contains("cancelled"),
                    "expected cancelled transfer status, got: {msg}"
                );
                assert!(!cancelled_dest.exists());
                break;
            }
            _ => {}
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uploads_downloads_streaming_zip_conflicts_cancellation_and_long_paths() -> Result {
    let (root, server, pair) = fixture("transfers").await?;
    let client = connect_manual_and_approve(&server, &pair.url).await?;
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
    let expected_fp = server
        .leaf_sha256_fingerprint()
        .await
        .ok_or("missing fingerprint")?;
    let client = connect_manual_and_approve(&server, &pair.url).await?;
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

fn assert_inspect_entries(
    client: &Connection,
    expected_revision: &str,
    image_path: &str,
    expected_dims: (u32, u32),
    dir_path: &str,
    expected_counts: (u64, u64),
) -> Result {
    client.input.try_send(Input::InspectEntries {
        generation: 1,
        revision: expected_revision.to_owned(),
        paths: vec![image_path.to_owned(), dir_path.to_owned()],
    })?;
    loop {
        if let Update::EntryDetails {
            generation,
            revision,
            entries,
        } = next(client)?
        {
            assert_eq!(generation, 1);
            assert_eq!(revision, expected_revision);
            assert_eq!(
                entries
                    .first()
                    .and_then(|detail| detail.image_dimensions)
                    .map(|dims| (dims.width, dims.height)),
                Some(expected_dims)
            );
            assert_eq!(
                entries
                    .get(1)
                    .and_then(|detail| detail.folder_counts)
                    .map(|counts| (counts.folder_count, counts.file_count)),
                Some(expected_counts)
            );
            return Ok(());
        }
    }
}

fn assert_entry_thumbnail_roundtrip(
    client: &Connection,
    expected_revision: &str,
    valid_path: &str,
    missing_path: &str,
) -> Result {
    client.input.try_send(Input::LoadThumbnail {
        generation: 1,
        revision: expected_revision.to_owned(),
        path: valid_path.to_owned(),
        max_size: 96,
    })?;
    loop {
        if let Update::ThumbnailLoaded {
            generation,
            revision,
            path,
            width,
            height,
            rgba_bytes,
        } = next(client)?
        {
            assert_eq!(generation, 1);
            assert_eq!(revision, expected_revision);
            assert_eq!(path, valid_path);
            assert_eq!((width, height), (6, 4));
            assert_eq!(rgba_bytes.len(), 6 * 4 * 4);
            break;
        }
    }
    client.input.try_send(Input::LoadThumbnail {
        generation: 1,
        revision: expected_revision.to_owned(),
        path: missing_path.to_owned(),
        max_size: 96,
    })?;
    loop {
        if let Update::ThumbnailFailed {
            generation,
            revision,
            path,
        } = next(client)?
        {
            assert_eq!(generation, 1);
            assert_eq!(revision, expected_revision);
            assert_eq!(path, missing_path);
            return Ok(());
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn image_viewer_loads_previews_and_rotates_reversibly_with_autosave() -> Result {
    let (root, server, pair) = fixture("editors-image").await?;
    let storage = root.0.join("storage");
    fs::create_dir_all(storage.join("Album/Sub"))?;
    fs::write(storage.join("Album/note.txt"), b"hi")?;
    fs::write(storage.join("diagram.png"), make_test_png(6, 4))?;

    let client = connect_manual_and_approve(&server, &pair.url).await?;
    let initial_folder = folder(&client)?;
    assert_inspect_entries(
        &client,
        &initial_folder.revision,
        "diagram.png",
        (6, 4),
        "Album",
        (1, 1),
    )?;
    assert_entry_thumbnail_roundtrip(
        &client,
        &initial_folder.revision,
        "diagram.png",
        "absent.png",
    )?;

    let wait_loaded = |c: &Connection| -> Result<Box<super::connection::ImageViewUpdate>> {
        loop {
            if let Update::ImageLoaded(view) = next(c)? {
                return Ok(view);
            }
        }
    };
    let wait_err = |c: &Connection| -> Result<(u64, String, String)> {
        loop {
            if let Update::ImageError {
                request_id,
                file_name,
                message,
            } = next(c)?
            {
                return Ok((request_id, file_name, message));
            }
        }
    };

    client.input.try_send(Input::OpenImage {
        request_id: 1,
        path: "diagram.png".into(),
        max_width: 800,
        max_height: 600,
        reduced_motion: false,
    })?;
    let view = wait_loaded(&client)?;
    assert_eq!(view.path, "diagram.png");
    assert_eq!(view.meta.file_name, "diagram.png");
    assert_eq!((view.width, view.height), (6, 4));
    assert_eq!(
        view.frames.first().map(|frame| frame.rgba_bytes.len()),
        Some(6 * 4 * 4)
    );

    client.input.try_send(Input::RotateImage {
        request_id: 2,
        path: "diagram.png".into(),
        direction: RotationDirection::Right90,
        max_width: 800,
        max_height: 600,
    })?;
    let view = wait_loaded(&client)?;
    assert_eq!((view.width, view.height), (4, 6));
    assert!(view.notice.as_deref().is_some_and(|n| n.contains("right")));

    client.input.try_send(Input::RotateImage {
        request_id: 3,
        path: "diagram.png".into(),
        direction: RotationDirection::Left90,
        max_width: 800,
        max_height: 600,
    })?;
    let view = wait_loaded(&client)?;
    assert_eq!((view.width, view.height), (6, 4));
    assert!(view.notice.as_deref().is_some_and(|n| n.contains("left")));

    client.input.try_send(Input::OpenImage {
        request_id: 4,
        path: "missing.png".into(),
        max_width: 800,
        max_height: 600,
        reduced_motion: false,
    })?;
    let (req_id, file_name, message) = wait_err(&client)?;
    assert_eq!((req_id, file_name.as_str()), (4, "missing.png"));
    assert_ne!(message, "");

    fs::write(storage.join("corrupt.png"), b"not-a-png")?;
    client.input.try_send(Input::OpenImage {
        request_id: 5,
        path: "corrupt.png".into(),
        max_width: 800,
        max_height: 600,
        reduced_motion: false,
    })?;
    let (req_id, file_name, message) = wait_err(&client)?;
    assert_eq!((req_id, file_name.as_str()), (5, "corrupt.png"));
    assert!(message.contains("damaged or unreadable"));

    client.close();
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn volumes_update_switch_and_heal_on_unmount() -> Result {
    let (root, server, pair) = fixture("volumes-win").await?;
    let primary = root.0.join("storage");
    let sd = root.0.join("sd-card");
    fs::create_dir(&sd)?;
    fs::write(sd.join("card-only.txt"), b"sd-content")?;

    let primary_spec = || zeex_core::MountedVolumeSpec {
        volume_id: zeex_core::VolumeId::primary(),
        label: "Internal storage".into(),
        root_path: primary.clone(),
        is_primary: true,
        removable: false,
        capacity: Some(zeex_core::VolumeCapacity::new(128_000_000, 64_000_000)),
    };
    let sd_spec = zeex_core::MountedVolumeSpec {
        volume_id: zeex_core::VolumeId::new("sd-card")?,
        label: "SD Card".into(),
        root_path: sd.clone(),
        is_primary: false,
        removable: true,
        capacity: Some(zeex_core::VolumeCapacity::new(32_000_000, 1_000_000)),
    };
    let _ = server.sync_volumes(vec![primary_spec(), sd_spec]).await?;

    let client = connect_manual_and_approve(&server, &pair.url).await?;
    let initial = folder_update(&client)?;
    assert_eq!(initial.volumes.len(), 2);
    assert!(initial.volumes.first().is_some_and(|v| v.active));
    assert!(initial.volumes.get(1).is_some_and(|v| v.high_usage));

    client.input.try_send(Input::Navigate(
        zeex_ui::NavigationAction::SwitchVolume {
            id: zeex_core::VolumeId::new("sd-card")?,
        },
        0,
    ))?;
    let mut switched_sd = false;
    for _ in 0..8 {
        if let Update::Folder(data) = next(&client)?
            && data.window.rows.iter().any(|r| r.name == "card-only.txt")
        {
            switched_sd = true;
            break;
        }
    }
    assert!(switched_sd);

    let _ = server.sync_volumes(vec![primary_spec()]).await?;
    let mut healed_vols = false;
    let mut healed_folder = false;
    for _ in 0..12 {
        match next(&client)? {
            Update::Volumes(next_vols) if next_vols.len() == 1 => healed_vols = true,
            Update::Folder(data) if data.window.rows.iter().any(|r| r.name == "Documents") => {
                healed_folder = true;
            }
            _ => {}
        }
        if healed_vols && healed_folder {
            break;
        }
    }
    assert!(healed_vols);
    assert!(healed_folder);

    client.close();
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn image_viewer_loads_non_rotatable_svg_and_animation_over_pc_access() -> Result {
    let (root, server, pair) = fixture("editors-image-formats").await?;
    let storage = root.0.join("storage");
    let fixtures_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/images");
    for name in ["animated.webp", "valid.svg"] {
        fs::copy(fixtures_dir.join(name), storage.join(name))?;
    }

    let client = connect_manual_and_approve(&server, &pair.url).await?;
    let _ = folder(&client)?;

    for (name, expected_dims, expected_frames, expected_total, reduced) in [
        ("valid.svg", (800_u32, 400_u32), 1_usize, 1_u32, false),
        ("animated.webp", (24, 16), 3, 3, false),
        ("animated.webp", (24, 16), 1, 3, true),
    ] {
        client.input.try_send(Input::OpenImage {
            request_id: 10,
            path: name.into(),
            max_width: 800,
            max_height: 600,
            reduced_motion: reduced,
        })?;
        loop {
            match next(&client)? {
                Update::ImageLoaded(view) => {
                    assert_eq!(view.path, name);
                    assert!(!view.meta.can_rotate);
                    assert!(!view.meta.supports_lossless_rotation);
                    assert_eq!((view.width, view.height), expected_dims);
                    assert_eq!(view.frames.len(), expected_frames);
                    assert_eq!(view.total_frame_count, expected_total);
                    assert_eq!(view.truncated, reduced);
                    if expected_total == 1 {
                        assert_eq!(view.loop_count, Some(1));
                    } else {
                        assert_ne!(view.loop_count, Some(0));
                    }
                    if reduced {
                        assert!(view.static_fallback);
                    }
                    break;
                }
                Update::ImageError {
                    file_name, message, ..
                } => {
                    return Err(format!("unexpected ImageError for {file_name}: {message}").into());
                }
                _ => {}
            }
        }
    }

    client.close();
    server.disable().await;
    Ok(())
}
