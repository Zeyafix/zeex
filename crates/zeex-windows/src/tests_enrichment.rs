use std::fs;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zeex_core::{
    CoreRuntime, DecodedVideoThumbnail, SessionAction, ThumbnailDiskCacheSettings,
    VideoThumbnailProvider,
};
use zeex_server::{
    server::{PcAccessCoordinator, PcAccessServer},
    transport::NetworkIdentity,
};

use super::connection::{FolderUpdate, Input, Pairing, Update};
use super::tests::{
    Root, connect_manual_and_approve, fixture, folder, folder_update, make_test_png, next,
};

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
async fn video_thumbnails_stream_is_video_flag_over_pc_access() -> Result {
    let (root, server, pair) = fixture("video-thumbnails").await?;
    let storage = root.0.join("storage");
    fs::write(storage.join("sample_clip.mp4"), b"valid-mp4-data")?;
    server
        .with_runtime(|core| {
            core.set_video_thumbnail_provider(Some(Arc::new(TestVideoThumbnailProvider)))
        })
        .await?;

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
            Update::ThumbnailLoaded {
                generation,
                revision,
                path,
                width,
                height,
                rgba_bytes,
            } if path == "sample_clip.mp4" => {
                assert_eq!(generation, 1);
                assert_eq!(revision, rev);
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

fn send_step_image(
    client: &super::connection::Connection,
    request_id: u64,
    current_path: &str,
    direction: zeex_core::ImageNavigationDirection,
    steps: u32,
) -> Result {
    client.input.try_send(Input::StepImage {
        request_id,
        current_path: current_path.into(),
        direction,
        steps,
        max_width: 256,
        max_height: 256,
        reduced_motion: true,
    })?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn step_image_siblings_handles_boundaries_and_concurrent_deletion_over_pc_access() -> Result {
    let (root, server, pair) = fixture("img-step-pc").await?;
    let storage = root.0.join("storage");
    fs::write(storage.join("01-first.png"), make_test_png(12, 8))?;
    fs::write(storage.join("02-second.png"), make_test_png(14, 10))?;
    fs::write(storage.join("03-third.png"), make_test_png(16, 12))?;
    fs::write(storage.join("04-fourth.png"), make_test_png(10, 6))?;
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
        Some((1, 4))
    );

    let mut prefetched = false;
    for _ in 0..40 {
        let server_entries = server
            .with_runtime(|core| core.image_engine().cache_stats())
            .await?
            .entries;
        if server_entries >= 2 {
            prefetched = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    assert!(prefetched, "expected adjacent sibling preview prefetch");

    send_step_image(
        &client,
        2,
        "01-first.png",
        zeex_core::ImageNavigationDirection::Previous,
        1,
    )?;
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

    send_step_image(
        &client,
        3,
        "01-first.png",
        zeex_core::ImageNavigationDirection::Next,
        2,
    )?;
    let third = loop {
        if let Update::ImageLoaded(view) = next(&client)? {
            break view;
        }
    };
    assert_eq!(third.request_id, 3);
    assert_eq!(third.path, "03-third.png");
    assert_eq!((third.width, third.height), (16, 12));

    fs::remove_file(storage.join("02-second.png"))?;
    send_step_image(
        &client,
        4,
        "01-first.png",
        zeex_core::ImageNavigationDirection::Next,
        1,
    )?;
    let jumped = loop {
        if let Update::ImageLoaded(view) = next(&client)? {
            break view;
        }
    };
    assert_eq!(jumped.request_id, 4);
    assert_eq!(jumped.path, "03-third.png");
    assert_eq!(
        jumped.siblings.as_ref().map(|s| (s.position, s.total)),
        Some((2, 3))
    );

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn folder_scroll_restores_across_back_up_breadcrumb_multilevel_and_shrunk_parent() -> Result {
    use zeex_ui::NavigationAction as Nav;

    let (root, server, pair) = fixture("scroll-restore").await?;
    let storage = root.0.join("storage");
    fs::create_dir_all(storage.join("000-A/000-B"))?;
    for i in 0..320_u32 {
        fs::write(storage.join(format!("root-{i:03}.txt")), b"r")?;
    }
    for i in 0..40_u32 {
        fs::write(storage.join(format!("000-A/a-{i:02}.txt")), b"a")?;
        fs::write(storage.join(format!("000-A/000-B/b-{i:02}.txt")), b"b")?;
    }

    let client = connect_manual_and_approve(&server, &pair.url).await?;
    let initial = folder_update(&client)?;
    let tab1 = initial.navigation.active;

    let nav = |action: Nav, first: u32| -> Result<FolderUpdate> {
        client.input.try_send(Input::Navigate(action, first))?;
        folder_update(&client)
    };

    let enter_a = nav(
        Nav::NavigateTo {
            path: "000-A".into(),
        },
        270,
    )?;
    assert_eq!(enter_a.window.path, "000-A");
    assert_eq!(enter_a.first, 0);
    assert!(!enter_a.restored_scroll);

    let enter_b = nav(
        Nav::NavigateTo {
            path: "000-A/000-B".into(),
        },
        18,
    )?;
    assert_eq!(enter_b.window.path, "000-A/000-B");
    assert_eq!(enter_b.first, 0);

    let tab2 = nav(Nav::New, 38)?;
    assert_eq!(tab2.first, 0);
    let back_to_tab1 = nav(Nav::Switch { id: tab1 }, 5)?;
    assert_eq!(back_to_tab1.window.path, "000-A/000-B");
    assert_eq!(back_to_tab1.first, 38);
    assert!(back_to_tab1.restored_scroll);

    let back_to_a = nav(Nav::Back, 38)?;
    assert_eq!(back_to_a.window.path, "000-A");
    assert_eq!(back_to_a.first, 18);
    assert!(back_to_a.restored_scroll);

    let up_to_root = nav(Nav::NavigateUp, 35)?;
    assert_eq!(up_to_root.window.path, "");
    assert_eq!(up_to_root.first, 270);
    assert!(up_to_root.restored_scroll);
    assert!(up_to_root.window.covers(270, 16));

    let reenter_a = nav(
        Nav::NavigateTo {
            path: "000-A".into(),
        },
        270,
    )?;
    assert_eq!(reenter_a.first, 0);
    for i in 20..320_u32 {
        fs::remove_file(storage.join(format!("root-{i:03}.txt")))?;
    }
    let shrunk_root = nav(Nav::Breadcrumb { index: 0 }, 39)?;
    assert_eq!(shrunk_root.window.path, "");
    assert!(shrunk_root.first < shrunk_root.window.total);
    assert!(shrunk_root.window.covers(shrunk_root.first, 16));

    client.close();
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_transfer_progress_and_cancel_work_over_pc_access() -> Result {
    let (root, server, pair) = fixture("remote-transfer-cancel").await?;
    let storage = root.0.join("storage");
    fs::create_dir_all(storage.join("src/payload"))?;
    fs::create_dir_all(storage.join("dst"))?;
    let chunk = vec![b'q'; 2 * 1024 * 1024];
    for idx in 0..48_u32 {
        fs::write(storage.join(format!("src/payload/f-{idx:04}.bin")), &chunk)?;
    }

    let client = connect_manual_and_approve(&server, &pair.url).await?;
    let _ = folder(&client)?;

    client
        .input
        .try_send(Input::Action(SessionAction::NavigateTo {
            path: "src".into(),
        }))?;
    let _ = folder(&client)?;
    client
        .input
        .try_send(Input::Action(SessionAction::SelectMany {
            paths: vec!["src/payload".into()],
        }))?;
    let _ = folder(&client)?;
    client
        .input
        .try_send(Input::Action(SessionAction::CopySelected))?;
    let _ = folder(&client)?;
    client
        .input
        .try_send(Input::Action(SessionAction::NavigateTo {
            path: "dst".into(),
        }))?;
    let _ = folder(&client)?;

    client.input.try_send(Input::Paste)?;

    let mut saw_progress = false;
    let mut sent_cancel = false;
    let mut cleared = false;
    for _ in 0..200 {
        match next(&client)? {
            Update::RemoteTransferProgress(view) => {
                assert_ne!(view.headline, "");
                assert_ne!(view.accessible_status, "");
                saw_progress = true;
                if !sent_cancel {
                    client.input.try_send(Input::CancelRemoteTransfer)?;
                    sent_cancel = true;
                }
            }
            Update::RemoteTransferCleared => {
                cleared = true;
                break;
            }
            _ => {}
        }
    }

    assert!(saw_progress);
    assert!(sent_cancel);
    assert!(cleared);

    client.close();
    server.disable().await;
    Ok(())
}
