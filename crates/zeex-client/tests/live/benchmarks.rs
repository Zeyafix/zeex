use std::fs;

use zeex_core::{CoreCommand, CoreEvent, SessionAction, UploadOutcome};
use zeex_server::auth::AuthConfig;

use crate::support::{Fixture, Result, action, download_root};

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
