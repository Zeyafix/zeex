use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::{
    CoreCommand, CoreEvent, CoreRuntime, DecodedVideoThumbnail, MAX_THUMBNAIL_DIMENSION,
    MIN_THUMBNAIL_DIMENSION, MountedVolumeSpec, RotationDirection, SessionAction, SessionId, TabId,
    ThumbnailCache, ThumbnailCacheKey, ThumbnailMediaKind, VideoFormat, VideoThumbnailProvider,
    VolumeId, ZeexError,
};

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zeex-thumbs-{prefix}-{nanos}-{seq}"));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_png(width: u32, height: u32) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(Cursor::new(&mut out), width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        let row_bytes = usize::try_from(width)?.saturating_mul(3);
        let data = vec![140_u8; row_bytes.saturating_mul(usize::try_from(height)?)];
        writer.write_image_data(&data)?;
    }
    Ok(out)
}

fn make_svg(width: u32, height: u32) -> Vec<u8> {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\"><rect width=\"{width}\" height=\"{height}\" fill=\"#2a6f97\"/></svg>"
    )
    .into_bytes()
}

fn active_tab(
    runtime: &mut CoreRuntime,
    session_id: &SessionId,
) -> Result<TabId, Box<dyn std::error::Error>> {
    let event = runtime.execute(CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::GetSnapshot,
    })?;
    match event {
        CoreEvent::SessionState { snapshot } => Ok(snapshot.active_tab_id),
        other => Err(format!("unexpected event: {other:?}").into()),
    }
}

#[test]
fn load_entry_thumbnail_decodes_clamps_caches_and_invalidates_on_rotate_and_mutations()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("decode")?;
    fs::write(dir.0.join("wide.png"), make_png(400, 200)?)?;
    fs::write(dir.0.join("icon.svg"), make_svg(256, 256))?;
    fs::write(dir.0.join("broken.png"), b"not-a-valid-png")?;

    let mut runtime = CoreRuntime::open(&dir.0)?;
    let session = SessionId::new("thumb-test")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    let first = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        path: "wide.png".into(),
        max_size: 96,
    })?;
    let CoreEvent::EntryThumbnailLoaded {
        thumbnail,
        cache_hit,
        ..
    } = first
    else {
        return Err("expected EntryThumbnailLoaded".into());
    };
    assert!(!cache_hit);
    assert_eq!(thumbnail.media_kind, ThumbnailMediaKind::Image);
    assert_eq!(thumbnail.width, 96);
    assert_eq!(thumbnail.height, 48);
    assert_eq!(thumbnail.rgba_bytes.len(), 96 * 48 * 4);

    let second = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        path: "wide.png".into(),
        max_size: 96,
    })?;
    assert!(matches!(
        second,
        CoreEvent::EntryThumbnailLoaded {
            cache_hit: true,
            ..
        }
    ));

    let clamped_high = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        path: "icon.svg".into(),
        max_size: 2048,
    })?;
    let CoreEvent::EntryThumbnailLoaded { thumbnail: svg, .. } = clamped_high else {
        return Err("expected EntryThumbnailLoaded for svg".into());
    };
    assert_eq!(svg.width, MAX_THUMBNAIL_DIMENSION);
    assert_eq!(svg.height, MAX_THUMBNAIL_DIMENSION);

    let clamped_low = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        path: "icon.svg".into(),
        max_size: 4,
    })?;
    let CoreEvent::EntryThumbnailLoaded {
        thumbnail: tiny, ..
    } = clamped_low
    else {
        return Err("expected EntryThumbnailLoaded for tiny svg".into());
    };
    assert_eq!(tiny.width, MIN_THUMBNAIL_DIMENSION);
    assert_eq!(tiny.height, MIN_THUMBNAIL_DIMENSION);

    let _ = runtime.execute(CoreCommand::RotateImage {
        session_id: session.clone(),
        path: "wide.png".into(),
        direction: RotationDirection::Right90,
    })?;
    let after_rotate = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        path: "wide.png".into(),
        max_size: 96,
    })?;
    let CoreEvent::EntryThumbnailLoaded {
        thumbnail: rotated,
        cache_hit: rotated_hit,
        ..
    } = after_rotate
    else {
        return Err("expected EntryThumbnailLoaded after rotate".into());
    };
    assert!(!rotated_hit);
    assert_eq!(rotated.width, 48);
    assert_eq!(rotated.height, 96);

    let corrupt = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        path: "broken.png".into(),
        max_size: 96,
    });
    assert!(corrupt.is_err());

    let job = runtime.begin_entry_thumbnail(session, tab_id, "wide.png", 96)?;
    let cancelled = job.run(|| true);
    assert!(matches!(cancelled, Err(ZeexError::StaleDirectory { .. })));
    Ok(())
}

