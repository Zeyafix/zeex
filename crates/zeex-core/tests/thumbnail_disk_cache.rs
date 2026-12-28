use std::collections::HashMap;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use image_webp::{ColorType as WebpColorType, WebPEncoder};
use zeex_core::{
    CoreCommand, CoreEvent, CoreRuntime, DEFAULT_THUMBNAIL_DISK_CACHE_MAX_BYTES,
    DecodedVideoThumbnail, EntryThumbnail, MIN_THUMBNAIL_DISK_CACHE_MAX_BYTES, MountedVolumeSpec,
    RotationDirection, SessionAction, SessionId, TabId, ThumbnailDiskCacheSettings,
    ThumbnailDiskCacheStatus, ThumbnailEncoderProvider, ThumbnailMediaKind, VideoThumbnailProvider,
    VolumeId,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
type BarrierPair = (Arc<Barrier>, Arc<Barrier>);

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> TestResult<Self> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../temp")
            .join(format!(
                "thumb-disk-{prefix}-{}-{nanos}-{seq}",
                std::process::id()
            ));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_rgba_png(width: u32, height: u32, seed: u8, with_alpha: bool) -> TestResult<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(Cursor::new(&mut out), width, height);
        encoder.set_color(if with_alpha {
            png::ColorType::Rgba
        } else {
            png::ColorType::Rgb
        });
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        let channels = if with_alpha { 4_usize } else { 3_usize };
        let width_px = usize::try_from(width)?;
        let height_px = usize::try_from(height)?;
        let mut data = Vec::with_capacity(width_px * height_px * channels);
        for row in 0..height_px {
            for col in 0..width_px {
                let red = u8::try_from(
                    (col.wrapping_mul(17) + row.wrapping_mul(31) + usize::from(seed)) % 256,
                )?;
                let green = u8::try_from(
                    (col.wrapping_mul(29) + row.wrapping_mul(7) + usize::from(seed) * 3) % 256,
                )?;
                let blue = u8::try_from(
                    (col.wrapping_mul(13) + row.wrapping_mul(23) + usize::from(seed) * 5) % 256,
                )?;
                data.push(red);
                data.push(green);
                data.push(blue);
                if with_alpha {
                    let alpha = if col < width_px / 3 {
                        0
                    } else if col < (width_px * 2) / 3 {
                        128
                    } else {
                        255
                    };
                    data.push(alpha);
                }
            }
        }
        writer.write_image_data(&data)?;
    }
    Ok(out)
}

fn active_tab(runtime: &mut CoreRuntime, session_id: &SessionId) -> TestResult<TabId> {
    let event = runtime.execute(CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::GetSnapshot,
    })?;
    match event {
        CoreEvent::SessionState { snapshot } => Ok(snapshot.active_tab_id),
        other => Err(format!("unexpected event: {other:?}").into()),
    }
}

fn load_thumb(
    runtime: &mut CoreRuntime,
    session_id: &SessionId,
    tab_id: &TabId,
    path: &str,
    max_size: u32,
) -> TestResult<(EntryThumbnail, bool)> {
    let event = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session_id.clone(),
        tab_id: tab_id.clone(),
        path: path.to_owned(),
        max_size,
    })?;
    match event {
        CoreEvent::EntryThumbnailLoaded {
            thumbnail,
            cache_hit,
            ..
        } => Ok((thumbnail, cache_hit)),
        other => Err(format!("unexpected event: {other:?}").into()),
    }
}

fn cache_status(
    runtime: &mut CoreRuntime,
    session_id: &SessionId,
) -> TestResult<ThumbnailDiskCacheStatus> {
    let event = runtime.execute(CoreCommand::GetThumbnailDiskCacheStatus {
        session_id: session_id.clone(),
    })?;
    match event {
        CoreEvent::ThumbnailDiskCacheStatusReported { status, .. } => Ok(status),
        other => Err(format!("unexpected event: {other:?}").into()),
    }
}

fn count_disk_files_under_shards(cache_dir: &Path) -> TestResult<usize> {
    Ok(collect_disk_file_paths(cache_dir)?.len())
}

