use super::connection::{Connection, FolderUpdate, Input, Pairing, TransportMode, Update};
use super::qr::QrCode;
use std::{
    fs,
    net::{Ipv4Addr, TcpListener},
    path::PathBuf,
    time::Duration,
};
use zeex_core::{
    CoreCommand, CoreEvent, CoreRuntime, FolderContextAction, SelectionContextAction, SessionId,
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
    match next(client)? {
        Update::Folder(data) => Ok(*data),
        Update::QrChallenge(_) => Err("unexpected qr challenge".into()),
        Update::Rejected => Err("action rejected".into()),
        Update::Ended(message) => Err(message.into()),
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
