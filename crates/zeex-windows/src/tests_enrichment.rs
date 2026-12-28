use std::fs;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zeex_core::{
    CoreRuntime, DecodedVideoThumbnail, ThumbnailDiskCacheSettings, VideoThumbnailProvider,
};
use zeex_server::{
    server::{PcAccessCoordinator, PcAccessServer},
    transport::NetworkIdentity,
};

use super::connection::{Input, Pairing, Update};
use super::tests::{Root, connect_manual_and_approve, fixture, folder, make_test_png, next};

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn per_tab_text_and_image_views_switch_and_restore_over_pc_access() -> Result {
    let (root, server, pair) = fixture("tab-views-pc").await?;
    let storage = root.0.join("storage");
    fs::write(storage.join("000-draft.txt"), b"initial")?;
    fs::write(storage.join("001-img.png"), make_test_png(16, 12))?;

    let client = connect_manual_and_approve(&server, &pair.url).await?;
    let initial = super::tests::folder_update(&client)?;
    let tab1 = initial.navigation.active;

    client
        .input
        .try_send(Input::OpenText("000-draft.txt".into()))?;
    let doc_id = loop {
        match next(&client)? {
            Update::TextOpened(opened) => match *opened {
                super::connection::TextOpenUpdate::Editable { document_id, .. } => {
                    break document_id;
                }
                super::connection::TextOpenUpdate::ReadOnly { .. } => {
                    return Err("expected editable text".into());
                }
            },
            Update::Navigation(_) => {}
            _ => return Err("unexpected update waiting for TextOpened".into()),
        }
    };

    client.input.try_send(Input::UpdateText {
        document_id: doc_id.clone(),
        content: "unsaved draft".into(),
    })?;
    let dirty_nav = loop {
        match next(&client)? {
            Update::Navigation(nav) if nav.tabs.iter().any(|t| t.dirty) => break *nav,
            Update::TextSynced(_) | Update::Navigation(_) => {}
            _ => return Err("unexpected update waiting for dirty nav".into()),
        }
    };
    assert!(dirty_nav.tabs.first().is_some_and(|t| t.dirty));

    client
        .input
        .try_send(Input::Navigate(zeex_ui::NavigationAction::New, 0))?;
    let tab2_folder = super::tests::folder_update(&client)?;
    assert_ne!(tab2_folder.navigation.active, tab1);

    client.input.try_send(Input::OpenImage {
        request_id: 1,
        path: "001-img.png".into(),
        max_width: 256,
        max_height: 256,
        reduced_motion: true,
    })?;
    let img_nav = loop {
        match next(&client)? {
            Update::Navigation(nav)
                if matches!(
                    nav.active_view,
                    zeex_core::TabActiveView::ImageViewer { .. }
                ) =>
            {
                break *nav;
            }
            Update::ImageLoaded(_) | Update::Navigation(_) => {}
            _ => return Err("unexpected update waiting for image nav".into()),
        }
    };
    assert_eq!(img_nav.tabs.len(), 2);

    client.input.try_send(Input::Navigate(
        zeex_ui::NavigationAction::Switch { id: tab1 },
        0,
    ))?;
    let back_to_tab1 = super::tests::folder_update(&client)?;
    assert!(matches!(
        back_to_tab1.navigation.active_view,
        zeex_core::TabActiveView::TextEditor { is_dirty: true, .. }
    ));

    client.input.try_send(Input::GetOpenText(doc_id))?;
    let restored = loop {
        match next(&client)? {
            Update::TextOpened(opened) => break *opened,
            Update::Navigation(_) => {}
            _ => return Err("unexpected update waiting for GetOpenText".into()),
        }
    };
    match restored {
        super::connection::TextOpenUpdate::Editable { snapshot, .. } => {
            assert_eq!(snapshot.content, "unsaved draft");
            assert!(snapshot.is_dirty);
        }
        super::connection::TextOpenUpdate::ReadOnly { .. } => {
            return Err("expected editable restored text".into());
        }
    }

    client.close();
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn step_image_siblings_handles_boundaries_and_concurrent_deletion_over_pc_access() -> Result {
    let (root, server, pair) = fixture("img-step-pc").await?;
    let storage = root.0.join("storage");
    fs::write(storage.join("01-first.png"), make_test_png(12, 8))?;
    fs::write(storage.join("02-second.png"), make_test_png(14, 10))?;
    fs::write(storage.join("03-third.png"), make_test_png(16, 12))?;
    fs::write(storage.join("notes.txt"), b"ignored")?;

    let client = connect_manual_and_approve(&server, &pair.url).await?;
    let _ = super::tests::folder_update(&client)?;

    client.input.try_send(Input::OpenImage {
        request_id: 1,
        path: "01-first.png".into(),
        max_width: 256,
        max_height: 256,
        reduced_motion: true,
    })?;
    let loaded = loop {
        if let Update::ImageLoaded(view) = next(&client)? {
            break view;
        }
    };
    assert_eq!(loaded.request_id, 1);
    assert_eq!(
        loaded.siblings.as_ref().map(|s| (s.position, s.total)),
        Some((1, 3))
    );

    client.input.try_send(Input::StepImage {
        request_id: 2,
        current_path: "01-first.png".into(),
        direction: zeex_core::ImageNavigationDirection::Previous,
        steps: 1,
        max_width: 256,
        max_height: 256,
        reduced_motion: true,
    })?;
    loop {
        if let Update::ImageBoundary {
            request_id,
            direction,
            siblings,
        } = next(&client)?
        {
            assert_eq!(request_id, 2);
            assert_eq!(direction, zeex_core::ImageNavigationDirection::Previous);
            assert_eq!(siblings.position, 1);
            break;
        }
    }

    fs::remove_file(storage.join("02-second.png"))?;
    client.input.try_send(Input::StepImage {
        request_id: 3,
        current_path: "01-first.png".into(),
        direction: zeex_core::ImageNavigationDirection::Next,
        steps: 1,
        max_width: 256,
        max_height: 256,
        reduced_motion: true,
    })?;
    let jumped = loop {
        if let Update::ImageLoaded(view) = next(&client)? {
            break view;
        }
    };
    assert_eq!(jumped.request_id, 3);
    assert_eq!(jumped.path, "03-third.png");
    assert_eq!(
        jumped.siblings.as_ref().map(|s| (s.position, s.total)),
        Some((2, 2))
    );

    client.close();
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn image_prefetch_rapid_multi_step_and_rotation_invalidation_work_over_pc_access() -> Result {
    let (root, server, pair) = fixture("image-prefetch-step").await?;
    let storage = root.0.join("storage");
    let sample_a = make_test_png(12, 8);
    let sample_b = make_test_png(10, 6);
    let sample_c = make_test_png(8, 12);
    let sample_d = make_test_png(14, 10);
    fs::write(storage.join("01.png"), &sample_a)?;
    fs::write(storage.join("02.png"), &sample_b)?;
    fs::write(storage.join("03.png"), &sample_c)?;
    fs::write(storage.join("04.png"), &sample_d)?;

    let client = connect_manual_and_approve(&server, &pair.url).await?;
    let _ = super::tests::folder_update(&client)?;

    client.input.try_send(Input::OpenImage {
        request_id: 1,
        path: "01.png".into(),
        max_width: 256,
        max_height: 256,
        reduced_motion: true,
    })?;
    let first = loop {
        if let Update::ImageLoaded(view) = next(&client)? {
            break view;
        }
    };
    assert_eq!(first.width, 12);
    assert_eq!(first.height, 8);

    for _ in 0..40 {
        let server_entries = server
            .with_runtime(|core| core.image_engine().cache_stats())
            .await?
            .entries;
        if server_entries >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }

    client.input.try_send(Input::StepImage {
        request_id: 2,
        current_path: "01.png".into(),
        direction: zeex_core::ImageNavigationDirection::Next,
        steps: 1,
        max_width: 256,
        max_height: 256,
        reduced_motion: true,
    })?;
    let second = loop {
        if let Update::ImageLoaded(view) = next(&client)? {
            break view;
        }
    };
    assert_eq!(second.request_id, 2);
    assert_eq!(second.path, "02.png");
    assert_eq!((second.width, second.height), (10, 6));

    client.input.try_send(Input::StepImage {
        request_id: 3,
        current_path: "02.png".into(),
        direction: zeex_core::ImageNavigationDirection::Next,
        steps: 2,
        max_width: 256,
        max_height: 256,
        reduced_motion: true,
    })?;
    let fourth = loop {
        if let Update::ImageLoaded(view) = next(&client)? {
            break view;
        }
    };
    assert_eq!(fourth.request_id, 3);
    assert_eq!(fourth.path, "04.png");
    assert_eq!((fourth.width, fourth.height), (14, 10));

    client.input.try_send(Input::RotateImage {
        request_id: 4,
        path: "04.png".into(),
        direction: zeex_core::RotationDirection::Right90,
        max_width: 256,
        max_height: 256,
    })?;
    let rotated = loop {
        if let Update::ImageLoaded(view) = next(&client)? {
            break view;
        }
    };
    assert_eq!(rotated.request_id, 4);
    assert_eq!((rotated.width, rotated.height), (10, 14));

    client.input.try_send(Input::Navigate(
        zeex_ui::NavigationAction::ReturnToFolder,
        0,
    ))?;
    let _ = super::tests::folder_update(&client)?;

    client.close();
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stages_external_open_copy_and_roundtrips_file_open_preferences() -> Result {
    let (root, server, pair) = fixture("stage-external-open").await?;
    let storage = root.0.join("storage");
    fs::write(storage.join("report.md"), b"# Report\nhello\n")?;

    let client = connect_manual_and_approve(&server, &pair.url).await?;
    let _ = folder(&client)?;

    let staged_dest = root.0.join("staged").join("report.md");
    fs::create_dir_all(staged_dest.parent().ok_or("missing parent")?)?;
    client.input.try_send(Input::StageExternalOpen {
        remote_path: "report.md".into(),
        local_destination: staged_dest.clone(),
        choose_app: true,
    })?;

    loop {
        if let Update::ExternalOpenReady {
            local_path,
            file_name,
            choose_app,
        } = next(&client)?
        {
            assert_eq!(local_path, staged_dest);
            assert_eq!(file_name, "report.md");
            assert!(choose_app);
            assert_eq!(fs::read_to_string(&local_path)?, "# Report\nhello\n");
            break;
        }
    }

    let prefs_path = root.0.join("file-open-prefs.txt");
    let mut prefs = zeex_ui::FileOpenPreferences::default();
    prefs.set(".md", zeex_ui::SavedFileHandler::ZeexTextEditor);
    fs::write(&prefs_path, prefs.encode())?;
    assert_eq!(crate::file_open_store::load_prefs_from(&prefs_path), prefs);

    client.close();
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_open_text_surfaces_external_conflict_when_file_changed_while_away() -> Result {
    let (root, server, pair) = fixture("text-restore-conflict").await?;
    let storage = root.0.join("storage");
    fs::write(storage.join("draft.txt"), b"initial\n")?;

    let client = connect_manual_and_approve(&server, &pair.url).await?;
    let _ = folder(&client)?;

    client.input.try_send(Input::OpenText("draft.txt".into()))?;
    let doc_id = loop {
        if let Update::TextOpened(opened) = next(&client)? {
            match *opened {
                super::connection::TextOpenUpdate::Editable { document_id, .. } => {
                    break document_id;
                }
                super::connection::TextOpenUpdate::ReadOnly { .. } => {
                    return Err("expected editable text".into());
                }
            }
        }
    };
    client.input.try_send(Input::UpdateText {
        document_id: doc_id.clone(),
        content: "unsaved pc edit\n".into(),
    })?;
    loop {
        if matches!(next(&client)?, Update::TextSynced(_)) {
            break;
        }
    }

    fs::write(storage.join("draft.txt"), b"changed externally\n")?;
    client.input.try_send(Input::GetOpenText(doc_id.clone()))?;
    let mut saw_opened = false;
    let mut saw_conflict = false;
    while !(saw_opened && saw_conflict) {
        match next(&client)? {
            Update::TextOpened(_) => saw_opened = true,
            Update::TextConflict {
                document_id,
                deleted,
                close_after,
            } => {
                assert_eq!(document_id, doc_id);
                assert!(!deleted);
                assert!(!close_after);
                saw_conflict = true;
            }
            _ => {}
        }
    }

    client.close();
    server.disable().await;
    Ok(())
}

fn put_bytes(buf: &mut [u8], start: usize, bytes: &[u8]) {
    if let Some(slot) = buf.get_mut(start..start + bytes.len()) {
        slot.copy_from_slice(bytes);
    }
}

fn mp4_box(fourcc: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = u32::try_from(8 + payload.len()).unwrap_or(8);
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&fourcc);
    out.extend_from_slice(payload);
    out
}

fn make_rotated_mp4(width: u32, height: u32, duration_ms: u32) -> Vec<u8> {
    let ftyp = mp4_box(*b"ftyp", b"isom\0\0\x02\0isom");
    let mut mvhd_payload = vec![0_u8; 100];
    put_bytes(&mut mvhd_payload, 12, &1000_u32.to_be_bytes());
    put_bytes(&mut mvhd_payload, 16, &duration_ms.to_be_bytes());
    let mvhd = mp4_box(*b"mvhd", &mvhd_payload);

    let mut tkhd_payload = vec![0_u8; 84];
    put_bytes(&mut tkhd_payload, 40, &0_i32.to_be_bytes());
    put_bytes(&mut tkhd_payload, 44, &0x0001_0000_i32.to_be_bytes());
    put_bytes(&mut tkhd_payload, 52, &(-0x0001_0000_i32).to_be_bytes());
    put_bytes(&mut tkhd_payload, 56, &0_i32.to_be_bytes());
    put_bytes(&mut tkhd_payload, 76, &(width << 16).to_be_bytes());
    put_bytes(&mut tkhd_payload, 80, &(height << 16).to_be_bytes());
    let tkhd = mp4_box(*b"tkhd", &tkhd_payload);

    let mut hdlr_payload = vec![0_u8; 24];
    put_bytes(&mut hdlr_payload, 8, b"vide");
    let mdia = mp4_box(*b"mdia", &mp4_box(*b"hdlr", &hdlr_payload));
    let mut trak_payload = tkhd;
    trak_payload.extend_from_slice(&mdia);
    let trak = mp4_box(*b"trak", &trak_payload);

    let mut moov_payload = mvhd;
    moov_payload.extend_from_slice(&trak);
    let moov = mp4_box(*b"moov", &moov_payload);

    let mut out = ftyp;
    out.extend_from_slice(&moov);
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn video_metadata_inspects_over_pc_access_with_orientation_and_omits_corrupt() -> Result {
    let (root, server, pair) = fixture("video-details-pc").await?;
    let storage = root.0.join("storage");
    fs::write(
        storage.join("portrait.mp4"),
        make_rotated_mp4(1920, 1080, 42_000),
    )?;
    fs::write(storage.join("broken.mp4"), b"not-a-valid-video")?;

    let client = connect_manual_and_approve(&server, &pair.url).await?;
    let win = folder(&client)?;
    let rev = win.revision.clone();

    client.input.try_send(Input::InspectEntries {
        generation: 1,
        revision: rev.clone(),
        paths: vec!["portrait.mp4".into(), "broken.mp4".into()],
    })?;

    let entries = loop {
        if let Update::EntryDetails {
            generation,
            revision,
            entries,
        } = next(&client)?
        {
            assert_eq!(generation, 1);
            assert_eq!(revision, rev);
            break entries;
        }
    };

    let portrait = entries
        .iter()
        .find(|entry| entry.relative_path == "portrait.mp4")
        .ok_or("missing portrait.mp4 detail")?;
    let details = portrait.video_details.ok_or("expected video_details")?;
    assert_eq!(
        details.dimensions,
        Some(zeex_core::ImageDimensions {
            width: 1080,
            height: 1920,
        })
    );
    assert_eq!(details.duration_ms, Some(42_000));

    let broken = entries
        .iter()
        .find(|entry| entry.relative_path == "broken.mp4")
        .ok_or("missing broken.mp4 detail")?;
    assert!(broken.video_details.is_none());

    client.close();
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audio_bitrate_inspects_over_pc_access_and_omits_corrupt() -> Result {
    let (root, server, pair) = fixture("audio-details-pc").await?;
    let storage = root.0.join("storage");
    let mut mp3 = Vec::with_capacity(2100);
    for _ in 0..2 {
        mp3.extend_from_slice(&[0xFF, 0xFB, 0xE0, 0x00]);
        mp3.resize(mp3.len() + 1040, 0);
    }
    fs::write(storage.join("track.mp3"), mp3)?;
    fs::write(storage.join("broken.mp3"), b"not-valid-audio")?;

    let client = connect_manual_and_approve(&server, &pair.url).await?;
    let win = folder(&client)?;
    let rev = win.revision.clone();

    client.input.try_send(Input::InspectEntries {
        generation: 2,
        revision: rev.clone(),
        paths: vec!["track.mp3".into(), "broken.mp3".into()],
    })?;

    let entries = loop {
        if let Update::EntryDetails {
            generation,
            revision,
            entries,
        } = next(&client)?
        {
            assert_eq!(generation, 2);
            assert_eq!(revision, rev);
            break entries;
        }
    };

    let track = entries
        .iter()
        .find(|entry| entry.relative_path == "track.mp3")
        .ok_or("missing track.mp3 detail")?;
    assert_eq!(track.audio_details.and_then(|a| a.bitrate_kbps), Some(320));
    let broken = entries
        .iter()
        .find(|entry| entry.relative_path == "broken.mp3")
        .ok_or("missing broken.mp3 detail")?;
    assert!(broken.audio_details.is_none());

    client.close();
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thumbnail_disk_cache_status_update_clear_and_error_work_over_pc_access() -> Result {
    let root_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../temp")
        .join(format!("windows-thumb-disk-rpc-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root_path);
    fs::create_dir_all(&root_path)?;
    let root = Root(root_path);
    let storage = root.0.join("storage");
    let state_dir = root.0.join("state");
    fs::create_dir_all(&storage)?;
    fs::write(storage.join("sample.png"), make_test_png(48, 36))?;

    let mut runtime = CoreRuntime::open_with_state_dir(&storage, &state_dir)?;
    runtime.enable_internal_thumbnail_disk_cache()?;
    let server = PcAccessServer::new(PcAccessCoordinator::with_state_dir(&state_dir)?, runtime);
    let mut settings = server.settings().await;
    settings.bind_host = Ipv4Addr::LOCALHOST.to_string();
    settings.port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port();
    server.update_settings(settings).await?;
    server
        .enable(NetworkIdentity::new(
            "test",
            vec![Ipv4Addr::LOCALHOST.into()],
        )?)
        .await?;
    let url = format!(
        "https://{}",
        server.local_addr().await.ok_or("missing endpoint")?
    );
    let pair = Pairing::with_manual(url);

    let client = connect_manual_and_approve(&server, &pair.url).await?;
    let initial = folder(&client)?;

    client.input.try_send(Input::LoadThumbnail {
        generation: 1,
        revision: initial.revision.clone(),
        path: "sample.png".into(),
        max_size: 96,
    })?;
    loop {
        if let Update::ThumbnailLoaded { path, .. } = next(&client)? {
            assert_eq!(path, "sample.png");
            break;
        }
    }

    client.input.try_send(Input::GetThumbnailDiskCacheStatus)?;
    let status = loop {
        if let Update::ThumbnailDiskCacheStatus(status) = next(&client)? {
            break status;
        }
    };
    assert!(status.entry_count >= 1);
    assert!(status.used_bytes > 0);

    let custom_limit = 2 * 1024 * 1024;
    client
        .input
        .try_send(Input::UpdateThumbnailDiskCacheSettings(
            ThumbnailDiskCacheSettings {
                enabled: true,
                max_bytes: custom_limit,
            },
        ))?;
    let updated = loop {
        if let Update::ThumbnailDiskCacheStatus(status) = next(&client)? {
            break status;
        }
    };
    assert_eq!(updated.max_bytes, custom_limit);

    client
        .input
        .try_send(Input::UpdateThumbnailDiskCacheSettings(
            ThumbnailDiskCacheSettings {
                enabled: true,
                max_bytes: 1,
            },
        ))?;
    let err_msg = loop {
        if let Update::ThumbnailDiskCacheError(message) = next(&client)? {
            break message;
        }
    };
    assert_ne!(err_msg, "");

    client.input.try_send(Input::ClearThumbnailDiskCache)?;
    let (removed_entries, freed_bytes, after_clear) = loop {
        if let Update::ThumbnailDiskCacheCleared {
            removed_entries,
            freed_bytes,
            status,
        } = next(&client)?
        {
            break (removed_entries, freed_bytes, status);
        }
    };
    assert!(removed_entries >= 1);
    assert!(freed_bytes > 0);
    assert_eq!(after_clear.used_bytes, 0);

    client.close();
    server.disable().await;
    Ok(())
}
