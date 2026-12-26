use std::error::Error;

use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder, SamplingFactor};
use png::{BitDepth, ColorType as PngColorType, Compression, Encoder as PngEncoder};
use zeex_core::{
    ClientKind, ConflictPolicy, ConflictResolution, CoreCommand, CoreEvent, CoreRuntime,
    ExifOrientation, FsChangeKind, ImageFormat, ImagePreview, JpegRotationMode, PreviewRequest,
    RotationDirection, SessionEvent, SessionId, TransferEntryOutcome,
};

use crate::support::{TempTestDir, TestResult, write_file};

fn encode_test_jpeg_quadrants(width: u16, height: u16) -> Result<Vec<u8>, Box<dyn Error>> {
    let w = usize::from(width);
    let h = usize::from(height);
    let mut pixels = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        for col in 0..w {
            let color = match (row < h / 2, col < w / 2) {
                (true, true) => [220_u8, 30, 30],
                (true, false) => [30_u8, 220, 30],
                (false, true) => [30_u8, 30, 220],
                (false, false) => [230_u8, 220, 40],
            };
            pixels.extend_from_slice(&color);
        }
    }
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new(&mut out, 88);
    encoder.set_sampling_factor(SamplingFactor::F_1_1);
    encoder.encode(&pixels, width, height, JpegColorType::Rgb)?;
    Ok(out)
}

fn encode_test_png_rgba(width: u32, height: u32, seed: u8) -> Result<Vec<u8>, Box<dyn Error>> {
    let w = usize::try_from(width)?;
    let h = usize::try_from(height)?;
    let mut pixels = Vec::with_capacity(w * h * 4);
    for row in 0..h {
        for col in 0..w {
            let red = u8::try_from((col * 9 + row * 5 + usize::from(seed)) % 256)?;
            let green = u8::try_from((row * 13 + col * 3 + 29) % 256)?;
            let blue = u8::try_from((col * 4 + row * 7 + 71) % 256)?;
            let alpha = u8::try_from(180 + ((col + row) % 75))?;
            pixels.extend_from_slice(&[red, green, blue, alpha]);
        }
    }
    let mut out = Vec::new();
    {
        let mut encoder = PngEncoder::new(&mut out, width, height);
        encoder.set_color(PngColorType::Rgba);
        encoder.set_depth(BitDepth::Eight);
        encoder.set_compression(Compression::Fast);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&pixels)?;
    }
    Ok(out)
}

fn assert_observer_received_modified(
    runtime: &mut CoreRuntime,
    observer: &SessionId,
    origin: &SessionId,
    expected_path: &str,
    expected_parent: &str,
) -> TestResult {
    let observer_events = runtime.sessions_mut().drain_events(observer)?;
    assert!(observer_events.iter().any(|event| matches!(
        event,
        SessionEvent::FsChanged(change)
            if change.kind == FsChangeKind::Modified
                && change.origin_session_id == *origin
                && change.affected_paths == vec![expected_path.to_owned()]
                && change.parent_directories == vec![expected_parent.to_owned()]
    )));
    Ok(())
}

fn verify_reverse_jpeg_and_png_rotations(
    runtime: &mut CoreRuntime,
    pc_session: &SessionId,
    android_observer: &SessionId,
    initial_preview: &ImagePreview,
) -> TestResult {
    let CoreEvent::ImageRotated {
        report: back_report,
        ..
    } = runtime.execute(CoreCommand::RotateImage {
        session_id: pc_session.clone(),
        path: String::from("album/photo.jpg"),
        direction: RotationDirection::Left90,
    })?
    else {
        return Err("expected reverse ImageRotated event".into());
    };
    assert_eq!((back_report.width, back_report.height), (64, 32));
    let CoreEvent::ImagePreviewLoaded {
        preview: restored_preview,
        ..
    } = runtime.execute(CoreCommand::LoadImagePreview {
        session_id: android_observer.clone(),
        path: String::from("album/photo.jpg"),
        request: PreviewRequest::new(32, 32),
    })?
    else {
        return Err("expected restored ImagePreviewLoaded event".into());
    };
    assert_eq!(restored_preview.rgba_bytes, initial_preview.rgba_bytes);

    for _ in 0..4 {
        let _ = runtime.execute(CoreCommand::RotateImage {
            session_id: pc_session.clone(),
            path: String::from("album/sprite.png"),
            direction: RotationDirection::Left90,
        })?;
    }
    let png_observer_events = runtime.sessions_mut().drain_events(android_observer)?;
    let png_mod_count = png_observer_events
        .iter()
        .filter(|event| {
            matches!(
                event,
                SessionEvent::FsChanged(change)
                    if change.kind == FsChangeKind::Modified
                        && change.affected_paths == vec![String::from("album/sprite.png")]
            )
        })
        .count();
    assert_eq!(png_mod_count, 4);
    assert_eq!(
        runtime
            .image_engine()
            .decode_preview(
                runtime.root(),
                "album/sprite.png",
                PreviewRequest::new(36, 20),
            )?
            .width,
        36
    );
    Ok(())
}