fn collect_disk_file_paths(cache_dir: &Path) -> TestResult<Vec<PathBuf>> {
    let mut paths = Vec::new();
    if !cache_dir.exists() {
        return Ok(paths);
    }
    for entry in fs::read_dir(cache_dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            for file in fs::read_dir(entry.path())? {
                let file = file?;
                if file.file_type()?.is_file() {
                    paths.push(file.path());
                }
            }
        }
    }
    Ok(paths)
}

fn two_volume_specs(primary: &Path, sdcard: &Path) -> Vec<MountedVolumeSpec> {
    vec![
        MountedVolumeSpec {
            volume_id: VolumeId::primary(),
            label: "Internal storage".into(),
            root_path: primary.to_path_buf(),
            is_primary: true,
            removable: false,
            capacity: None,
        },
        MountedVolumeSpec {
            volume_id: VolumeId::new("sdcard").unwrap_or_else(|_| VolumeId::primary()),
            label: "SD card".into(),
            root_path: sdcard.to_path_buf(),
            is_primary: false,
            removable: true,
            capacity: None,
        },
    ]
}

fn drain_orphan_batches(runtime: &CoreRuntime, batch_size: usize) -> TestResult<(u64, u64)> {
    let mut removed = 0_u64;
    let mut deferred_offline = 0_u64;
    for _ in 0..8 {
        let rep = runtime.prune_orphaned_thumbnails_batch(batch_size)?;
        assert!(rep.checked_paths <= u64::try_from(batch_size)?);
        removed += rep.removed_entries;
        deferred_offline += rep.deferred_offline_volumes;
        if !rep.has_more {
            break;
        }
    }
    Ok((removed, deferred_offline))
}

#[derive(Debug)]
struct CountingVideoProvider {
    calls: AtomicU64,
    barriers: Mutex<HashMap<String, BarrierPair>>,
}

impl CountingVideoProvider {
    fn new() -> Self {
        Self {
            calls: AtomicU64::new(0),
            barriers: Mutex::new(HashMap::new()),
        }
    }

    fn pause_path(&self, file_name: &str) -> BarrierPair {
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        if let Ok(mut guard) = self.barriers.lock() {
            guard.insert(
                file_name.to_owned(),
                (Arc::clone(&entered), Arc::clone(&release)),
            );
        }
        (entered, release)
    }

    fn calls(&self) -> u64 {
        self.calls.load(Ordering::SeqCst)
    }
}

impl VideoThumbnailProvider for CountingVideoProvider {
    fn extract_thumbnail(&self, path: &Path, max_dimension: u32) -> Option<DecodedVideoThumbnail> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let hook = self
            .barriers
            .lock()
            .ok()
            .and_then(|mut map| map.remove(name));
        if let Some((entered, release)) = hook {
            entered.wait();
            release.wait();
        }
        let dim = max_dimension.clamp(32, 160);
        let len = usize::try_from(dim)
            .ok()?
            .checked_mul(usize::try_from(dim).ok()?)?
            .checked_mul(4)?;
        let mut rgba = vec![0_u8; len];
        for (idx, px) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = [
                u8::try_from((idx * 11) % 256).unwrap_or(0),
                u8::try_from((idx * 23) % 256).unwrap_or(0),
                u8::try_from((idx * 37) % 256).unwrap_or(0),
                255,
            ];
        }
        Some(DecodedVideoThumbnail {
            width: dim,
            height: dim,
            rgba_bytes: rgba,
        })
    }
}

#[derive(Debug)]
struct TestWebpEncoderProvider {
    calls: AtomicU64,
}

impl TestWebpEncoderProvider {
    fn new() -> Self {
        Self {
            calls: AtomicU64::new(0),
        }
    }

    fn calls(&self) -> u64 {
        self.calls.load(Ordering::SeqCst)
    }
}

