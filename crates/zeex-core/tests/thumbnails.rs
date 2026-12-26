use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::{
    CoreCommand, CoreEvent, CoreRuntime, MAX_THUMBNAIL_DIMENSION, MIN_THUMBNAIL_DIMENSION,
    MountedVolumeSpec, RotationDirection, SessionAction, SessionId, TabId, ThumbnailCache,
    ThumbnailCacheKey, ThumbnailMediaKind, VolumeId, ZeexError,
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
