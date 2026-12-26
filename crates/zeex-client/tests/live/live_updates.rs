use std::error::Error;
use std::time::Duration;

use tokio::time::timeout;
use zeex_client::{Endpoint, MAX_PENDING_UPDATES, RemoteFailure, SessionUpdate};
use zeex_core::{CoreCommand, CoreEvent, FsChangeKind, SessionAction, SessionId};

use crate::support::{Fixture, Result, action, answer_health, receive};

#[tokio::test]
async fn updates_cannot_mask_a_missing_heartbeat_or_keep_commands_alive() -> Result {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = Endpoint::new(&format!("http://{}", listener.local_addr()?), None)?;
    let server = async {
        answer_health(&listener, zeex_core::ContractVersion::current()).await?;
        let (stream, _) = listener.accept().await?;
        let mut socket =
            tokio_tungstenite::accept_hdr_async(stream, |_: &Request, mut response: Response| {
                response.headers_mut().insert(
                    zeex_protocol::WS_EVENTS_HEADER,
                    http::HeaderValue::from_static(zeex_protocol::WS_EVENTS_VERSION),
                );
                Ok(response)
            })
            .await?;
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
        for cursor in 1..=30 {
            let update = zeex_protocol::WsServerMessage::SessionUpdate {
                session_id: SessionId::new("test-session")?,
                cursor,
                update: SessionUpdate::ResyncRequired,
            };
            socket
                .send(Message::Text(serde_json::to_string(&update)?.into()))
                .await?;
            if let Ok(frame) = timeout(Duration::from_millis(100), socket.next()).await {
                assert!(matches!(frame, Some(Ok(Message::Close(_)))));
                return Ok::<(), Box<dyn Error>>(());
            }
        }
        Err("updates kept the expired session alive".into())
    };
    let exercise = async {
        let client = endpoint.connect("test-token".into(), None).await?;
        let mut updates = client.subscribe()?;
        let (first, result) = tokio::join!(
            updates.recv(),
            client.execute(&CoreCommand::GetContractVersion)
        );
        assert_eq!(first?, SessionUpdate::ResyncRequired);
        assert!(
            matches!(result, Err(RemoteFailure::Transport(error)) if error.code == "heartbeat_timeout")
        );
        assert_eq!(
            updates.recv().await.err().ok_or("late event")?.code,
            "heartbeat_timeout"
        );
        assert!(matches!(
            client.execute(&CoreCommand::GetContractVersion).await,
            Err(RemoteFailure::Transport(error)) if error.code == "heartbeat_timeout"
        ));
        client.disconnect().await;
        Ok::<(), Box<dyn Error>>(())
    };
    timeout(Duration::from_secs(5), async {
        tokio::try_join!(server, exercise)
    })
    .await??;
    Ok(())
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
    let CoreEvent::SessionEvents { events, .. } = drained else {
        return Err("expected event history".into());
    };
    assert_eq!(events.len(), 3);
    for event in events {
        if let zeex_core::SessionEvent::FsChanged(change) = event {
            assert_eq!(change.origin_session_id.as_str(), "other");
        }
    }
    let history = actor
        .execute(&CoreCommand::DrainSessionEvents {
            session_id: actor.session_id().clone(),
        })
        .await?;
    let CoreEvent::SessionEvents { events, .. } = history else {
        return Err("expected actor history".into());
    };
    assert!(
        matches!(events.first(), Some(zeex_core::SessionEvent::FsChanged(change))
        if &change.origin_session_id == actor.session_id())
    );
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
