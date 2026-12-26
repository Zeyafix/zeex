use std::error::Error;
use std::fs;
use std::time::Duration;

use tokio::time::{sleep, timeout};
use zeex_client::RemoteFailure;
use zeex_core::{SessionAction, ZeexError};
use zeex_server::auth::AuthConfig;

use crate::support::{Fixture, Result, action, download_root, transfer_files_removed};

#[tokio::test]
async fn downloads_stream_binary_data_and_ranges_without_overwriting_local_files() -> Result {
    let fixture = Fixture::start("downloads").await?;
    let root = download_root(&fixture)?;
    let data: Vec<u8> = (0..=255).cycle().take(262_151).collect();
    fs::write(fixture.root.join("storage/docs/данные.bin"), &data)?;
    fs::write(fixture.root.join("storage/empty"), [])?;
    let client = fixture.pair().await?;
    let mut received = Vec::new();
    let report = client
        .download_file("docs/данные.bin", &root, "copy", None, |progress| {
            assert!(!root.root_path().join("copy").exists());
            assert_eq!(progress.total_bytes, data.len() as u64);
            received.push(progress.received_bytes);
            Ok(())
        })
        .await?;
    assert!(received.len() > 2);
    assert!(received.is_sorted());
    assert_eq!(received.first(), Some(&0));
    assert_eq!(report.received_bytes, data.len() as u64);
    assert!(matches!(
        client
            .download_file("empty", &root, "copy", None, |_| Ok(()))
            .await,
        Err(RemoteFailure::Core(ZeexError::AlreadyExists { .. }))
    ));
    assert_eq!(fs::read(root.root_path().join("copy"))?, data);
    let collision = root.root_path().join("late");
    let result = client
        .download_file("docs/a.txt", &root, "late", None, |progress| {
            if progress.received_bytes == 0 {
                fs::write(&collision, b"keep").map_err(|e| zeex_client::RemoteError {
                    code: "test_write_failed",
                    message: e.to_string(),
                })?;
            }
            Ok(())
        })
        .await;
    assert!(matches!(
        result,
        Err(RemoteFailure::Core(ZeexError::AlreadyExists { .. }))
    ));
    assert_eq!(fs::read(collision)?, b"keep");
    client
        .download_file("empty", &root, "empty", None, |_| Ok(()))
        .await?;
    assert_eq!(fs::metadata(root.root_path().join("empty"))?.len(), 0);
    assert!(matches!(
        client.download_file("docs/данные.bin", &root, "tail", Some(data.len() as u64), |_| Ok(())).await,
        Err(RemoteFailure::Api { error, .. }) if error.code == "invalid_range"
    ));
    client
        .download_file("docs/данные.bin", &root, "tail", Some(262_144), |_| Ok(()))
        .await?;
    assert_eq!(
        fs::read(root.root_path().join("tail"))?,
        data.get(262_144..).ok_or("missing bytes")?
    );
    for (source, destination) in [
        ("docs", "invalid"),
        ("missing", "invalid"),
        ("../state", "invalid"),
        (".zeex-temp/private", "invalid"),
        ("docs/a.txt", "../outside"),
        ("docs/a.txt", ".zeex-trash/private"),
    ] {
        assert!(
            client
                .download_file(source, &root, destination, None, |_| Ok(()))
                .await
                .is_err()
        );
    }
    assert!(!fixture.root.join("outside").exists());
    assert!(!root.root_path().join("invalid").exists());
    client.disconnect().await;
    fixture.server.disable().await;
    Ok(())
}

fn verify_folder_archive(archive: &[u8]) -> Result {
    let mut offset = 0;
    let mut central = Vec::new();
    for (name, data, crc) in [
        ("docs/", "", 0_u32),
        ("docs/a.txt", "a", 0xe8b7_be43),
        ("docs/папка/", "", 0),
        ("docs/папка/empty/", "", 0),
        ("docs/папка/zero", "", 0),
    ] {
        let local = archive.get(offset..).ok_or("missing local header")?;
        assert!(local.starts_with(b"PK\x03\x04"));
        assert_eq!(local.get(8..10), Some([0, 0].as_slice()));
        assert!(
            local
                .get(30..)
                .is_some_and(|s| s.starts_with(name.as_bytes()))
        );
        central.push((offset, name, crc));
        offset += 30 + name.len();
        if !name.ends_with('/') {
            assert!(
                archive
                    .get(offset..)
                    .is_some_and(|s| s.starts_with(data.as_bytes()))
            );
            offset += data.len();
            assert_eq!(
                archive.get(offset..offset + 4),
                Some(b"PK\x07\x08".as_slice())
            );
            assert_eq!(
                archive.get(offset + 4..offset + 8),
                Some(crc.to_le_bytes().as_slice())
            );
            offset += 16;
        }
    }
    let start = u32::try_from(offset)?;
    for (position, name, crc) in central {
        let record = archive.get(offset..).ok_or("missing central record")?;
        assert!(record.starts_with(b"PK\x01\x02"));
        assert_eq!(record.get(16..20), Some(crc.to_le_bytes().as_slice()));
        assert_eq!(
            record.get(42..46),
            Some(u32::try_from(position)?.to_le_bytes().as_slice())
        );
        assert!(
            record
                .get(46..)
                .is_some_and(|s| s.starts_with(name.as_bytes()))
        );
        offset += 46 + name.len();
    }
    let end = archive.get(offset..).ok_or("missing end record")?;
    assert_eq!(end.len(), 22);
    assert!(end.starts_with(b"PK\x05\x06\0\0\0\0\x05\0\x05\0"));
    assert_eq!(end.get(16..20), Some(start.to_le_bytes().as_slice()));
    Ok(())
}

