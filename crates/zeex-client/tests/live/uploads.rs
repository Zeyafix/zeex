use std::error::Error;
use std::fs;
use std::time::Duration;

use tokio::time::{sleep, timeout};
use zeex_client::{BatchUploadOutcome, Client, RemoteFailure, SessionUpdate};
use zeex_core::{
    ConflictPolicy, ConflictResolution, CoreCommand, FsChangeKind, SessionAction, UploadOutcome,
    ZeexError,
};
use zeex_server::auth::AuthConfig;

use crate::support::{Fixture, Result, action, download_root, receive, transfer_files_removed};

#[tokio::test]
async fn uploads_stream_binary_and_empty_files_and_notify_an_independent_session() -> Result {
    let fixture = Fixture::start("upload").await?;
    let root = download_root(&fixture)?;
    let data: Vec<u8> = (0..=255).cycle().take(262_151).collect();
    fs::write(root.root_path().join("source"), &data)?;
    fs::write(root.root_path().join("empty"), [])?;
    let observer = fixture.pair().await?;
    let mut updates = observer.subscribe()?;
    let client = fixture.pair().await?;
    let mut sent = Vec::new();
    let path = "docs/файл.bin";
    let report = client
        .upload_file(&root, "source", path, None, |progress| {
            assert_eq!(progress.total_bytes, data.len() as u64);
            sent.push(progress.sent_bytes);
            Ok(())
        })
        .await?;
    assert_eq!(
        report,
        UploadOutcome::Stored {
            path: path.into(),
            overwritten_trash_item_id: None
        }
    );
    assert!(sent.is_sorted());
    assert!(sent.len() > 2);
    assert_eq!(sent.first(), Some(&0));
    assert_eq!(sent.last(), Some(&(data.len() as u64)));
    assert_eq!(fs::read(fixture.root.join("storage").join(path))?, data);
    assert_eq!(
        receive(&mut updates).await?,
        SessionUpdate::FsChanged {
            kind: FsChangeKind::Created,
            own_change: false,
            affected_paths: vec![path.into()],
            parent_directories: vec!["docs".into()],
        }
    );
    client
        .upload_file(&root, "empty", "zero", None, |_| Ok(()))
        .await?;
    assert_eq!(fs::metadata(fixture.root.join("storage/zero"))?.len(), 0);
    for (source, destination) in [
        ("../outside", "invalid"),
        ("source", "../outside"),
        ("source", ".zeex-temp/invalid"),
        ("source", ".zeex-trash/invalid"),
        ("source", "docs"),
        ("source", "not-here/file"),
    ] {
        assert!(
            client
                .upload_file(
                    &root,
                    source,
                    destination,
                    Some(ConflictPolicy::Overwrite),
                    |_| Ok(())
                )
                .await
                .is_err()
        );
    }
    assert!(fixture.root.join("storage/docs").is_dir());
    assert!(!fixture.root.join("outside").exists());
    assert!(!fixture.root.join("storage/invalid").exists());
    client.disconnect().await;
    observer.disconnect().await;
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test]
async fn upload_conflicts_preserve_originals_and_allow_restoring_an_overwrite() -> Result {
    let fixture = Fixture::with_auth("upload-conflict", AuthConfig::secure_default()).await?;
    let root = download_root(&fixture)?;
    fs::write(root.root_path().join("source"), b"replacement")?;
    let client = fixture.pair().await?;
    let target = fixture.root.join("storage/docs/a.txt");
    let upload = async |policy| {
        client
            .upload_file(&root, "source", "docs/a.txt", policy, |_| Ok(()))
            .await
    };
    assert!(matches!(
        upload(None).await,
        Err(RemoteFailure::Core(ZeexError::AlreadyExists { .. }))
    ));
    assert!(matches!(
        upload(Some(ConflictPolicy::Skip)).await?,
        UploadOutcome::Skipped { .. }
    ));
    assert!(
        matches!(upload(Some(ConflictPolicy::Rename)).await?, UploadOutcome::Stored { path, overwritten_trash_item_id: None } if path == "docs/a (1).txt")
    );
    assert_eq!(
        fs::read(fixture.root.join("storage/docs/a (1).txt"))?,
        b"replacement"
    );
    assert_eq!(fs::read(&target)?, b"a");
    let UploadOutcome::Stored {
        overwritten_trash_item_id: Some(previous),
        ..
    } = upload(Some(ConflictPolicy::Overwrite)).await?
    else {
        return Err("expected trash entry".into());
    };
    assert_eq!(fs::read(&target)?, b"replacement");
    client
        .execute(&CoreCommand::RestoreFromTrash {
            session_id: client.session_id().clone(),
            item_ids: vec![previous],
            conflict_resolution: Some(ConflictResolution {
                policy: ConflictPolicy::Overwrite,
                apply_to_all: false,
            }),
        })
        .await?;
    assert_eq!(fs::read(&target)?, b"a");
    client.disconnect().await;
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test]
async fn cancelled_and_revoked_uploads_never_publish_or_trash_the_original() -> Result {
    let fixture = Fixture::start("upload-interrupted").await?;
    let root = download_root(&fixture)?;
    fs::File::create(root.root_path().join("large"))?.set_len(16 * 1024 * 1024)?;
    let client = fixture.pair().await?;
    let cancelled = client
        .upload_file(
            &root,
            "large",
            "docs/a.txt",
            Some(ConflictPolicy::Overwrite),
            |progress| {
                if progress.sent_bytes > 256 * 1024 {
                    return Err(zeex_client::RemoteError {
                        code: "cancelled",
                        message: "cancelled".into(),
                    }
                    .into());
                }
                Ok(())
            },
        )
        .await;
    assert!(matches!(cancelled, Err(RemoteFailure::Transport(e)) if e.code == "cancelled"));
    action(&client, SessionAction::GetSnapshot).await?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut signal = Some(tx);
    let upload = client.upload_file(
        &root,
        "large",
        "docs/a.txt",
        Some(ConflictPolicy::Overwrite),
        |progress| {
            if progress.sent_bytes > 256 * 1024
                && let Some(tx) = signal.take()
            {
                let _ = tx.send(());
            }
            Ok(())
        },
    );
    let revoke = async {
        rx.await?;
        assert!(fixture.server.revoke_session(client.session_id()).await);
        Ok::<_, Box<dyn Error>>(())
    };
    let (result, revoked) = tokio::join!(upload, revoke);
    revoked?;
    assert!(result.is_err());
    let temp = fixture
        .root
        .join("storage")
        .join(zeex_core::INTERNAL_TEMP_DIR_NAME);
    timeout(Duration::from_secs(3), async {
        loop {
            if transfer_files_removed(&temp)? {
                return Ok::<_, std::io::Error>(());
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    assert_eq!(fs::read(fixture.root.join("storage/docs/a.txt"))?, b"a");
    assert!(
        !fixture
            .root
            .join("storage")
            .join(zeex_core::INTERNAL_TRASH_DIR_NAME)
            .exists()
    );
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test]
async fn folder_uploads_stream_nested_utf8_empty_trees_and_notify_other_sessions() -> Result {
    let fixture = Fixture::with_auth("folder-upload", AuthConfig::secure_default()).await?;
    let root = download_root(&fixture)?;
    let data: Vec<u8> = (0..=255).cycle().take(262_151).collect();
    let local_tree = root.root_path().join("tree");
    fs::create_dir_all(local_tree.join("папка/empty"))?;
    fs::write(local_tree.join("папка/файл.bin"), &data)?;
    fs::write(local_tree.join("zero"), [])?;
    fs::create_dir_all(root.root_path().join("empty_dir"))?;
    fs::write(root.root_path().join("plain"), b"file")?;
    fs::create_dir_all(root.root_path().join(".zeex-temp"))?;
    fs::write(root.root_path().join(".zeex-temp/private"), b"secret")?;
    let observer = fixture.pair().await?;
    let mut updates = observer.subscribe()?;
    let client = fixture.pair().await?;
    let mut sent = Vec::new();
    let outcome = client
        .upload_folder(&root, "tree", "docs/импорт", None, |progress| {
            sent.push(progress.sent_bytes);
            assert!(progress.sent_bytes <= progress.total_bytes);
            Ok(())
        })
        .await?;
    assert_eq!(
        outcome,
        UploadOutcome::Stored {
            path: "docs/импорт".into(),
            overwritten_trash_item_id: None
        }
    );
    assert!(sent.is_sorted());
    assert!(sent.len() > 2);
    assert_eq!(sent.first(), Some(&0));
    let imported = fixture.root.join("storage/docs/импорт");
    assert!(imported.join("папка/empty").is_dir());
    assert_eq!(fs::read(imported.join("папка/файл.bin"))?, data);
    assert_eq!(fs::metadata(imported.join("zero"))?.len(), 0);
    assert_eq!(
        receive(&mut updates).await?,
        SessionUpdate::FsChanged {
            kind: FsChangeKind::Created,
            own_change: false,
            affected_paths: vec!["docs/импорт".into()],
            parent_directories: vec!["docs".into()],
        }
    );
    client
        .upload_folder(&root, "empty_dir", "empty_out", None, |_| Ok(()))
        .await?;
    assert!(fixture.root.join("storage/empty_out").is_dir());
    client
        .upload_folder(&root, "", "all_root", None, |_| Ok(()))
        .await?;
    assert!(!fixture.root.join("storage/all_root/.zeex-temp").exists());
    for (source, destination) in [
        ("../outside", "bad"),
        ("tree", "../outside"),
        ("tree", ".zeex-temp/bad"),
        ("tree", ".zeex-trash/bad"),
        ("plain", "bad"),
        ("tree", "docs/a.txt"),
        ("tree", "missing/dir"),
    ] {
        assert!(
            client
                .upload_folder(
                    &root,
                    source,
                    destination,
                    Some(ConflictPolicy::Overwrite),
                    |_| Ok(())
                )
                .await
                .is_err(),
            "{source} -> {destination}"
        );
    }
    assert_eq!(fs::read(fixture.root.join("storage/docs/a.txt"))?, b"a");
    assert!(!fixture.root.join("storage/bad").exists());
    client.disconnect().await;
    observer.disconnect().await;
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test]
async fn folder_upload_conflicts_heal_observer_tabs_and_restore_from_trash() -> Result {
    let fixture = Fixture::with_auth("folder-conflict", AuthConfig::secure_default()).await?;
    let root = download_root(&fixture)?;
    let storage = fixture.root.join("storage");
    fs::create_dir_all(storage.join("docs/sub"))?;
    fs::write(storage.join("docs/sub/old.txt"), b"old")?;
    fs::create_dir_all(root.root_path().join("next/inner"))?;
    fs::write(root.root_path().join("next/inner/new.txt"), b"new")?;
    let observer = fixture.pair().await?;
    let mut updates = observer.subscribe()?;
    let tab = action(
        &observer,
        SessionAction::NavigateTo {
            path: "docs/sub".into(),
        },
    )
    .await?
    .active_tab_id;
    let client = fixture.pair().await?;
    let upload = async |policy| {
        client
            .upload_folder(&root, "next", "docs", policy, |_| Ok(()))
            .await
    };
    assert!(matches!(
        upload(None).await,
        Err(RemoteFailure::Core(ZeexError::AlreadyExists { .. }))
    ));
    assert!(matches!(
        upload(Some(ConflictPolicy::Skip)).await?,
        UploadOutcome::Skipped { path } if path == "docs"
    ));
    assert!(matches!(
        upload(Some(ConflictPolicy::Rename)).await?,
        UploadOutcome::Stored { path, overwritten_trash_item_id: None } if path == "docs (1)"
    ));
    assert_eq!(fs::read(storage.join("docs (1)/inner/new.txt"))?, b"new");
    let _ = receive(&mut updates).await?;
    let UploadOutcome::Stored {
        overwritten_trash_item_id: Some(trash_id),
        ..
    } = upload(Some(ConflictPolicy::Overwrite)).await?
    else {
        return Err("expected trashed folder".into());
    };
    assert_eq!(fs::read(storage.join("docs/inner/new.txt"))?, b"new");
    assert!(!storage.join("docs/sub").exists());
    assert_eq!(
        receive(&mut updates).await?,
        SessionUpdate::FsChanged {
            kind: FsChangeKind::Modified,
            own_change: false,
            affected_paths: vec!["docs".into()],
            parent_directories: vec![String::new()],
        }
    );
    assert_eq!(
        receive(&mut updates).await?,
        SessionUpdate::TabPathHealed {
            tab_id: tab,
            previous_path: "docs/sub".into(),
            current_path: "docs".into(),
        }
    );
    client
        .execute(&CoreCommand::RestoreFromTrash {
            session_id: client.session_id().clone(),
            item_ids: vec![trash_id],
            conflict_resolution: Some(ConflictResolution {
                policy: ConflictPolicy::Overwrite,
                apply_to_all: false,
            }),
        })
        .await?;
    assert_eq!(fs::read(storage.join("docs/sub/old.txt"))?, b"old");
    assert!(!storage.join("docs/inner").exists());
    client.disconnect().await;
    observer.disconnect().await;
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test]
async fn cancelled_and_revoked_folder_uploads_discard_staging_and_preserve_originals() -> Result {
    let fixture = Fixture::with_auth("folder-interrupted", AuthConfig::secure_default()).await?;
    let root = download_root(&fixture)?;
    let local = root.root_path().join("big");
    fs::create_dir(&local)?;
    fs::File::create(local.join("blob"))?.set_len(16 * 1024 * 1024)?;
    let client = fixture.pair().await?;
    let cancelled = client
        .upload_folder(
            &root,
            "big",
            "docs",
            Some(ConflictPolicy::Overwrite),
            |progress| {
                if progress.sent_bytes > 256 * 1024 {
                    return Err(zeex_client::RemoteError {
                        code: "cancelled",
                        message: "cancelled".into(),
                    }
                    .into());
                }
                Ok(())
            },
        )
        .await;
    assert!(matches!(cancelled, Err(RemoteFailure::Transport(e)) if e.code == "cancelled"));
    action(&client, SessionAction::GetSnapshot).await?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut signal = Some(tx);
    let upload = client.upload_folder(
        &root,
        "big",
        "docs",
        Some(ConflictPolicy::Overwrite),
        |progress| {
            if progress.sent_bytes > 256 * 1024
                && let Some(tx) = signal.take()
            {
                let _ = tx.send(());
            }
            Ok(())
        },
    );
    let revoke = async {
        rx.await?;
        assert!(fixture.server.revoke_session(client.session_id()).await);
        Ok::<_, Box<dyn Error>>(())
    };
    let (result, revoked) = tokio::join!(upload, revoke);
    revoked?;
    assert!(result.is_err());
    let temp = fixture
        .root
        .join("storage")
        .join(zeex_core::INTERNAL_TEMP_DIR_NAME);
    timeout(Duration::from_secs(3), async {
        loop {
            if transfer_files_removed(&temp)? {
                return Ok::<_, std::io::Error>(());
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    assert_eq!(fs::read(fixture.root.join("storage/docs/a.txt"))?, b"a");
    assert!(
        !fixture
            .root
            .join("storage")
            .join(zeex_core::INTERNAL_TRASH_DIR_NAME)
            .exists()
    );
    fixture.server.disable().await;
    Ok(())
}

async fn prepare_batch_upload(label: &str) -> Result<(Fixture, zeex_core::StorageRoot, Client)> {
    let fixture = Fixture::with_auth(label, AuthConfig::secure_default()).await?;
    let root = download_root(&fixture)?;
    let storage = fixture.root.join("storage");
    fs::write(storage.join("docs/b.txt"), b"old-b")?;
    fs::create_dir_all(storage.join("docs/sub"))?;
    fs::write(storage.join("docs/sub/keep.txt"), b"old-sub")?;
    for (name, body) in [
        ("fresh.txt", b"fresh".as_slice()),
        ("extra.txt", b"extra"),
        ("a.txt", b"new-a"),
        ("b.txt", b"new-b"),
    ] {
        fs::write(root.root_path().join(name), body)?;
    }
    fs::create_dir_all(root.root_path().join("sub"))?;
    fs::write(root.root_path().join("sub/fresh.txt"), b"new-sub")?;
    let client = fixture.pair().await?;
    Ok((fixture, root, client))
}

#[tokio::test]
async fn batch_uploads_enforce_single_and_apply_to_all_conflict_policies() -> Result {
    let (fixture, root, client) = prepare_batch_upload("upload-batch").await?;
    let storage = fixture.root.join("storage");
    let sources: Vec<String> = ["fresh.txt", "a.txt", "b.txt", "sub"]
        .into_iter()
        .map(String::from)
        .collect();
    let BatchUploadOutcome::ConflictRequired {
        completed,
        source,
        destination,
        remaining,
    } = client
        .upload_entries(&root, &sources, "docs", None, |_, _| Ok(()))
        .await?
    else {
        return Err("expected first conflict".into());
    };
    assert_eq!(completed.len(), 1);
    assert_eq!(
        (source.as_str(), destination.as_str()),
        ("a.txt", "docs/a.txt")
    );
    assert_eq!(remaining, ["a.txt", "b.txt", "sub"]);

    let resolve = |policy, apply_to_all| {
        Some(ConflictResolution {
            policy,
            apply_to_all,
        })
    };
    let BatchUploadOutcome::ConflictRequired {
        completed,
        source,
        remaining,
        ..
    } = client
        .upload_entries(
            &root,
            &remaining,
            "docs",
            resolve(ConflictPolicy::Rename, false),
            |_, _| Ok(()),
        )
        .await?
    else {
        return Err("expected second conflict after single rename".into());
    };
    assert_eq!((completed.len(), source.as_str()), (1, "b.txt"));
    assert_eq!(remaining, ["b.txt", "sub"]);

    let overwrite_all = resolve(ConflictPolicy::Overwrite, true);
    let BatchUploadOutcome::Completed {
        entries,
        applied_to_all_policy,
    } = client
        .upload_entries(&root, &remaining, "docs", overwrite_all, |_, _| Ok(()))
        .await?
    else {
        return Err("expected apply_to_all completion".into());
    };
    assert_eq!(applied_to_all_policy, Some(ConflictPolicy::Overwrite));
    let trash_ids: Vec<_> = entries
        .iter()
        .filter_map(|entry| match entry {
            UploadOutcome::Stored {
                overwritten_trash_item_id,
                ..
            } => overwritten_trash_item_id.clone(),
            UploadOutcome::Skipped { .. } => None,
        })
        .collect();
    assert_eq!(trash_ids.len(), 2);
    assert_eq!(fs::read(storage.join("docs/b.txt"))?, b"new-b");
    assert_eq!(fs::read(storage.join("docs/sub/fresh.txt"))?, b"new-sub");
    client
        .execute(&CoreCommand::RestoreFromTrash {
            session_id: client.session_id().clone(),
            item_ids: trash_ids,
            conflict_resolution: overwrite_all,
        })
        .await?;
    assert_eq!(fs::read(storage.join("docs/b.txt"))?, b"old-b");
    assert_eq!(fs::read(storage.join("docs/sub/keep.txt"))?, b"old-sub");
    client.disconnect().await;
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test]
async fn batch_upload_preserves_one_shot_policy_across_non_colliding_entries() -> Result {
    let (fixture, root, client) = prepare_batch_upload("upload-batch-oneshot").await?;
    let one_shot: Vec<String> = ["extra.txt", "a.txt", "b.txt"]
        .into_iter()
        .map(String::from)
        .collect();
    let skip_once = Some(ConflictResolution {
        policy: ConflictPolicy::Skip,
        apply_to_all: false,
    });
    let BatchUploadOutcome::ConflictRequired {
        completed,
        source,
        remaining,
        ..
    } = client
        .upload_entries(&root, &one_shot, "docs", skip_once, |_, _| Ok(()))
        .await?
    else {
        return Err("expected non-colliding item to preserve one-shot resolution".into());
    };
    assert_eq!((completed.len(), source.as_str()), (2, "b.txt"));
    assert_eq!(remaining, ["b.txt"]);
    client.disconnect().await;
    fixture.server.disable().await;
    Ok(())
}