#[test]
fn load_entry_thumbnail_decodes_misnamed_jpg_from_content_signature()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("misnamed-thumb")?;
    let fixture_webp = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .ok_or("missing workspace root")?
        .join("tests/fixtures/images/valid.webp");
    fs::write(dir.0.join("webp_as.jpg"), fs::read(fixture_webp)?)?;
    fs::write(dir.0.join("png_as.jpg"), make_png(300, 150)?)?;

    let mut runtime = CoreRuntime::open(&dir.0)?;
    let session = SessionId::new("thumb-misnamed")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    let webp_event = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        path: "webp_as.jpg".into(),
        max_size: 96,
    })?;
    let CoreEvent::EntryThumbnailLoaded {
        thumbnail: webp_thumb,
        ..
    } = webp_event
    else {
        return Err("expected EntryThumbnailLoaded for webp_as.jpg".into());
    };
    assert_eq!(webp_thumb.media_kind, ThumbnailMediaKind::Image);
    assert_eq!((webp_thumb.width, webp_thumb.height), (32, 16));

    let png_event = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session,
        tab_id,
        path: "png_as.jpg".into(),
        max_size: 96,
    })?;
    let CoreEvent::EntryThumbnailLoaded {
        thumbnail: png_thumb,
        ..
    } = png_event
    else {
        return Err("expected EntryThumbnailLoaded for png_as.jpg".into());
    };
    assert_eq!(png_thumb.media_kind, ThumbnailMediaKind::Image);
    assert_eq!((png_thumb.width, png_thumb.height), (96, 48));
    Ok(())
}

#[test]
fn thumbnail_cache_enforces_lru_memory_budget_and_volume_invalidation()
-> Result<(), Box<dyn std::error::Error>> {
    let mut cache = ThumbnailCache::new(64);
    let primary = VolumeId::primary();
    let sd = VolumeId::new("sd")?;
    let make = |path: &str, bytes: usize| zeex_core::EntryThumbnail {
        relative_path: path.to_owned(),
        media_kind: ThumbnailMediaKind::Image,
        width: 4,
        height: 4,
        revision: 1,
        rgba_bytes: vec![255_u8; bytes],
    };

    let k1 = ThumbnailCacheKey::for_volume(primary.clone(), "a.png", 96, 1);
    let k2 = ThumbnailCacheKey::for_volume(primary.clone(), "b.png", 96, 1);
    let k3 = ThumbnailCacheKey::for_volume(sd.clone(), "c.png", 96, 1);

    assert!(cache.insert(k1.clone(), make("a.png", 32)));
    assert!(cache.insert(k2.clone(), make("b.png", 32)));
    assert!(cache.get(&k1).is_some());
    assert!(cache.insert(k3.clone(), make("c.png", 32)));
    assert!(cache.get(&k2).is_none());
    assert!(cache.get(&k1).is_some());
    assert!(cache.get(&k3).is_some());
    assert!(cache.stats().used_bytes <= 64);
    assert_eq!(cache.stats().evictions, 1);

    assert_eq!(cache.invalidate_volume(&sd), 1);
    assert!(cache.get(&k3).is_none());
    assert!(cache.get(&k1).is_some());

    let dir = TempDir::new("vol")?;
    let p_dir = dir.0.join("p");
    let s_dir = dir.0.join("s");
    fs::create_dir_all(&p_dir)?;
    fs::create_dir_all(&s_dir)?;
    fs::write(s_dir.join("card.png"), make_png(64, 32)?)?;
    let mut runtime = CoreRuntime::open_volumes(vec![
        MountedVolumeSpec::primary(&p_dir),
        MountedVolumeSpec {
            volume_id: sd.clone(),
            label: "SD".into(),
            root_path: s_dir,
            is_primary: false,
            removable: true,
            capacity: None,
        },
    ])?;
    let session = SessionId::new("thumb-vol")?;
    let tab_id = active_tab(&mut runtime, &session)?;
    let _ = runtime.execute(CoreCommand::Session {
        session_id: session.clone(),
        action: SessionAction::SwitchVolume { volume_id: sd },
    })?;
    let loaded = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session,
        tab_id,
        path: "card.png".into(),
        max_size: 96,
    })?;
    assert!(matches!(loaded, CoreEvent::EntryThumbnailLoaded { .. }));
    assert_eq!(runtime.image_engine().thumbnail_cache_stats()?.entries, 1);
    let _ = runtime.sync_volumes(vec![MountedVolumeSpec::primary(&p_dir)])?;
    assert_eq!(runtime.image_engine().thumbnail_cache_stats()?.entries, 0);
    Ok(())
}

#[derive(Debug)]
struct MockVideoProvider {
    calls: AtomicU64,
    mode: MockVideoMode,
}

#[derive(Debug, Clone, Copy)]
enum MockVideoMode {
    Valid,
    Oversized,
    MismatchedBuffer,
}

