use std::time::Duration;

use tokio::time::timeout;
use zeex_client::RemoteFailure;
use zeex_core::{CoreCommand, CoreEvent, SessionAction, SessionId, ZeexError};

use crate::support::{Fixture, Result, action};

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