impl ThumbnailEncoderProvider for TestWebpEncoderProvider {
    fn encode_lossy_webp(
        &self,
        width: u32,
        height: u32,
        rgba_bytes: &[u8],
        _quality: u8,
    ) -> Option<Vec<u8>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut out = Vec::new();
        let encoder = WebPEncoder::new(&mut out);
        encoder
            .encode(rgba_bytes, width, height, WebpColorType::Rgba8)
            .ok()?;
        Some(out)
    }
}

#[test]
fn default_limit_is_128_mib_evicts_lru_immediately_and_never_scans_at_runtime() -> TestResult {
    let dir = TempDir::new("lru-limit")?;
    let storage = dir.0.join("storage");
    let state_dir = dir.0.join("state");
    let cache_dir = dir.0.join("cache");
    fs::create_dir_all(&storage)?;

    for idx in 0_u8..12 {
        fs::write(
            storage.join(format!("photo-{idx:02}.png")),
            make_rgba_png(160, 160, idx.wrapping_mul(19), false)?,
        )?;
    }

    let mut runtime = CoreRuntime::open_with_state_dir(&storage, &state_dir)?;
    runtime.configure_thumbnail_disk_cache(&cache_dir)?;
    let session = SessionId::new("disk-lru")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    let initial = cache_status(&mut runtime, &session)?;
    assert!(initial.enabled);
    assert_eq!(initial.max_bytes, DEFAULT_THUMBNAIL_DISK_CACHE_MAX_BYTES);
    assert_eq!(initial.used_bytes, 0);
    assert_eq!(initial.entry_count, 0);

    for idx in 0_u8..12 {
        let _ = load_thumb(
            &mut runtime,
            &session,
            &tab_id,
            &format!("photo-{idx:02}.png"),
            160,
        )?;
    }
    runtime.flush_thumbnail_disk_cache()?;

    let populated = cache_status(&mut runtime, &session)?;
    assert_eq!(populated.entry_count, 12);
    assert!(populated.used_bytes > MIN_THUMBNAIL_DISK_CACHE_MAX_BYTES);
    assert_eq!(count_disk_files_under_shards(&cache_dir)?, 12);
    assert_eq!(
        runtime
            .thumbnail_disk_cache_diagnostics()?
            .runtime_directory_scans,
        0
    );

    let updated = runtime.execute(CoreCommand::UpdateThumbnailDiskCacheSettings {
        session_id: session,
        settings: ThumbnailDiskCacheSettings {
            enabled: true,
            max_bytes: MIN_THUMBNAIL_DISK_CACHE_MAX_BYTES,
        },
    })?;
    let CoreEvent::ThumbnailDiskCacheUpdated { status: shrunk, .. } = updated else {
        return Err("expected ThumbnailDiskCacheUpdated".into());
    };
    assert_eq!(shrunk.max_bytes, MIN_THUMBNAIL_DISK_CACHE_MAX_BYTES);
    assert!(shrunk.used_bytes <= MIN_THUMBNAIL_DISK_CACHE_MAX_BYTES);
    assert!(shrunk.entry_count < 12);
    assert!(shrunk.evictions > 0);
    assert_eq!(
        u64::try_from(count_disk_files_under_shards(&cache_dir)?)?,
        shrunk.entry_count
    );
    assert_eq!(
        runtime
            .thumbnail_disk_cache_diagnostics()?
            .runtime_directory_scans,
        0
    );
    Ok(())
}