impl VideoThumbnailProvider for MockVideoProvider {
    fn extract_thumbnail(
        &self,
        resolved_path: &Path,
        max_dimension: u32,
    ) -> Option<DecodedVideoThumbnail> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let bytes = fs::read(resolved_path).ok()?;
        if bytes.starts_with(b"CORRUPT") {
            return None;
        }
        match self.mode {
            MockVideoMode::Valid => {
                let width = max_dimension.min(64);
                let height = (width / 2).max(1);
                let rgba_bytes = vec![0x44_u8; usize::try_from(width * height * 4).ok()?];
                Some(DecodedVideoThumbnail {
                    width,
                    height,
                    rgba_bytes,
                })
            }
            MockVideoMode::Oversized => Some(DecodedVideoThumbnail {
                width: max_dimension.saturating_add(16),
                height: 32,
                rgba_bytes: vec![0_u8; usize::try_from((max_dimension + 16) * 32 * 4).ok()?],
            }),
            MockVideoMode::MismatchedBuffer => Some(DecodedVideoThumbnail {
                width: 32,
                height: 32,
                rgba_bytes: vec![0_u8; 16],
            }),
        }
    }
}

#[test]
fn video_format_detection_covers_common_extensions_case_insensitively() {
    for (name, expected) in [
        ("clip.mp4", Some(VideoFormat::Mp4)),
        ("MOVIE.MKV", Some(VideoFormat::Mkv)),
        ("screen.WebM", Some(VideoFormat::Webm)),
        ("camera.mov", Some(VideoFormat::Mov)),
        ("legacy.AVI", Some(VideoFormat::Avi)),
        ("phone.3gp", Some(VideoFormat::ThreeGp)),
        ("trailer.m4v", Some(VideoFormat::M4v)),
        ("photo.png", None),
        ("notes.txt", None),
        ("no_extension", None),
    ] {
        assert_eq!(VideoFormat::from_path(Path::new(name)), expected);
    }
}

#[test]
fn video_thumbnail_extraction_caches_invalidates_and_handles_missing_corrupt_or_empty_files()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("video")?;
    fs::write(dir.0.join("sample.mp4"), b"valid-video-payload")?;
    fs::write(dir.0.join("corrupt.mkv"), b"CORRUPT-stream")?;
    fs::write(dir.0.join("empty.webm"), b"")?;

    let mut runtime = CoreRuntime::open(&dir.0)?;
    let session = SessionId::new("video-test")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    let without_provider = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        path: "sample.mp4".into(),
        max_size: 96,
    });
    assert!(matches!(
        without_provider,
        Err(ZeexError::UnsupportedImageFormat { .. })
    ));

    let provider = Arc::new(MockVideoProvider {
        calls: AtomicU64::new(0),
        mode: MockVideoMode::Valid,
    });
    runtime.set_video_thumbnail_provider(Some(Arc::clone(&provider) as _))?;

    let first = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        path: "sample.mp4".into(),
        max_size: 96,
    })?;
    let CoreEvent::EntryThumbnailLoaded {
        thumbnail,
        cache_hit,
        ..
    } = first
    else {
        return Err("expected EntryThumbnailLoaded for video".into());
    };
    assert!(!cache_hit);
    assert_eq!(thumbnail.media_kind, ThumbnailMediaKind::Video);
    assert_eq!(thumbnail.width, 64);
    assert_eq!(thumbnail.height, 32);
    assert_eq!(thumbnail.rgba_bytes.len(), 64 * 32 * 4);
    assert_eq!(provider.calls.load(Ordering::Relaxed), 1);

    let second = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        path: "sample.mp4".into(),
        max_size: 96,
    })?;
    assert!(matches!(
        second,
        CoreEvent::EntryThumbnailLoaded {
            cache_hit: true,
            ..
        }
    ));
    assert_eq!(provider.calls.load(Ordering::Relaxed), 1);

    let corrupt = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        path: "corrupt.mkv".into(),
        max_size: 96,
    });
    assert!(matches!(corrupt, Err(ZeexError::InvalidImageData { .. })));

    let empty = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        path: "empty.webm".into(),
        max_size: 96,
    });
    assert!(matches!(empty, Err(ZeexError::InvalidImageData { .. })));

    runtime.image_engine().invalidate_path("sample.mp4")?;
    let reloaded = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        path: "sample.mp4".into(),
        max_size: 96,
    })?;
    assert!(matches!(
        reloaded,
        CoreEvent::EntryThumbnailLoaded {
            cache_hit: false,
            ..
        }
    ));
    assert_eq!(provider.calls.load(Ordering::Relaxed), 3);

    for mode in [MockVideoMode::Oversized, MockVideoMode::MismatchedBuffer] {
        runtime.set_video_thumbnail_provider(Some(Arc::new(MockVideoProvider {
            calls: AtomicU64::new(0),
            mode,
        })))?;
        runtime.image_engine().invalidate_path("sample.mp4")?;
        let bad = runtime.execute(CoreCommand::LoadEntryThumbnail {
            session_id: session.clone(),
            tab_id: tab_id.clone(),
            path: "sample.mp4".into(),
            max_size: 96,
        });
        assert!(bad.is_err());
    }
    Ok(())
}
