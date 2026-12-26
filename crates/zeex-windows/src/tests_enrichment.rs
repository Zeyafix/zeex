use std::fs;
use std::path::Path;
use std::sync::Arc;

use zeex_core::{DecodedVideoThumbnail, VideoThumbnailProvider};

use super::connection::{Input, Update};
use super::tests::{connect_manual_and_approve, fixture, folder, next};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Debug)]
struct TestVideoThumbnailProvider;

impl VideoThumbnailProvider for TestVideoThumbnailProvider {
    fn extract_thumbnail(
        &self,
        resolved_path: &Path,
        max_dimension: u32,
    ) -> Option<DecodedVideoThumbnail> {
        let bytes = fs::read(resolved_path).ok()?;
        if bytes.starts_with(b"CORRUPT") {
            return None;
        }
        let width = max_dimension.min(64);
        let height = (width * 9 / 16).max(1);
        let mut rgba_bytes = Vec::with_capacity(usize::try_from(width * height * 4).ok()?);
        for y in 0..height {
            for x in 0..width {
                let r = u8::try_from((x * 255) / width.max(1)).unwrap_or(0);
                let g = u8::try_from((y * 255) / height.max(1)).unwrap_or(0);
                rgba_bytes.extend_from_slice(&[r, g, 180, 255]);
            }
        }
        Some(DecodedVideoThumbnail {
            width,
            height,
            rgba_bytes,
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn video_thumbnails_stream_over_pc_access_and_fallback_when_provider_absent() -> Result {
    let (root, server, pair) = fixture("video-thumbnails").await?;
    let storage = root.0.join("storage");
    fs::write(storage.join("sample_clip.mp4"), b"valid-mp4-data")?;
    fs::write(storage.join("corrupt_clip.mkv"), b"CORRUPT-video")?;
    fs::write(storage.join("zero_clip.webm"), b"")?;

    let client = connect_manual_and_approve(&server, &pair.url).await?;
    let win = folder(&client)?;
    let rev = win.revision.clone();

    client.input.try_send(Input::LoadThumbnail {
        generation: 1,
        revision: rev.clone(),
        path: "sample_clip.mp4".into(),
        max_size: 96,
    })?;
    loop {
        match next(&client)? {
            Update::ThumbnailFailed {
                generation,
                revision,
                path,
            } if path == "sample_clip.mp4" => {
                assert_eq!(generation, 1);
                assert_eq!(revision, rev);
                break;
            }
            Update::ThumbnailLoaded { path, .. } if path == "sample_clip.mp4" => {
                return Err("expected graceful failure when video provider is not attached".into());
            }
            _ => {}
        }
    }

    server
        .with_runtime(|core| {
            core.set_video_thumbnail_provider(Some(Arc::new(TestVideoThumbnailProvider)))
        })
        .await?;

    client.input.try_send(Input::LoadThumbnail {
        generation: 2,
        revision: rev.clone(),
        path: "sample_clip.mp4".into(),
        max_size: 96,
    })?;
    loop {
        match next(&client)? {
            Update::ThumbnailLoaded {
                generation,
                revision,
                path,
                width,
                height,
                is_video,
                rgba_bytes,
            } if path == "sample_clip.mp4" => {
                assert_eq!(generation, 2);
                assert_eq!(revision, rev);
                assert!(is_video);
                assert_eq!((width, height), (64, 36));
                assert_eq!(rgba_bytes.len(), 64 * 36 * 4);
                break;
            }
            Update::ThumbnailFailed { path, .. } if path == "sample_clip.mp4" => {
                return Err("expected video thumbnail to load when provider is attached".into());
            }
            _ => {}
        }
    }

    for bad_name in ["corrupt_clip.mkv", "zero_clip.webm"] {
        client.input.try_send(Input::LoadThumbnail {
            generation: 2,
            revision: rev.clone(),
            path: bad_name.into(),
            max_size: 96,
        })?;
        loop {
            match next(&client)? {
                Update::ThumbnailFailed { path, .. } if path == bad_name => break,
                Update::ThumbnailLoaded { path, .. } if path == bad_name => {
                    return Err(format!("expected {bad_name} to fail cleanly").into());
                }
                _ => {}
            }
        }
    }

    client.close();
    server.disable().await;
    Ok(())
}