fn seed_and_disable_before_restart(
    storage: &Path,
    state_dir: &Path,
    cache_dir: &Path,
    session: &SessionId,
) -> TestResult {
    let mut runtime = CoreRuntime::open_with_state_dir(storage, state_dir)?;
    runtime.configure_thumbnail_disk_cache(cache_dir)?;
    let tab_id = active_tab(&mut runtime, session)?;

    let _ = load_thumb(&mut runtime, session, &tab_id, "keep.png", 160)?;
    runtime.flush_thumbnail_disk_cache()?;
    assert_eq!(cache_status(&mut runtime, session)?.entry_count, 1);

    let _ = runtime.execute(CoreCommand::UpdateThumbnailDiskCacheSettings {
        session_id: session.clone(),
        settings: ThumbnailDiskCacheSettings {
            enabled: false,
            max_bytes: 32 * 1024 * 1024,
        },
    })?;

    let (_, first_hit) = load_thumb(&mut runtime, session, &tab_id, "second.png", 160)?;
    assert!(!first_hit);
    let (_, second_hit) = load_thumb(&mut runtime, session, &tab_id, "second.png", 160)?;
    assert!(second_hit);
    runtime.flush_thumbnail_disk_cache()?;

    let still_one = cache_status(&mut runtime, session)?;
    assert!(!still_one.enabled);
    assert_eq!(still_one.entry_count, 1);
    Ok(())
}

#[test]
fn settings_persist_across_restart_disable_stops_disk_io_and_clear_works_while_disabled()
-> TestResult {
    let dir = TempDir::new("settings-disable-clear")?;
    let storage = dir.0.join("storage");
    let state_dir = dir.0.join("state");
    let cache_dir = dir.0.join("cache");
    fs::create_dir_all(&storage)?;
    let original_bytes = make_rgba_png(160, 120, 7, false)?;
    fs::write(storage.join("keep.png"), &original_bytes)?;
    fs::write(
        storage.join("second.png"),
        make_rgba_png(160, 120, 41, false)?,
    )?;

    let session = SessionId::new("persist-session")?;
    seed_and_disable_before_restart(&storage, &state_dir, &cache_dir, &session)?;

    let mut reopened = CoreRuntime::open_with_state_dir(&storage, &state_dir)?;
    assert!(reopened.load_persisted_state_or_recover()?);
    reopened.configure_thumbnail_disk_cache(&cache_dir)?;
    let restored = cache_status(&mut reopened, &session)?;
    assert!(!restored.enabled);
    assert_eq!(restored.max_bytes, 32 * 1024 * 1024);
    assert_eq!(restored.entry_count, 1);

    let tab_id = active_tab(&mut reopened, &session)?;
    let (_, disabled_hit) = load_thumb(&mut reopened, &session, &tab_id, "keep.png", 160)?;
    assert!(!disabled_hit);
    assert_eq!(cache_status(&mut reopened, &session)?.hits, 0);

    let cleared = reopened.execute(CoreCommand::ClearThumbnailDiskCache {
        session_id: session,
    })?;
    let CoreEvent::ThumbnailDiskCacheCleared {
        removed_entries,
        freed_bytes,
        status,
        ..
    } = cleared
    else {
        return Err("expected ThumbnailDiskCacheCleared".into());
    };
    assert_eq!(removed_entries, 1);
    assert!(freed_bytes > 0);
    assert_eq!(status.entry_count, 0);
    assert_eq!(status.used_bytes, 0);
    assert!(!status.enabled);
    assert_eq!(count_disk_files_under_shards(&cache_dir)?, 0);
    assert_eq!(fs::read(storage.join("keep.png"))?, original_bytes);
    Ok(())
}

