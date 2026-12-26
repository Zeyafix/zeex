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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clipboard_queue_projects_entries_row_markers_and_supports_item_removal_over_pc_access()
-> Result {
    let (root, server, pair) = fixture("clipboard-visibility").await?;
    let storage = root.0.join("storage");
    fs::write(storage.join("000-alpha.txt"), b"alpha")?;
    fs::write(storage.join("001-beta.txt"), b"beta")?;

    let client = connect_manual_and_approve(&server, &pair.url).await?;
    let _ = folder(&client)?;

    client
        .input
        .try_send(Input::Action(zeex_core::SessionAction::SelectMany {
            paths: vec!["000-alpha.txt".into(), "001-beta.txt".into()],
        }))?;
    let _ = folder(&client)?;

    client
        .input
        .try_send(Input::Action(zeex_core::SessionAction::CutSelected))?;
    let after_cut = super::tests::folder_update(&client)?;
    let clip = after_cut
        .toolbar
        .clipboard
        .as_ref()
        .ok_or("expected clipboard view after cut")?;
    assert_eq!(clip.mode, zeex_core::ClipboardMode::Cut);
    assert_eq!(clip.count, 2);
    assert_eq!(clip.summary, "Cut 2 items: 000-alpha.txt, 001-beta.txt");
    assert!(
        after_cut
            .window
            .rows
            .iter()
            .find(|r| r.path == "000-alpha.txt")
            .is_some_and(|r| r.clipboard_state == Some(zeex_core::ClipboardMode::Cut))
    );

    client
        .input
        .try_send(Input::RemoveClipboardEntry("000-alpha.txt".into()))?;
    let after_remove_one = super::tests::folder_update(&client)?;
    let remaining = after_remove_one
        .toolbar
        .clipboard
        .as_ref()
        .ok_or("expected one clipboard item remaining")?;
    assert_eq!(remaining.count, 1);
    assert_eq!(remaining.summary, "Cut: 001-beta.txt");
    assert!(
        after_remove_one
            .window
            .rows
            .iter()
            .find(|r| r.path == "000-alpha.txt")
            .is_some_and(|r| r.clipboard_state.is_none())
    );
    assert!(
        after_remove_one
            .window
            .rows
            .iter()
            .find(|r| r.path == "001-beta.txt")
            .is_some_and(|r| r.clipboard_state == Some(zeex_core::ClipboardMode::Cut))
    );

    client
        .input
        .try_send(Input::RemoveClipboardEntry("001-beta.txt".into()))?;
    let after_remove_last = super::tests::folder_update(&client)?;
    assert!(after_remove_last.toolbar.clipboard.is_none());
    assert_eq!(after_remove_last.toolbar.clipboard_count, 0);
    assert!(
        after_remove_last
            .window
            .rows
            .iter()
            .find(|r| r.path == "001-beta.txt")
            .is_some_and(|r| r.clipboard_state.is_none())
    );

    client.close();
    server.disable().await;
    Ok(())
}