#[tokio::test]
async fn folder_downloads_store_contents_with_utf8_names_empty_entries_and_no_service_files()
-> Result {
    let fixture = Fixture::with_auth("folder", AuthConfig::secure_default()).await?;
    let storage = fixture.root.join("storage");
    let root = download_root(&fixture)?;
    let client = fixture.pair().await?;
    fs::create_dir_all(storage.join("docs/папка/empty"))?;
    fs::write(storage.join("docs/папка/zero"), [])?;
    for dir in [".zeex-temp", ".zeex-trash"] {
        fs::create_dir_all(storage.join(dir))?;
        fs::write(storage.join(dir).join("private"), b"private")?;
    }
    let mut received = 0;
    let report = client
        .download_folder("", &root, "root.zip", |progress| {
            assert!(progress.received_bytes >= received);
            received = progress.received_bytes;
            Ok(())
        })
        .await?;
    let archive = fs::read(root.root_path().join("root.zip"))?;
    assert_eq!(report.total_bytes, received);
    assert_eq!(received, archive.len() as u64);
    verify_folder_archive(&archive)?;
    client
        .download_folder("docs/папка/empty", &root, "empty.zip", |_| Ok(()))
        .await?;
    assert_eq!(
        fs::read(root.root_path().join("empty.zip"))?,
        [b"PK\x05\x06".as_slice(), &[0; 18]].concat()
    );
    for (path, dest) in [
        ("docs/a.txt", "bad"),
        ("docs", "../bad"),
        ("docs", "root.zip"),
        ("../docs", "bad"),
    ] {
        assert!(
            client
                .download_folder(path, &root, dest, |_| Ok(()))
                .await
                .is_err()
        );
    }
    assert_eq!(fs::read(root.root_path().join("root.zip"))?, archive);
    assert!(!root.root_path().join("bad").exists());
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test]
async fn folder_planning_stops_on_cancellation_and_rejects_changes_before_open() -> Result {
    let fixture = Fixture::start("folder-plan").await?;
    let root = download_root(&fixture)?;
    let path = root.root_path().join("file");
    fs::write(&path, b"data")?;
    assert!(root.plan_folder("", || true).is_err());
    let plan = root.plan_folder("", || false)?;
    let entry = plan.entries().first().ok_or("missing file")?;
    fs::write(path, b"shorter or longer")?;
    assert!(plan.open_file(entry).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(fixture.root.join("storage"), root.root_path().join("link"))?;
        assert!(root.plan_folder("", || false).is_err());
    }
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test]
async fn cancellation_and_revocation_discard_partial_downloads_and_release_the_budget() -> Result {
    interrupted_download(false).await
}

#[tokio::test]
async fn cancelled_and_revoked_folder_downloads_leave_no_archive_or_budget_reservation() -> Result {
    interrupted_download(true).await
}

async fn interrupted_download(folder: bool) -> Result {
    let fixture = Fixture::with_auth("interrupted", AuthConfig::secure_default()).await?;
    let root = download_root(&fixture)?;
    fs::File::create(fixture.root.join("storage/large"))?.set_len(16 * 1024 * 1024)?;
    let client = fixture.pair().await?;
    let cancel = |progress: zeex_client::DownloadProgress| {
        if progress.received_bytes == 0 {
            return Ok(());
        }
        assert!(progress.received_bytes < progress.total_bytes);
        Err(zeex_client::RemoteError {
            code: "cancelled",
            message: "cancelled".into(),
        }
        .into())
    };
    let cancelled = if folder {
        client.download_folder("", &root, "copy", cancel).await
    } else {
        client
            .download_file("large", &root, "copy", None, cancel)
            .await
    };
    assert!(matches!(cancelled, Err(RemoteFailure::Transport(e)) if e.code == "cancelled"));
    assert!(!root.root_path().join("copy").exists());
    action(&client, SessionAction::GetSnapshot).await?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut signal = Some(tx);
    let report = |progress: zeex_client::DownloadProgress| {
        if progress.received_bytes > 0
            && let Some(tx) = signal.take()
        {
            assert!(progress.received_bytes < progress.total_bytes);
            let _ = tx.send(());
        }
        Ok(())
    };
    let download = async {
        if folder {
            client.download_folder("", &root, "copy", report).await
        } else {
            client
                .download_file("large", &root, "copy", None, report)
                .await
        }
    };
    let revoke = async {
        rx.await?;
        assert!(fixture.server.revoke_session(client.session_id()).await);
        Ok::<_, Box<dyn Error>>(())
    };
    let (result, revoked) = tokio::join!(download, revoke);
    revoked?;
    assert!(result.is_err());
    assert!(!root.root_path().join("copy").exists());
    timeout(Duration::from_secs(3), async {
        loop {
            if fixture.server.inflight_response_bytes_used() == 0
                && transfer_files_removed(&root.internal_temp_dir())?
            {
                return Ok::<_, std::io::Error>(());
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    fixture.server.disable().await;
    Ok(())
}