fn seed_multi_volume_webp_cache(
    primary: &Path,
    sdcard: &Path,
    state_dir: &Path,
    cache_dir: &Path,
    session: &SessionId,
) -> TestResult<Vec<u8>> {
    let webp_provider = Arc::new(TestWebpEncoderProvider::new());
    let mut runtime =
        CoreRuntime::open_volumes_with_state_dir(two_volume_specs(primary, sdcard), state_dir)?;
    runtime.set_thumbnail_encoder_provider(Some(
        Arc::clone(&webp_provider) as Arc<dyn ThumbnailEncoderProvider>
    ))?;
    runtime.configure_thumbnail_disk_cache(cache_dir)?;
    let tab_id = active_tab(&mut runtime, session)?;

    let (alpha_thumb, _) = load_thumb(&mut runtime, session, &tab_id, "alpha.png", 96)?;
    assert!(
        alpha_thumb
            .rgba_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .any(|&[_, _, _, a]| a == 0)
    );
    assert!(
        alpha_thumb
            .rgba_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .any(|&[_, _, _, a]| a == 128)
    );
    assert!(
        alpha_thumb
            .rgba_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .any(|&[_, _, _, a]| a == 255)
    );

    let (p_thumb, _) = load_thumb(&mut runtime, session, &tab_id, "shared.png", 120)?;
    assert_eq!((p_thumb.width, p_thumb.height), (120, 80));

    let _ = runtime.execute(CoreCommand::Session {
        session_id: session.clone(),
        action: SessionAction::SwitchVolume {
            volume_id: VolumeId::new("sdcard")?,
        },
    })?;
    let (s_thumb, _) = load_thumb(&mut runtime, session, &tab_id, "shared.png", 120)?;
    assert_eq!((s_thumb.width, s_thumb.height), (80, 120));

    let _ = runtime.execute(CoreCommand::Session {
        session_id: session.clone(),
        action: SessionAction::SwitchVolume {
            volume_id: VolumeId::primary(),
        },
    })?;
    runtime.flush_thumbnail_disk_cache()?;
    assert!(webp_provider.calls() >= 3);
    let disk_files = collect_disk_file_paths(cache_dir)?;
    assert_eq!(disk_files.len(), 3);
    assert!(
        disk_files
            .iter()
            .all(|p| p.extension().and_then(|e| e.to_str()) == Some("webp"))
    );
    Ok(alpha_thumb.rgba_bytes)
}

#[test]
fn restart_reuses_webp_with_alpha_reconciles_os_cleanup_corrupt_journal_invalidation_and_volumes()
-> TestResult {
    let dir = TempDir::new("restart-webp-volumes")?;
    let primary = dir.0.join("primary");
    let sdcard = dir.0.join("sdcard");
    let state_dir = dir.0.join("state");
    let cache_dir = dir.0.join("cache");
    fs::create_dir_all(&primary)?;
    fs::create_dir_all(&sdcard)?;

    fs::write(primary.join("alpha.png"), make_rgba_png(96, 96, 15, true)?)?;
    fs::write(
        primary.join("shared.png"),
        make_rgba_png(120, 80, 10, false)?,
    )?;
    let sdcard_same = make_rgba_png(80, 120, 99, false)?;
    fs::write(sdcard.join("shared.png"), &sdcard_same)?;

    let session = SessionId::new("multi-vol")?;
    let first_alpha_rgba =
        seed_multi_volume_webp_cache(&primary, &sdcard, &state_dir, &cache_dir, &session)?;

    fs::write(cache_dir.join("stray-interrupted.tmp"), b"partial")?;
    let journal_path = cache_dir.join("journal.log");
    let mut corrupt = fs::read_to_string(&journal_path).unwrap_or_default();
    corrupt.push_str("{\"op\":\"put\",\"truncated\":true\n");
    fs::write(&journal_path, corrupt)?;

    {
        let mut reopened = CoreRuntime::open_volumes_with_state_dir(
            two_volume_specs(&primary, &sdcard),
            &state_dir,
        )?;
        reopened.configure_thumbnail_disk_cache(&cache_dir)?;
        assert!(!cache_dir.join("stray-interrupted.tmp").exists());
        let tab_id = active_tab(&mut reopened, &session)?;

        let (reused, hit) = load_thumb(&mut reopened, &session, &tab_id, "alpha.png", 96)?;
        assert!(hit);
        assert_eq!(reused.rgba_bytes, first_alpha_rgba);
        assert_eq!(cache_status(&mut reopened, &session)?.hits, 1);

        let _ = reopened.execute(CoreCommand::RotateImage {
            session_id: session.clone(),
            path: "shared.png".into(),
            direction: RotationDirection::Right90,
        })?;
        let (rotated, rot_hit) = load_thumb(&mut reopened, &session, &tab_id, "shared.png", 120)?;
        assert!(!rot_hit);
        assert_eq!((rotated.width, rotated.height), (80, 120));

        thread::sleep(Duration::from_millis(20));
        fs::write(
            primary.join("alpha.png"),
            make_rgba_png(64, 128, 77, false)?,
        )?;
        let (updated_alpha, ext_hit) =
            load_thumb(&mut reopened, &session, &tab_id, "alpha.png", 96)?;
        assert!(!ext_hit);
        assert_eq!((updated_alpha.width, updated_alpha.height), (48, 96));
        reopened.flush_thumbnail_disk_cache()?;
    }

    for path in collect_disk_file_paths(&cache_dir)? {
        let _ = fs::remove_file(path);
    }
    let mut after_os_cleanup =
        CoreRuntime::open_volumes_with_state_dir(two_volume_specs(&primary, &sdcard), &state_dir)?;
    after_os_cleanup.configure_thumbnail_disk_cache(&cache_dir)?;
    let cleaned = cache_status(&mut after_os_cleanup, &session)?;
    assert_eq!(cleaned.entry_count, 0);
    assert_eq!(cleaned.used_bytes, 0);
    assert_eq!(fs::read(sdcard.join("shared.png"))?, sdcard_same);
    Ok(())
}