fn verify_initial_jpeg_inspect_and_cached_preview(
    runtime: &mut CoreRuntime,
    pc_session: &SessionId,
    android_observer: &SessionId,
) -> Result<ImagePreview, Box<dyn Error>> {
    let CoreEvent::ImageInspected { metadata, .. } =
        runtime.execute(CoreCommand::InspectImage {
            session_id: pc_session.clone(),
            path: String::from("album/photo.jpg"),
        })?
    else {
        return Err("expected ImageInspected event".into());
    };
    assert_eq!(metadata.format, ImageFormat::Jpeg);
    assert_eq!((metadata.display_width, metadata.display_height), (64, 32));
    assert_eq!(metadata.orientation, ExifOrientation::Normal);

    let CoreEvent::ImagePreviewLoaded {
        relative_path,
        preview: initial_preview,
        cache_hit: first_hit,
        ..
    } = runtime.execute(CoreCommand::LoadImagePreview {
        session_id: pc_session.clone(),
        path: String::from("album/photo.jpg"),
        request: PreviewRequest::new(32, 32),
    })?
    else {
        return Err("expected ImagePreviewLoaded event".into());
    };
    assert_eq!(relative_path, "album/photo.jpg");
    assert!(!first_hit);
    assert_eq!((initial_preview.width, initial_preview.height), (32, 16));
    assert_eq!(initial_preview.rgba_bytes.len(), 32 * 16 * 4);

    let decoded_preview: ImagePreview =
        serde_json::from_str(&serde_json::to_string(&initial_preview)?)?;
    assert_eq!(decoded_preview, initial_preview);

    let CoreEvent::ImagePreviewLoaded {
        preview: cached_preview,
        cache_hit: second_hit,
        ..
    } = runtime.execute(CoreCommand::LoadImagePreview {
        session_id: android_observer.clone(),
        path: String::from("album/photo.jpg"),
        request: PreviewRequest::new(32, 32),
    })?
    else {
        return Err("expected cached ImagePreviewLoaded event".into());
    };
    assert!(second_hit);
    assert_eq!(cached_preview, initial_preview);
    Ok(initial_preview)
}

#[test]
fn image_commands_downsample_cache_rotate_broadcast_modified_and_preserve_reversibility()
-> TestResult {
    let temp = TempTestDir::create("image-runtime-broadcast")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let pc_session = SessionId::new("pc-editor")?;
    let android_observer = SessionId::new("android-observer")?;
    let _ = runtime
        .sessions_mut()
        .create_session(android_observer.clone(), ClientKind::Android)?;

    runtime.execute(CoreCommand::CreateDirectory {
        session_id: pc_session.clone(),
        path: String::from("album"),
    })?;
    write_file(
        &runtime,
        "album/photo.jpg",
        &encode_test_jpeg_quadrants(64, 32)?,
    )?;
    write_file(
        &runtime,
        "album/sprite.png",
        &encode_test_png_rgba(36, 20, 11)?,
    )?;
    let _ = runtime.sessions_mut().drain_events(&android_observer)?;

    let initial_preview = verify_initial_jpeg_inspect_and_cached_preview(
        &mut runtime,
        &pc_session,
        &android_observer,
    )?;

    let CoreEvent::ImageRotated { report, .. } = runtime.execute(CoreCommand::RotateImage {
        session_id: pc_session.clone(),
        path: String::from("album/photo.jpg"),
        direction: RotationDirection::Right90,
    })?
    else {
        return Err("expected ImageRotated event".into());
    };
    assert_eq!(report.format, ImageFormat::Jpeg);
    assert_eq!(
        report.jpeg_rotation_mode,
        Some(JpegRotationMode::LosslessDct)
    );
    assert_eq!((report.width, report.height), (32, 64));
    assert_eq!(report.invalidated_cache_entries, 1);
    assert_ne!(report.revision, initial_preview.revision);

    assert_observer_received_modified(
        &mut runtime,
        &android_observer,
        &pc_session,
        "album/photo.jpg",
        "album",
    )?;

    let CoreEvent::ImagePreviewLoaded {
        preview: rotated_preview,
        cache_hit: after_rotate_hit,
        ..
    } = runtime.execute(CoreCommand::LoadImagePreview {
        session_id: android_observer.clone(),
        path: String::from("album/photo.jpg"),
        request: PreviewRequest::new(32, 32),
    })?
    else {
        return Err("expected post-rotation ImagePreviewLoaded event".into());
    };
    assert!(!after_rotate_hit);
    assert_eq!((rotated_preview.width, rotated_preview.height), (16, 32));
    assert_eq!(rotated_preview.revision, report.revision);
    assert_ne!(rotated_preview.rgba_bytes, initial_preview.rgba_bytes);

    verify_reverse_jpeg_and_png_rotations(
        &mut runtime,
        &pc_session,
        &android_observer,
        &initial_preview,
    )
}

