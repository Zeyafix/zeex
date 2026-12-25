#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::time::{sleep, timeout};
use zeex_client::{
    BatchUploadOutcome, Client, Endpoint, MAX_PENDING_UPDATES, RemoteFailure, SessionUpdate,
    SessionUpdates, discover_lan_phones_at,
};
use zeex_core::{
    ConflictPolicy, ConflictResolution, CoreCommand, CoreEvent, FsChangeKind, SessionAction,
    SessionId, SessionSnapshot, UploadOutcome, ZeexError,
};
use zeex_server::auth::{AuthConfig, PairingChallengeKind, QrPairingPayload};
use zeex_server::server::{DiscoveryConfig, PcAccessServer};
use zeex_server::transport::NetworkIdentity;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;
static FIXTURE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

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
        let sequence = FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let root = temp.join(format!(
            "client-{label}-{}-{}-{sequence}",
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
        let pending = Endpoint::start_manual_pairing(&self.endpoint.url(), None, None).await?;
        let expected_code = pending.verification_code().map(ToOwned::to_owned);
        let phone = SessionId::new("phone")?;
        let CoreEvent::PendingPcPairingsListed { requests, .. } = self
            .server
            .execute_phone_command(CoreCommand::ListPendingPcPairings {
                session_id: phone.clone(),
            })
            .await?
        else {
            return Err("expected pending pairing list".into());
        };
        let matched = requests
            .iter()
            .find(|item| item.challenge_id == pending.challenge_id())
            .ok_or("missing pending manual pairing on phone")?;
        assert_eq!(matched.verification_code, expected_code);
        self.server
            .execute_phone_command(CoreCommand::ApprovePcPairing {
                session_id: phone,
                challenge_id: pending.challenge_id().to_owned(),
                verification_nonce: None,
                observed_cert_sha256: None,
                client_label: None,
            })
            .await?;
        Ok(pending.claim().await?.ok_or("expected approved client")?)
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

fn download_root(fixture: &Fixture) -> Result<zeex_core::StorageRoot> {
    let root = fixture.root.join("downloads");
    fs::create_dir(&root)?;
    Ok(zeex_core::StorageRoot::new(root)?)
}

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "release HTTPS transfer of 65,536 ZIP entries"]
async fn measure_large_folder_download() -> Result {
    use std::io::{Read, Seek, SeekFrom};
    let fixture = Fixture::with_auth("folder-large", AuthConfig::secure_default()).await?;
    let root = download_root(&fixture)?;
    let source = fixture.root.join("storage/tree");
    fs::create_dir(&source)?;
    for i in 0..256_u16 {
        let dir = source.join(format!("{i:03}"));
        fs::create_dir(&dir)?;
        for j in 0..255_u8 {
            fs::write(dir.join(format!("{j:03}.bin")), [j; 256])?;
        }
    }
    let client = fixture.pair().await?;
    let started = std::time::Instant::now();
    let mut frames = 0_usize;
    let result = client
        .download_folder("tree", &root, "tree.zip", |_| {
            frames += 1;
            Ok(())
        })
        .await?;
    eprintln!(
        "entries=65536 bytes={} progress={frames} elapsed={:?}",
        result.received_bytes,
        started.elapsed()
    );
    let path = root.root_path().join("tree.zip");
    let mut file = fs::File::open(&path)?;
    assert_eq!(file.metadata()?.len(), result.total_bytes);
    let mut footer = [0; 98];
    file.seek(SeekFrom::End(-98))?;
    file.read_exact(&mut footer)?;
    assert!(footer.starts_with(b"PK\x06\x06"));
    assert_eq!(footer.get(32..40), Some(65536_u64.to_le_bytes().as_slice()));
    assert_eq!(footer.get(56..60), Some(b"PK\x06\x07".as_slice()));
    assert_eq!(footer.get(76..80), Some(b"PK\x05\x06".as_slice()));
    #[cfg(windows)]
    {
        let reports = fixture.root.join("../reports");
        fs::create_dir_all(&reports)?;
        fs::copy(&path, reports.join("folder-65536.zip"))?;
    }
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "release HTTPS transfer of 2 GiB requiring 4 GiB of free storage"]
async fn measure_large_file_download() -> Result {
    measure_large_file_transfer(false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "release HTTPS transfer of 2 GiB requiring 4 GiB of free storage"]
async fn measure_large_file_upload() -> Result {
    measure_large_file_transfer(true).await
}

async fn measure_large_file_transfer(upload: bool) -> Result {
    use std::io::{Read, Write};
    use zeex_core::STREAM_COPY_BUFFER_BYTES;
    const SIZE: u64 = 2 * 1024 * 1024 * 1024;
    let fixture = Fixture::with_auth("file-bench", AuthConfig::secure_default()).await?;
    let root = download_root(&fixture)?;
    let phone = fixture.root.join("storage");
    let (from, to) = if upload {
        (root.root_path(), phone.as_path())
    } else {
        (phone.as_path(), root.root_path())
    };
    let mut source = fs::File::create(from.join("large"))?;
    let mut block = vec![0; STREAM_COPY_BUFFER_BYTES];
    for index in 0..SIZE / STREAM_COPY_BUFFER_BYTES as u64 {
        block.fill(index.to_le_bytes()[0]);
        source.write_all(&block)?;
    }
    drop(source);
    let client = fixture.pair().await?;
    let mut peak_reserved = 0;
    let start = std::time::Instant::now();
    if upload {
        let mut sent = 0;
        let result = client
            .upload_file(&root, "large", "copy", None, |progress| {
                assert!(progress.sent_bytes - sent <= STREAM_COPY_BUFFER_BYTES as u64);
                sent = progress.sent_bytes;
                Ok(())
            })
            .await?;
        assert!(matches!(result, UploadOutcome::Stored { .. }));
        assert_eq!(sent, SIZE);
    } else {
        let report = client
            .download_file("large", &root, "copy", None, |_| {
                peak_reserved = peak_reserved.max(fixture.server.inflight_response_bytes_used());
                Ok(())
            })
            .await?;
        assert_eq!(report.received_bytes, SIZE);
        assert_eq!(peak_reserved, STREAM_COPY_BUFFER_BYTES);
    }
    let elapsed = start.elapsed().as_millis();
    client.disconnect().await;
    fixture.server.disable().await;
    let mut copy = fs::File::open(to.join("copy"))?;
    assert_eq!(copy.metadata()?.len(), SIZE);
    for index in 0..SIZE / STREAM_COPY_BUFFER_BYTES as u64 {
        copy.read_exact(&mut block)?;
        assert!(block.iter().all(|byte| *byte == index.to_le_bytes()[0]));
    }
    println!(
        "{}",
        serde_json::json!({
            "file_bytes": SIZE, "https_ms": elapsed, "peak_response_budget_bytes": (!upload).then_some(peak_reserved),
            "upload": upload, "block_bytes": STREAM_COPY_BUFFER_BYTES,
            "blocks_verified": SIZE / STREAM_COPY_BUFFER_BYTES as u64,
        })
    );
    Ok(())
}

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

fn transfer_files_removed(dir: &Path) -> std::io::Result<bool> {
    if dir.exists() {
        for entry in fs::read_dir(dir)? {
            let name = entry?.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("stage-") || name.ends_with(".tmp") {
                return Ok(false);
            }
        }
    }
    Ok(true)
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "release HTTPS upload of 65,536 entries"]
async fn measure_large_folder_upload() -> Result {
    let fixture = Fixture::with_auth("folder-upload-large", AuthConfig::secure_default()).await?;
    let root = download_root(&fixture)?;
    let source = root.root_path().join("tree");
    fs::create_dir(&source)?;
    for i in 0..256_u16 {
        let dir = source.join(format!("{i:03}"));
        fs::create_dir(&dir)?;
        for j in 0..255_u8 {
            fs::write(dir.join(format!("{j:03}.bin")), [j; 256])?;
        }
    }
    let client = fixture.pair().await?;
    let started = std::time::Instant::now();
    let mut frames = 0_usize;
    let mut total = 0_u64;
    let outcome = client
        .upload_folder(&root, "tree", "imported", None, |progress| {
            frames += 1;
            total = progress.sent_bytes;
            Ok(())
        })
        .await?;
    eprintln!(
        "entries=65536 bytes={total} progress={frames} elapsed={:?}",
        started.elapsed()
    );
    assert_eq!(
        outcome,
        UploadOutcome::Stored {
            path: "imported".into(),
            overwritten_trash_item_id: None
        }
    );
    let target = fixture.root.join("storage/imported");
    for i in [0_u16, 127, 255] {
        for j in [0_u8, 128, 254] {
            assert_eq!(
                fs::read(target.join(format!("{i:03}/{j:03}.bin")))?,
                [j; 256]
            );
        }
    }
    client.disconnect().await;
    fixture.server.disable().await;
    Ok(())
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
async fn manual_sas_keeps_tabs_selection_and_clipboard_alive_until_disconnect() -> Result {
    let fixture = Fixture::start("commands").await?;
    let pending = Endpoint::start_manual_pairing(&fixture.endpoint.url(), None, None).await?;
    let sas = pending
        .verification_code()
        .ok_or("missing HTTPS SAS verification code")?;
    assert_eq!(sas.len(), 7);
    let phone = SessionId::new("phone")?;
    let CoreEvent::PendingPcPairingsListed { requests, .. } = fixture
        .server
        .execute_phone_command(CoreCommand::ListPendingPcPairings {
            session_id: phone.clone(),
        })
        .await?
    else {
        return Err("expected pending pairings".into());
    };
    assert_eq!(
        requests
            .iter()
            .find(|r| r.challenge_id == pending.challenge_id())
            .and_then(|r| r.verification_code.as_deref()),
        Some(sas)
    );
    fixture
        .server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: phone,
            challenge_id: pending.challenge_id().to_owned(),
            verification_nonce: None,
            observed_cert_sha256: None,
            client_label: None,
        })
        .await?;
    let client = pending.claim().await?.ok_or("expected approved client")?;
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
        pending.claim().await,
        Err(RemoteFailure::Api { error, .. }) if error.code == "challenge_not_found"
    ));
    fixture.server.disable().await;
    Ok(())
}