#[test]
fn zeex_deletes_and_trash_cleanup_remove_nested_image_and_video_thumbnails_even_when_disabled()
-> TestResult {
    let dir = TempDir::new("zeex-delete")?;
    let storage = dir.0.join("storage");
    let state_dir = dir.0.join("state");
    let cache_dir = dir.0.join("cache");
    fs::create_dir_all(storage.join("album"))?;
    fs::create_dir_all(storage.join("keep_dir"))?;
    fs::write(
        storage.join("album/pic.png"),
        make_rgba_png(120, 120, 1, false)?,
    )?;
    fs::write(storage.join("album/clip.mp4"), b"fake-mp4-nested")?;
    fs::write(storage.join("single.mp4"), b"fake-mp4-single")?;
    fs::write(
        storage.join("keep_dir/stay.png"),
        make_rgba_png(120, 120, 9, false)?,
    )?;

    let video_provider = Arc::new(CountingVideoProvider::new());
    let mut runtime = CoreRuntime::open_with_state_dir(&storage, &state_dir)?;
    runtime.set_video_thumbnail_provider(Some(
        Arc::clone(&video_provider) as Arc<dyn VideoThumbnailProvider>
    ))?;
    runtime.configure_thumbnail_disk_cache(&cache_dir)?;
    let session = SessionId::new("delete-session")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    for path in [
        "album/pic.png",
        "album/clip.mp4",
        "single.mp4",
        "keep_dir/stay.png",
    ] {
        let _ = load_thumb(&mut runtime, &session, &tab_id, path, 120)?;
    }
    runtime.flush_thumbnail_disk_cache()?;
    let before = cache_status(&mut runtime, &session)?;
    assert_eq!(before.entry_count, 4);

    let _ = runtime.execute(CoreCommand::UpdateThumbnailDiskCacheSettings {
        session_id: session.clone(),
        settings: ThumbnailDiskCacheSettings {
            enabled: false,
            max_bytes: DEFAULT_THUMBNAIL_DISK_CACHE_MAX_BYTES,
        },
    })?;

    let CoreEvent::TrashItemsMoved { items, .. } = runtime.execute(CoreCommand::MoveToTrash {
        session_id: session.clone(),
        paths: vec!["album".into(), "single.mp4".into()],
    })?
    else {
        return Err("expected TrashItemsMoved".into());
    };
    assert_eq!(items.len(), 2);
    let after_trash = cache_status(&mut runtime, &session)?;
    assert_eq!(after_trash.entry_count, 1);
    assert!(after_trash.used_bytes < before.used_bytes);
    assert_eq!(count_disk_files_under_shards(&cache_dir)?, 1);

    let single_item = items
        .iter()
        .find(|item| item.original_relative_path == "single.mp4")
        .ok_or("missing single.mp4 trash item")?;
    let _ = runtime.execute(CoreCommand::RestoreFromTrash {
        session_id: session.clone(),
        item_ids: vec![single_item.id.clone()],
        conflict_resolution: None,
    })?;
    let _ = runtime.execute(CoreCommand::UpdateThumbnailDiskCacheSettings {
        session_id: session.clone(),
        settings: ThumbnailDiskCacheSettings {
            enabled: true,
            max_bytes: DEFAULT_THUMBNAIL_DISK_CACHE_MAX_BYTES,
        },
    })?;

    let (regen, regen_hit) = load_thumb(&mut runtime, &session, &tab_id, "single.mp4", 120)?;
    assert!(!regen_hit);
    assert_eq!(regen.media_kind, ThumbnailMediaKind::Video);
    runtime.flush_thumbnail_disk_cache()?;
    assert_eq!(cache_status(&mut runtime, &session)?.entry_count, 2);

    let _ = runtime.execute(CoreCommand::EmptyTrash {
        session_id: session.clone(),
    })?;
    let (_, stay_hit) = load_thumb(&mut runtime, &session, &tab_id, "keep_dir/stay.png", 120)?;
    assert!(stay_hit);
    assert!(video_provider.calls() >= 3);
    Ok(())
}

