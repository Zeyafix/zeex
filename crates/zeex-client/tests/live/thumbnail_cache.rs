use std::fs;
use std::path::PathBuf;

use zeex_core::{CoreCommand, CoreEvent, SessionAction, SessionId, ThumbnailDiskCacheSettings};

use crate::support::{Fixture, Result};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_client_and_phone_sessions_share_one_authoritative_thumbnail_disk_cache() -> Result {
    let fixture = Fixture::start("thumb-cache").await?;
    let sample =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/images/valid.webp");
    fs::copy(sample, fixture.root.join("storage/cover.webp"))?;

    let phone_session = SessionId::new("phone-main")?;
    fixture
        .server
        .with_runtime_mut(
            |runtime| -> std::result::Result<(), Box<dyn std::error::Error>> {
                runtime.enable_internal_thumbnail_disk_cache()?;
                let seed_session = SessionId::new("seed-local")?;
                let tab_id = match runtime.execute(CoreCommand::Session {
                    session_id: seed_session.clone(),
                    action: SessionAction::GetSnapshot,
                })? {
                    CoreEvent::SessionState { snapshot } => snapshot.active_tab_id,
                    other => return Err(format!("unexpected event: {other:?}").into()),
                };
                let _ = runtime.execute(CoreCommand::LoadEntryThumbnail {
                    session_id: seed_session,
                    tab_id,
                    path: "cover.webp".into(),
                    max_size: 160,
                })?;
                runtime.flush_thumbnail_disk_cache()?;
                Ok(())
            },
        )
        .await?;

    let remote_client = fixture.pair().await?;
    let remote_session = remote_client.session_id().clone();

    let CoreEvent::ThumbnailDiskCacheStatusReported { status, .. } = remote_client
        .execute(&CoreCommand::GetThumbnailDiskCacheStatus {
            session_id: remote_session.clone(),
        })
        .await?
    else {
        return Err("expected remote status".into());
    };
    assert_eq!(status.entry_count, 1);
    assert!(status.used_bytes > 0);
    assert!(status.enabled);

    let CoreEvent::ThumbnailDiskCacheUpdated { status, .. } = remote_client
        .execute(&CoreCommand::UpdateThumbnailDiskCacheSettings {
            session_id: remote_session.clone(),
            settings: ThumbnailDiskCacheSettings {
                enabled: false,
                max_bytes: 32 * 1024 * 1024,
            },
        })
        .await?
    else {
        return Err("expected remote update".into());
    };
    assert!(!status.enabled);
    assert_eq!(status.max_bytes, 32 * 1024 * 1024);

    let CoreEvent::ThumbnailDiskCacheCleared {
        removed_entries,
        status,
        ..
    } = remote_client
        .execute(&CoreCommand::ClearThumbnailDiskCache {
            session_id: remote_session,
        })
        .await?
    else {
        return Err("expected remote clear".into());
    };
    assert_eq!(removed_entries, 1);
    assert_eq!(status.used_bytes, 0);
    assert_eq!(status.entry_count, 0);

    let CoreEvent::ThumbnailDiskCacheStatusReported { status, .. } = fixture
        .server
        .execute_phone_command(CoreCommand::GetThumbnailDiskCacheStatus {
            session_id: phone_session,
        })
        .await?
    else {
        return Err("expected phone status".into());
    };
    assert!(!status.enabled);
    assert_eq!(status.max_bytes, 32 * 1024 * 1024);
    assert_eq!(status.entry_count, 0);
    assert_eq!(status.used_bytes, 0);

    remote_client.disconnect().await;
    fixture.server.disable().await;
    Ok(())
}