#[tokio::test]
async fn qr_requires_phone_approval_verifies_cert_and_revocation_ends_only_the_bound_session()
-> Result {
    let fixture = Fixture::start("qr").await?;
    let url = fixture.endpoint.url();
    let phone = SessionId::new("phone")?;
    let rejected = Endpoint::start_qr_pairing(&url, None, None).await?;
    assert!(rejected.claim().await?.is_none());
    fixture
        .server
        .execute_phone_command(CoreCommand::RejectPcPairing {
            session_id: phone.clone(),
            challenge_id: rejected.challenge_id().to_owned(),
        })
        .await?;
    assert!(matches!(
        rejected.claim().await,
        Err(RemoteFailure::Transport(err)) if err.code == "pairing_rejected"
    ));

    let mitm_challenge = Endpoint::start_qr_pairing(&url, None, Some("MITM Test".into())).await?;
    let mitm_qr = QrPairingPayload::parse(mitm_challenge.qr_payload())?;
    assert!(
        fixture
            .server
            .execute_phone_command(CoreCommand::ApprovePcPairing {
                session_id: phone.clone(),
                challenge_id: mitm_qr.challenge_id,
                verification_nonce: Some(mitm_qr.verification_nonce),
                observed_cert_sha256: Some("00".repeat(32)),
                client_label: None,
            })
            .await
            .is_err()
    );
    assert!(matches!(
        mitm_challenge.claim().await,
        Err(RemoteFailure::Transport(err)) if err.code == "pairing_rejected"
    ));

    let challenge = Endpoint::start_qr_pairing(&url, None, Some("ZeEx Windows".into())).await?;
    assert!(!format!("{challenge:?}").contains("zx_clm_"));
    let qr = QrPairingPayload::parse(challenge.qr_payload())?;
    assert!(qr.cert_sha256.is_some());
    fixture
        .server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: phone,
            challenge_id: qr.challenge_id,
            verification_nonce: Some(qr.verification_nonce),
            observed_cert_sha256: qr.cert_sha256,
            client_label: None,
        })
        .await?;
    let first = challenge.claim().await?.ok_or("expected approved client")?;
    let second = fixture.pair().await?;
    assert_ne!(first.session_id(), second.session_id());
    for command in [
        CoreCommand::ListPendingPcPairings {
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
        let pending = Endpoint::start_manual_pairing(
            &format!("http://127.0.0.1:{port}"),
            None,
            Some("HTTP Client".into()),
        )
        .await?;
        assert!(pending.verification_code().is_none());
        let phone = SessionId::new("phone")?;
        server
            .execute_phone_command(CoreCommand::ApprovePcPairing {
                session_id: phone,
                challenge_id: pending.challenge_id().to_owned(),
                verification_nonce: None,
                observed_cert_sha256: None,
                client_label: None,
            })
            .await?;
        let client = pending.claim().await?.ok_or("expected http client")?;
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
    let url = format!("http://{}", listener.local_addr()?);
    let mut version = zeex_core::ContractVersion::current();
    version.minor += 1;
    let (reply, pair) = tokio::join!(
        answer_health(&listener, version),
        Endpoint::start_manual_pairing(&url, None, None)
    );
    reply?;
    assert!(matches!(
        pair,
        Err(RemoteFailure::Transport(error)) if error.code == "incompatible_contract_version"
    ));
    Ok(())
}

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

#[tokio::test]
async fn expired_challenges_cancelled_requests_and_wrong_pins_never_open_a_session() -> Result {
    let fixture = Fixture::start("pairing-errors").await?;
    let server = &fixture.server;
    let leaf = server.leaf_sha256_bytes().await.ok_or("missing leaf")?;
    let expired = server
        .with_auth_mut(|auth| {
            auth.create_pairing_challenge(
                "127.0.0.1",
                PairingChallengeKind::Qr,
                "expired",
                zeex_core::TransportSecurityMode::Tls,
                None,
                Some(leaf),
                1,
            )
        })
        .await?;
    assert!(matches!(
        server
            .with_auth_mut(|auth| auth.claim_pairing_challenge(
                "127.0.0.1",
                &expired.challenge_id,
                &expired.claim_secret,
                PcAccessServer::now_unix_secs(),
            ))
            .await?,
        zeex_server::auth::PairingClaimOutcome::Expired
    ));

    let url = fixture.endpoint.url();
    let wrong_pin = "00".repeat(32);
    assert!(matches!(
        Endpoint::start_manual_pairing(&url, Some(&wrong_pin), None).await,
        Err(RemoteFailure::Transport(error)) if error.code == "tls_verification_failed"
    ));
    assert!(server.with_auth(|auth| auth.session_ids().is_empty()).await);

    let cancelled = Endpoint::start_manual_pairing(&url, None, Some("Cancel PC".into())).await?;
    let phone = SessionId::new("phone")?;
    let CoreEvent::PendingPcPairingsListed { requests, .. } = server
        .execute_phone_command(CoreCommand::ListPendingPcPairings {
            session_id: phone.clone(),
        })
        .await?
    else {
        return Err("expected pending list".into());
    };
    assert_eq!(requests.len(), 1);
    assert!(cancelled.cancel().await?);
    let CoreEvent::PendingPcPairingsListed {
        requests: after_cancel,
        ..
    } = server
        .execute_phone_command(CoreCommand::ListPendingPcPairings { session_id: phone })
        .await?
    else {
        return Err("expected pending list after cancel".into());
    };
    assert_eq!(after_cancel, Vec::new());

    let client = fixture.pair().await?;
    client.disconnect().await;
    server.disable().await;
    Ok(())
}

#[tokio::test]
async fn lan_discovery_finds_multiple_phones_and_stops_on_disable() -> Result {
    let first = Fixture::start("disc-one").await?;
    let second = Fixture::start("disc-two").await?;
    first.server.set_device_name("Galaxy A32").await;
    second.server.set_device_name("Pixel 8").await;
    first
        .server
        .set_discovery_config(DiscoveryConfig::Custom("127.0.0.1:0".parse()?))
        .await;
    second
        .server
        .set_discovery_config(DiscoveryConfig::Custom("127.0.0.1:0".parse()?))
        .await;
    let addr_a = first
        .server
        .discovery_addr()
        .await
        .ok_or("missing discovery addr a")?;
    let addr_b = second
        .server
        .discovery_addr()
        .await
        .ok_or("missing discovery addr b")?;

    let discovered = discover_lan_phones_at(&[addr_a, addr_b], Duration::from_millis(250)).await?;
    assert_eq!(discovered.len(), 2);
    assert_eq!(
        discovered.first().map(|item| item.device_name.as_str()),
        Some("Galaxy A32")
    );
    assert_eq!(
        discovered.get(1).map(|item| item.device_name.as_str()),
        Some("Pixel 8")
    );

    let first_url = discovered
        .first()
        .map(|item| item.url.clone())
        .ok_or("missing first url")?;
    let qr_pairing =
        Endpoint::start_qr_pairing(&first_url, None, Some("Discovered PC".into())).await?;
    let parsed_qr = QrPairingPayload::parse(qr_pairing.qr_payload())?;
    first
        .server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: SessionId::new("phone")?,
            challenge_id: parsed_qr.challenge_id,
            verification_nonce: Some(parsed_qr.verification_nonce),
            observed_cert_sha256: parsed_qr.cert_sha256,
            client_label: None,
        })
        .await?;
    let client = qr_pairing
        .claim()
        .await?
        .ok_or("expected discovered QR client")?;
    assert!(client.pinned_fingerprint().is_some());
    client.disconnect().await;

    first.server.disable().await;
    assert!(first.server.discovery_addr().await.is_none());
    let remaining = discover_lan_phones_at(&[addr_a, addr_b], Duration::from_millis(200)).await?;
    assert_eq!(remaining.len(), 1);
    assert_eq!(
        remaining.first().map(|item| item.device_name.as_str()),
        Some("Pixel 8")
    );

    second.server.disable().await;
    Ok(())
}