fn seed_orphan_fixture(
    primary: &Path,
    sdcard: &Path,
    state_dir: &Path,
    cache_dir: &Path,
    session: &SessionId,
) -> TestResult {
    let video_provider = Arc::new(CountingVideoProvider::new());
    let mut runtime =
        CoreRuntime::open_volumes_with_state_dir(two_volume_specs(primary, sdcard), state_dir)?;
    runtime.set_video_thumbnail_provider(Some(
        Arc::clone(&video_provider) as Arc<dyn VideoThumbnailProvider>
    ))?;
    runtime.configure_thumbnail_disk_cache(cache_dir)?;
    let tab_id = active_tab(&mut runtime, session)?;

    for path in ["a.png", "b.mp4", "c.png"] {
        let _ = load_thumb(&mut runtime, session, &tab_id, path, 120)?;
    }
    let _ = runtime.execute(CoreCommand::Session {
        session_id: session.clone(),
        action: SessionAction::SwitchVolume {
            volume_id: VolumeId::new("sdcard")?,
        },
    })?;
    for path in ["sd_keep.png", "sd_gone.mp4"] {
        let _ = load_thumb(&mut runtime, session, &tab_id, path, 120)?;
    }
    runtime.flush_thumbnail_disk_cache()?;
    assert_eq!(cache_status(&mut runtime, session)?.entry_count, 5);
    Ok(())
}

#[test]
fn external_deletions_prune_in_bounded_batches_after_restart_and_offline_volumes_stay_safe()
-> TestResult {
    let dir = TempDir::new("orphan-prune")?;
    let primary = dir.0.join("primary");
    let sdcard = dir.0.join("sdcard");
    let state_dir = dir.0.join("state");
    let cache_dir = dir.0.join("cache");
    fs::create_dir_all(&primary)?;
    fs::create_dir_all(&sdcard)?;
    fs::write(primary.join("a.png"), make_rgba_png(120, 120, 1, false)?)?;
    fs::write(primary.join("b.mp4"), b"fake-mp4-b")?;
    fs::write(primary.join("c.png"), make_rgba_png(120, 120, 3, false)?)?;
    fs::write(
        sdcard.join("sd_keep.png"),
        make_rgba_png(120, 120, 4, false)?,
    )?;
    fs::write(sdcard.join("sd_gone.mp4"), b"fake-mp4-sd")?;

    let session = SessionId::new("orphan-session")?;
    seed_orphan_fixture(&primary, &sdcard, &state_dir, &cache_dir, &session)?;

    fs::remove_file(primary.join("a.png"))?;
    fs::remove_file(primary.join("b.mp4"))?;
    fs::remove_file(sdcard.join("sd_gone.mp4"))?;

    let primary_only = vec![MountedVolumeSpec {
        volume_id: VolumeId::primary(),
        label: "Internal".into(),
        root_path: primary.clone(),
        is_primary: true,
        removable: false,
        capacity: None,
    }];
    let mut reopened = CoreRuntime::open_volumes_with_state_dir(primary_only, &state_dir)?;
    reopened.configure_thumbnail_disk_cache(&cache_dir)?;

    let (removed_offline, deferred_offline) = drain_orphan_batches(&reopened, 2)?;
    assert_eq!(removed_offline, 2);
    assert_eq!(deferred_offline, 2);
    let after_offline = cache_status(&mut reopened, &session)?;
    assert_eq!(after_offline.entry_count, 3);
    assert_eq!(after_offline.orphan_removals, 2);
    assert_eq!(count_disk_files_under_shards(&cache_dir)?, 3);

    let _ = reopened.sync_volumes(two_volume_specs(&primary, &sdcard))?;
    let (removed_remount, _) = drain_orphan_batches(&reopened, 2)?;
    assert_eq!(removed_remount, 1);

    let final_status = cache_status(&mut reopened, &session)?;
    assert_eq!(final_status.entry_count, 2);
    assert_eq!(final_status.orphan_removals, 3);
    assert_eq!(count_disk_files_under_shards(&cache_dir)?, 2);
    Ok(())
}