fn load_preview_expect_miss(
    runtime: &mut CoreRuntime,
    session_id: &SessionId,
    path: &str,
) -> Result<ImagePreview, Box<dyn Error>> {
    let CoreEvent::ImagePreviewLoaded {
        preview, cache_hit, ..
    } = runtime.execute(CoreCommand::LoadImagePreview {
        session_id: session_id.clone(),
        path: path.to_owned(),
        request: PreviewRequest::new(24, 24),
    })?
    else {
        return Err("expected ImagePreviewLoaded".into());
    };
    assert!(!cache_hit);
    Ok(preview)
}

#[test]
fn fs_mutations_through_core_runtime_invalidate_cached_image_previews() -> TestResult {
    let temp = TempTestDir::create("image-cache-fs-invalidation")?;
    let mut runtime = CoreRuntime::open(temp.path())?;
    let actor = SessionId::new("actor")?;

    for dir in ["src", "dst", "folder"] {
        runtime.execute(CoreCommand::CreateDirectory {
            session_id: actor.clone(),
            path: String::from(dir),
        })?;
    }
    let png_v1 = encode_test_png_rgba(24, 16, 10)?;
    let png_v2 = encode_test_png_rgba(24, 16, 120)?;
    write_file(&runtime, "src/item.png", &png_v2)?;
    write_file(&runtime, "dst/item.png", &png_v1)?;
    write_file(&runtime, "folder/nested.png", &png_v1)?;

    let before_overwrite = load_preview_expect_miss(&mut runtime, &actor, "dst/item.png")?;
    let _ = load_preview_expect_miss(&mut runtime, &actor, "folder/nested.png")?;
    assert_eq!(runtime.image_engine().cache_stats()?.entries, 2);

    let CoreEvent::TransferCompleted { entries, .. } =
        runtime.execute(CoreCommand::CopyEntries {
            session_id: actor.clone(),
            sources: vec![String::from("src/item.png")],
            destination_dir: String::from("dst"),
            conflict_resolution: Some(ConflictResolution {
                policy: ConflictPolicy::Overwrite,
                apply_to_all: false,
            }),
        })?
    else {
        return Err("expected TransferCompleted overwrite".into());
    };
    let Some(TransferEntryOutcome::Copied {
        overwritten_trash_item_id: Some(replaced_id),
        ..
    }) = entries.first()
    else {
        return Err("expected overwritten trash id".into());
    };
    assert_eq!(runtime.image_engine().cache_stats()?.entries, 1);

    let after_overwrite = load_preview_expect_miss(&mut runtime, &actor, "dst/item.png")?;
    assert_ne!(after_overwrite.rgba_bytes, before_overwrite.rgba_bytes);

    let _ = runtime.execute(CoreCommand::RenameEntry {
        session_id: actor.clone(),
        from_path: String::from("folder"),
        to_path: String::from("renamed"),
    })?;
    assert_eq!(runtime.image_engine().cache_stats()?.entries, 1);

    let _ = runtime.execute(CoreCommand::RestoreFromTrash {
        session_id: actor.clone(),
        item_ids: vec![replaced_id.clone()],
        conflict_resolution: Some(ConflictResolution {
            policy: ConflictPolicy::Overwrite,
            apply_to_all: false,
        }),
    })?;
    assert_eq!(runtime.image_engine().cache_stats()?.entries, 0);

    let after_restore = load_preview_expect_miss(&mut runtime, &actor, "dst/item.png")?;
    assert_eq!(after_restore.rgba_bytes, before_overwrite.rgba_bytes);

    let _ = runtime.execute(CoreCommand::MoveToTrash {
        session_id: actor,
        paths: vec![String::from("dst/item.png")],
    })?;
    assert_eq!(runtime.image_engine().cache_stats()?.entries, 0);
    Ok(())
}
