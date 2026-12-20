#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::time::{sleep, timeout};
use zeex_client::{
    Client, Endpoint, MAX_PENDING_UPDATES, RemoteFailure, SessionUpdate, SessionUpdates,
};
use zeex_core::{
    CoreCommand, CoreEvent, FsChangeKind, SessionAction, SessionId, SessionSnapshot, ZeexError,
};
use zeex_server::auth::{AuthConfig, QrPairingPayload};
use zeex_server::server::PcAccessServer;
use zeex_server::transport::NetworkIdentity;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

struct Fixture {
    server: PcAccessServer,
    endpoint: Endpoint,
    root: PathBuf,
}

impl Fixture {
    async fn start(label: &str) -> Result<Self> {
        Self::with_auth(
            label,
            AuthConfig {
                heartbeat_timeout_secs: 4,
                ..AuthConfig::secure_default()
            },
        )
        .await
    }

    async fn with_auth(label: &str, config: AuthConfig) -> Result<Self> {
        let temp = if cfg!(target_os = "android") {
            PathBuf::from("temp")
        } else {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../temp")
        };
        let root = temp.join(format!(
            "client-{label}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        let storage = root.join("storage");
        fs::create_dir_all(storage.join("docs"))?;
        fs::write(storage.join("docs/a.txt"), b"a")?;
        let server = PcAccessServer::with_state_storage_and_auth_config(
            root.join("state"),
            &storage,
            config,
        )?;
        server.enable_with_ephemeral_port(network(1)?).await?;
        let addr = server.local_addr().await.ok_or("missing listener")?;
        let pin = server
            .leaf_sha256_fingerprint()
            .await
            .ok_or("missing fingerprint")?;
        let endpoint = Endpoint::new(&format!("https://127.0.0.1:{}", addr.port()), Some(&pin))?;
        Ok(Self {
            server,
            endpoint,
            root,
        })
    }

    async fn pair(&self) -> Result<Client> {
        Ok(self
            .endpoint
            .pair_with_code(self.code().await?, None)
            .await?)
    }

    async fn code(&self) -> Result<String> {
        Ok(self
            .server
            .with_auth_mut(|auth| auth.generate_pairing_code(PcAccessServer::now_unix_secs()))
            .await?
            .code)
    }
}

fn network(id: u8) -> Result<NetworkIdentity> {
    Ok(NetworkIdentity::new(
        format!("wifi:{id}"),
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, id))],
    )?)
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

async fn action(client: &Client, action: SessionAction) -> Result<SessionSnapshot> {
    let event = client
        .execute(&CoreCommand::Session {
            session_id: client.session_id().clone(),
            action,
        })
        .await?;
    let CoreEvent::SessionState { snapshot } = event else {
        return Err("expected session state".into());
    };
    Ok(snapshot)
}