#[test]
fn inflight_decode_cannot_resurrect_cleared_or_deleted_disk_entry() -> TestResult {
    let dir = TempDir::new("inflight-race")?;
    let storage = dir.0.join("storage");
    let state_dir = dir.0.join("state");
    let cache_dir = dir.0.join("cache");
    fs::create_dir_all(&storage)?;
    fs::write(storage.join("race-clear.mp4"), b"fake-mp4-clear")?;
    fs::write(storage.join("race-delete.mp4"), b"fake-mp4-delete")?;

    let video_provider = Arc::new(CountingVideoProvider::new());
    let mut runtime = CoreRuntime::open_with_state_dir(&storage, &state_dir)?;
    runtime.set_video_thumbnail_provider(Some(
        Arc::clone(&video_provider) as Arc<dyn VideoThumbnailProvider>
    ))?;
    runtime.configure_thumbnail_disk_cache(&cache_dir)?;
    let session = SessionId::new("race-session")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    let (entered_clear, release_clear) = video_provider.pause_path("race-clear.mp4");
    let clear_job =
        runtime.begin_entry_thumbnail(session.clone(), tab_id.clone(), "race-clear.mp4", 120)?;
    let handle_clear = thread::spawn(move || clear_job.run(|| false));
    entered_clear.wait();

    let _ = runtime.execute(CoreCommand::ClearThumbnailDiskCache {
        session_id: session.clone(),
    })?;
    release_clear.wait();
    let clear_res = handle_clear.join().map_err(|_| "clear job panicked")??;
    assert!(matches!(clear_res, CoreEvent::EntryThumbnailLoaded { .. }));
    runtime.flush_thumbnail_disk_cache()?;
    assert_eq!(cache_status(&mut runtime, &session)?.entry_count, 0);
    assert_eq!(count_disk_files_under_shards(&cache_dir)?, 0);

    let (entered_del, release_del) = video_provider.pause_path("race-delete.mp4");
    let del_job = runtime.begin_entry_thumbnail(session.clone(), tab_id, "race-delete.mp4", 120)?;
    let handle_del = thread::spawn(move || del_job.run(|| false));
    entered_del.wait();

    let _ = runtime.execute(CoreCommand::MoveToTrash {
        session_id: session.clone(),
        paths: vec!["race-delete.mp4".into()],
    })?;
    release_del.wait();
    let del_res = handle_del.join().map_err(|_| "delete job panicked")??;
    assert!(matches!(del_res, CoreEvent::EntryThumbnailLoaded { .. }));
    runtime.flush_thumbnail_disk_cache()?;
    assert_eq!(cache_status(&mut runtime, &session)?.entry_count, 0);
    assert_eq!(count_disk_files_under_shards(&cache_dir)?, 0);
    assert!(
        runtime
            .thumbnail_disk_cache_diagnostics()?
            .dropped_stale_writes
            >= 2
    );
    Ok(())
}