#[tokio::test]
async fn one_code_keeps_tabs_selection_and_clipboard_alive_until_disconnect() -> Result {
    let fixture = Fixture::start("commands").await?;
    let code = fixture.code().await?;
    let client = fixture.endpoint.pair_with_code(code.clone(), None).await?;
    let session_id = client.session_id().clone();
    let root = action(&client, SessionAction::GetSnapshot).await?;
    let event = client
        .execute(&CoreCommand::OpenTab {
            session_id: session_id.clone(),
            path: "docs".into(),
        })
        .await?;
    let CoreEvent::TabOpened { tab_id, .. } = event else {
        return Err("expected opened tab".into());
    };
    action(
        &client,
        SessionAction::SelectOnly {
            path: "docs/a.txt".into(),
        },
    )
    .await?;
    let copied = action(&client, SessionAction::CopySelected).await?;
    assert!(copied.clipboard.is_some());
    assert_eq!(
        action(&client, SessionAction::SwitchPreviousTab)
            .await?
            .active_tab_id,
        root.active_tab_id
    );
    client
        .execute(&CoreCommand::PasteClipboard {
            session_id: session_id.clone(),
            destination_dir: String::new(),
            conflict_resolution: None,
        })
        .await?;
    assert_eq!(fs::read(fixture.root.join("storage/a.txt"))?, b"a");
    client
        .execute(&CoreCommand::CloseTab {
            session_id: session_id.clone(),
            tab_id,
        })
        .await?;
    sleep(Duration::from_secs(5)).await;
    let restored = action(&client, SessionAction::ReopenLastClosedTab).await?;
    assert_eq!(
        restored.active_tab().ok_or("no active tab")?.current_path,
        "docs"
    );
    assert_eq!(restored.session_id, session_id);
    client.disconnect().await;
    timeout(Duration::from_secs(3), async {
        while fixture
            .server
            .with_auth(|auth| auth.has_session_id(&session_id))
            .await
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    assert!(matches!(
        fixture.endpoint.pair_with_code(code, None).await,
        Err(RemoteFailure::Api { error, .. }) if error.code == "invalid_pairing_code"
    ));
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test]
async fn qr_requires_phone_approval_and_revocation_ends_only_the_bound_session() -> Result {
    let fixture = Fixture::start("qr").await?;
    let endpoint = &fixture.endpoint;
    let rejected = endpoint.create_challenge(None).await?;
    assert!(endpoint.claim_challenge(&rejected).await?.is_none());
    fixture
        .server
        .with_auth_mut(|auth| auth.reject_qr_challenge(&rejected.challenge_id))
        .await?;
    assert!(matches!(
        endpoint.claim_challenge(&rejected).await,
        Err(RemoteFailure::Transport(err)) if err.code == "pairing_rejected"
    ));
    let challenge = endpoint
        .create_challenge(Some("ZeEx Windows".into()))
        .await?;
    assert!(!format!("{challenge:?}").contains(&challenge.claim_secret));
    let qr = QrPairingPayload::parse(&challenge.qr_payload)?;
    fixture
        .server
        .with_auth_mut(|auth| {
            auth.approve_qr_challenge(
                &qr.challenge_id,
                &qr.verification_nonce,
                PcAccessServer::now_unix_secs(),
            )
        })
        .await?;
    let first = endpoint
        .claim_challenge(&challenge)
        .await?
        .ok_or("expected approved client")?;
    let second = endpoint.pair_with_code(fixture.code().await?, None).await?;
    assert_ne!(first.session_id(), second.session_id());
    for command in [
        CoreCommand::IssuePcPairingCode {
            session_id: first.session_id().clone(),
        },
        CoreCommand::Session {
            session_id: second.session_id().clone(),
            action: SessionAction::GetSnapshot,
        },
        CoreCommand::ResetPcAccessTransport {
            session_id: first.session_id().clone(),
        },
    ] {
        assert!(matches!(
            first.execute(&command).await,
            Err(RemoteFailure::Core(ZeexError::PermissionDenied { .. }))
        ));
    }
    assert!(fixture.server.revoke_session(first.session_id()).await);
    assert_eq!(
        timeout(Duration::from_secs(3), first.closed()).await?.code,
        "session_revoked"
    );
    assert!(matches!(
        first.execute(&CoreCommand::GetContractVersion).await,
        Err(RemoteFailure::Transport(err)) if err.code == "session_revoked"
    ));
    action(&second, SessionAction::GetSnapshot).await?;
    let transition = fixture.server.on_network_changed(network(2)?).await?;
    assert!(transition.certificate_reissued);
    assert!(matches!(
        second.execute(&CoreCommand::GetContractVersion).await,
        Err(RemoteFailure::Transport(err)) if err.code == "tls_verification_failed"
    ));
    second.disconnect().await;
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test]
async fn trusted_http_follows_the_phone_network_reset_setting() -> Result {
    use zeex_core::{PcAccessTransportSettings, TransportSecurityMode};
    for reset in [true, false] {
        let fixture = Fixture::start("http").await?;
        let server = &fixture.server;
        let port = server.local_addr().await.ok_or("no listener")?.port();
        server
            .update_settings(PcAccessTransportSettings {
                security_mode: TransportSecurityMode::HttpTrustedNetwork,
                bind_host: "127.0.0.1".into(),
                port,
                allow_http_override_acknowledged: true,
                auto_reset_http_to_tls_on_disable: true,
                auto_reset_http_to_tls_on_network_change: reset,
            })
            .await?;
        let endpoint = Endpoint::new(&format!("http://127.0.0.1:{port}"), None)?;
        let client = endpoint.pair_with_code(fixture.code().await?, None).await?;
        let transition = server.on_network_changed(network(2)?).await?;
        assert_eq!(transition.revoked_http_sessions, reset);
        if reset {
            assert_eq!(
                timeout(Duration::from_secs(3), client.closed()).await?.code,
                "session_revoked"
            );
            assert!(
                client
                    .execute(&CoreCommand::GetContractVersion)
                    .await
                    .is_err()
            );
        } else {
            action(&client, SessionAction::GetSnapshot).await?;
        }
        client.disconnect().await;
        server.disable().await;
    }
    Ok(())
}

async fn answer_health(
    listener: &tokio::net::TcpListener,
    version: zeex_core::ContractVersion,
) -> Result {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (stream, _) = listener.accept().await?;
    let mut stream = BufReader::new(stream);
    let mut request = String::new();
    while !request.ends_with("\r\n\r\n") {
        if stream.read_line(&mut request).await? == 0 {
            return Err("incomplete health request".into());
        }
    }
    assert!(request.starts_with("GET /api/health "));
    assert!(!request.to_ascii_lowercase().contains("authorization:"));
    let body = serde_json::to_string(&zeex_protocol::ApiEnvelope {
        contract_version: version,
        data: (),
    })?;
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.get_mut().write_all(response.as_bytes()).await?;
    Ok(())
}

#[tokio::test]
async fn incompatible_server_is_rejected_before_sending_pairing_credentials() -> Result {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = Endpoint::new(&format!("http://{}", listener.local_addr()?), None)?;
    let mut version = zeex_core::ContractVersion::current();
    version.minor += 1;
    let (reply, pair) = tokio::join!(
        answer_health(&listener, version),
        endpoint.pair_with_code("12345678".into(), None)
    );
    reply?;
    assert!(matches!(
        pair,
        Err(RemoteFailure::Transport(error)) if error.code == "incompatible_contract_version"
    ));
    Ok(())
}

#[tokio::test]
async fn missing_heartbeat_interrupts_an_inflight_command_and_disables_further_requests() -> Result
{
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = Endpoint::new(&format!("http://{}", listener.local_addr()?), None)?;
    let silent_server = async {
        answer_health(&listener, zeex_core::ContractVersion::current()).await?;
        let (stream, _) = listener.accept().await?;
        let mut socket = tokio_tungstenite::accept_async(stream).await?;
        let frame = zeex_protocol::WsServerMessage::SessionBound {
            session_id: zeex_core::SessionId::new("test-session")?,
            connection_id: "test".to_owned().into(),
            ws_binding_token: "test-binding".into(),
            heartbeat_timeout_secs: 1,
        };
        socket
            .send(Message::Text(serde_json::to_string(&frame)?.into()))
            .await?;
        let (_pending, _) = listener.accept().await?;
        assert!(matches!(socket.next().await, Some(Ok(Message::Close(_)))));
        Ok::<(), Box<dyn Error>>(())
    };
    let exercise = async {
        let client = endpoint.connect("test-token".into(), None).await?;
        assert!(matches!(client.subscribe(),Err(error) if error.code == "events_unavailable"));
        for _ in 0..2 {
            assert!(matches!(
                client.execute(&CoreCommand::GetContractVersion).await,
                Err(RemoteFailure::Transport(error)) if error.code == "heartbeat_timeout"
            ));
        }
        client.disconnect().await;
        Ok::<(), Box<dyn Error>>(())
    };
    timeout(Duration::from_secs(5), async {
        tokio::try_join!(silent_server, exercise)
    })
    .await??;
    Ok(())
}

async fn receive(updates: &mut SessionUpdates<'_>) -> Result<SessionUpdate> {
    Ok(timeout(Duration::from_secs(3), updates.recv()).await??)
}

#[tokio::test]
async fn live_updates_preserve_order_and_only_disclose_the_receivers_healed_tab() -> Result {
    let fixture = Fixture::start("scope").await?;
    let observer = fixture.pair().await?;
    let actor = fixture.pair().await?;
    let mut received = observer.subscribe()?;
    let mut emitted = actor.subscribe()?;
    let tab = action(
        &observer,
        SessionAction::NavigateTo {
            path: "docs".into(),
        },
    )
    .await?
    .active_tab_id;
    action(
        &observer,
        SessionAction::SelectOnly {
            path: "docs/a.txt".into(),
        },
    )
    .await?;
    action(&observer, SessionAction::CopySelected).await?;
    actor
        .execute(&CoreCommand::RenameEntry {
            session_id: actor.session_id().clone(),
            from_path: "docs".into(),
            to_path: "archive".into(),
        })
        .await?;
    fixture
        .server
        .execute_phone_command(CoreCommand::CreateDirectory {
            session_id: SessionId::new("android-private")?,
            path: "mobile".into(),
        })
        .await?;
    for (updates, own_change) in [(&mut received, false), (&mut emitted, true)] {
        let change = receive(updates).await?;
        assert_eq!(
            change,
            SessionUpdate::FsChanged {
                kind: FsChangeKind::Renamed,
                own_change,
                affected_paths: vec!["docs".into(), "archive".into()],
                parent_directories: vec![String::new()],
            }
        );
        if !own_change {
            assert_eq!(
                receive(updates).await?,
                SessionUpdate::TabPathHealed {
                    tab_id: tab.clone(),
                    previous_path: "docs".into(),
                    current_path: String::new()
                }
            );
        }
        assert_eq!(
            receive(updates).await?,
            SessionUpdate::FsChanged {
                kind: FsChangeKind::Created,
                own_change: false,
                affected_paths: vec!["mobile".into()],
                parent_directories: vec![String::new()],
            }
        );
    }
    let drained = observer
        .execute(&CoreCommand::DrainSessionEvents {
            session_id: observer.session_id().clone(),
        })
        .await?;
    assert!(matches!(drained, CoreEvent::SessionEvents { events, .. } if events.len() == 3));
    assert!(fixture.server.revoke_session(observer.session_id()).await);
    assert!(matches!(
        timeout(Duration::from_secs(3), received.recv()).await?,
        Err(err) if err.code == "session_revoked"
    ));
    actor.disconnect().await;
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test]
async fn lagging_subscriber_resyncs_without_blocking_other_listeners_or_heartbeat() -> Result {
    let fixture = Fixture::start("lag").await?;
    let client = fixture.pair().await?;
    let mut slow = client.subscribe()?;
    let mut fast = client.subscribe()?;
    let phone = SessionId::new("phone")?;
    for i in 0..=MAX_PENDING_UPDATES {
        let path = format!("folder-{i}");
        fixture
            .server
            .execute_phone_command(CoreCommand::CreateDirectory {
                session_id: phone.clone(),
                path: path.clone(),
            })
            .await?;
        assert!(matches!(
            receive(&mut fast).await?,
            SessionUpdate::FsChanged { affected_paths, .. } if affected_paths == [path]
        ));
    }
    assert_eq!(receive(&mut slow).await?, SessionUpdate::ResyncRequired);
    let snapshot = action(&client, SessionAction::GetSnapshot).await?;
    let event = client
        .execute(&CoreCommand::ListDirectory {
            session_id: client.session_id().clone(),
            tab_id: snapshot.active_tab_id,
            path: String::new(),
        })
        .await?;
    assert!(matches!(
        event,
        CoreEvent::DirectoryListed { entries, .. } if entries.len() == MAX_PENDING_UPDATES + 2
    ));
    fixture
        .server
        .execute_phone_command(CoreCommand::RenameEntry {
            session_id: phone,
            from_path: "folder-0".into(),
            to_path: "renamed".into(),
        })
        .await?;
    assert_eq!(receive(&mut slow).await?, receive(&mut fast).await?);
    client.disconnect().await;
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test]
async fn drained_history_signals_a_gap_then_resumes_at_the_next_change() -> Result {
    let fixture = Fixture::start("gap").await?;
    let client = fixture.pair().await?;
    let mut updates = client.subscribe()?;
    fixture
        .server
        .with_runtime_mut(|runtime| {
            runtime.execute(CoreCommand::CreateFile {
                session_id: client.session_id().clone(),
                path: "gap.txt".into(),
            })?;
            runtime.sessions_mut().drain_events(client.session_id())
        })
        .await?;
    assert_eq!(receive(&mut updates).await?, SessionUpdate::ResyncRequired);
    let snapshot = action(&client, SessionAction::GetSnapshot).await?;
    assert_eq!(snapshot.pending_events_count, 0);
    client
        .execute(&CoreCommand::MoveToTrash {
            session_id: client.session_id().clone(),
            paths: vec!["gap.txt".into()],
        })
        .await?;
    assert!(matches!(
        receive(&mut updates).await?,
        SessionUpdate::FsChanged {
            kind: FsChangeKind::MovedToTrash,
            own_change: true,
            ..
        }
    ));
    client.disconnect().await;
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test]
async fn directory_ranges_expire_after_another_client_edits_and_cancel_on_navigation() -> Result {
    let fixture = Fixture::start("ranges").await?;
    let reader = fixture.pair().await?;
    let writer = fixture.pair().await?;
    let tab = action(&reader, SessionAction::GetSnapshot)
        .await?
        .active_tab_id;
    let command = |offset, revision| CoreCommand::ListDirectoryRange {
        session_id: reader.session_id().clone(),
        tab_id: tab.clone(),
        path: String::new(),
        range: zeex_core::DirectoryRange {
            offset,
            limit: 1,
            revision,
        },
    };
    let first = command(0, None);
    let CoreEvent::DirectoryRangeListed { page, .. } = reader.execute(&first).await? else {
        return Err("missing page".into());
    };
    assert_eq!(page.total, 1);
    writer
        .execute(&CoreCommand::CreateFile {
            session_id: writer.session_id().clone(),
            path: "second.txt".into(),
        })
        .await?;
    assert!(matches!(
        reader.execute(&command(1, Some(page.revision))).await,
        Err(RemoteFailure::Core(ZeexError::StaleDirectory { .. }))
    ));
    let CoreEvent::DirectoryRangeListed { page, .. } = reader.execute(&first).await? else {
        return Err("missing refreshed page".into());
    };
    assert_eq!(page.next_offset, Some(1));
    let second = command(1, Some(page.revision));
    let CoreEvent::DirectoryRangeListed { page, .. } = reader.execute(&second).await? else {
        return Err("missing next page".into());
    };
    assert_eq!(
        page.entries.first().ok_or("entry")?.relative_path,
        "second.txt"
    );
    assert_eq!(page.next_offset, None);
    assert!(writer.execute(&first).await.is_err());
    {
        let pending = reader.execute(&second);
        tokio::pin!(pending);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(pending.as_mut().poll(&mut context).is_pending());
        action(
            &reader,
            SessionAction::NavigateTo {
                path: "docs".into(),
            },
        )
        .await?;
        assert!(
            matches!(pending.await, Err(RemoteFailure::Transport(error)) if error.code == "listing_cancelled")
        );
    }
    assert!(matches!(
        reader.execute(&first).await,
        Err(RemoteFailure::Core(ZeexError::StaleDirectory { .. }))
    ));
    reader.disconnect().await;
    writer.disconnect().await;
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "release benchmark with 110000 files"]
async fn measure_listing_over_https() -> Result {
    for count in [10_000_u32, 100_000] {
        let fixture = Fixture::with_auth("listing-bench", AuthConfig::secure_default()).await?;
        let dir = fixture.root.join("storage/files");
        fs::create_dir(&dir)?;
        for i in 0..count {
            fs::write(dir.join(format!("{i:05}.txt")), b"zeex")?;
        }
        let client = fixture.pair().await?;
        let tab = action(
            &client,
            SessionAction::NavigateTo {
                path: "files".into(),
            },
        )
        .await?
        .active_tab_id;
        let mut revision = None;
        for offset in [Some(0), Some(count - 64), Some(64), None] {
            let command = if let Some(start) = offset {
                CoreCommand::ListDirectoryRange {
                    session_id: client.session_id().clone(),
                    tab_id: tab.clone(),
                    path: "files".into(),
                    range: zeex_core::DirectoryRange {
                        offset: start,
                        limit: 64,
                        revision: revision.take(),
                    },
                }
            } else {
                CoreCommand::ListDirectory {
                    session_id: client.session_id().clone(),
                    tab_id: tab.clone(),
                    path: "files".into(),
                }
            };
            let start = std::time::Instant::now();
            let event = client.execute(&command).await?;
            let elapsed = start.elapsed().as_micros();
            let rows = match &event {
                CoreEvent::DirectoryRangeListed { page, .. } => {
                    assert_eq!(page.total, count);
                    assert_eq!(Some(page.offset), offset);
                    revision = Some(page.revision.clone());
                    &page.entries
                }
                CoreEvent::DirectoryListed { entries, .. } => entries,
                _ => return Err("expected directory response".into()),
            };
            let requested = if offset.is_some() { 64 } else { count as usize };
            assert_eq!(rows.len(), requested);
            assert_eq!(
                rows.first().ok_or("first row")?.name,
                format!("{:05}.txt", offset.unwrap_or(0))
            );
            println!(
                "{}",
                serde_json::json!({
                    "files":count, "offset":offset, "calls":1, "rows_requested":requested,
                    "rows_returned":rows.len(), "https_round_trip_us":elapsed,
                    "request_json_bytes":serde_json::to_vec(&command)?.len(),
                    "response_json_bytes":serde_json::to_vec(&zeex_protocol::ApiEnvelope::new(&event))?.len(),
                })
            );
        }
        client.disconnect().await;
        fixture.server.disable().await;
    }
    Ok(())
}

#[test]
fn queued_phone_listing_allows_remote_changes_and_rejects_the_superseded_page() -> Result {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()?
        .block_on(async {
            let fixture = Fixture::start("queued-page").await?;
            let writer = fixture.pair().await?;
            let phone = SessionId::new("phone")?;
            let CoreEvent::SessionState { snapshot } = fixture.server.execute_phone_command(CoreCommand::Session {
                session_id: phone.clone(),
                action: SessionAction::GetSnapshot,
            }).await? else { return Err("phone session unavailable".into()) };
            let command = CoreCommand::ListDirectoryRange {
                session_id: phone,
                tab_id: snapshot.active_tab_id,
                path: String::new(),
                range: zeex_core::DirectoryRange { offset: 0, limit: 1, revision: None },
            };
            let (release, wait) = std::sync::mpsc::channel();
            let blocker = tokio::task::spawn_blocking(move || wait.recv_timeout(Duration::from_secs(10)));
            let pending = fixture.server.execute_phone_command(command.clone());
            tokio::pin!(pending);
            tokio::select! {
                biased;
                result = &mut pending => return Err(format!("listing bypassed the worker: {result:?}").into()),
                () = std::future::ready(()) => {}
            }
            timeout(Duration::from_secs(3), writer.execute(&CoreCommand::CreateFile {
                session_id: writer.session_id().clone(),
                path: "new.txt".into(),
            })).await??;
            release.send(())?;
            blocker.await??;
            assert!(matches!(pending.await, Err(ZeexError::StaleDirectory { .. })));
            let event = fixture.server.execute_phone_command(command).await?;
            assert!(matches!(event, CoreEvent::DirectoryRangeListed { page, .. } if page.total == 2));
            writer.disconnect().await;
            fixture.server.disable().await;
            Ok(())
        })
}
