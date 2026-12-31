use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::{
    CoreCommand, CoreEvent, CoreRuntime, DecodedVideoThumbnail, ImageDimensions, SessionAction,
    SessionId, TabId, VideoDetails, VideoThumbnailProvider,
};

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zeex-mov-meta-{prefix}-{nanos}-{seq}"));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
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

fn inspect_one(
    runtime: &mut CoreRuntime,
    session_id: &SessionId,
    tab_id: &TabId,
    path: &str,
) -> Result<Option<VideoDetails>, Box<dyn std::error::Error>> {
    let event = runtime.execute(CoreCommand::InspectDirectoryEntries {
        session_id: session_id.clone(),
        tab_id: tab_id.clone(),
        paths: vec![path.to_owned()],
    })?;
    let CoreEvent::DirectoryEntriesInspected { entries, .. } = event else {
        return Err("expected DirectoryEntriesInspected".into());
    };
    Ok(entries.first().and_then(|entry| entry.video_details))
}

fn put_bytes(buf: &mut [u8], start: usize, bytes: &[u8]) {
    if let Some(slot) = buf.get_mut(start..start + bytes.len()) {
        slot.copy_from_slice(bytes);
    }
}

fn mp4_box(fourcc: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let total = u32::try_from(payload.len() + 8).unwrap_or(8);
    let mut out = Vec::with_capacity(payload.len() + 8);
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(&fourcc);
    out.extend_from_slice(payload);
    out
}

fn qt_ftyp() -> Vec<u8> {
    mp4_box(*b"ftyp", b"qt  \x20\x05\x03\x00qt  ")
}

fn mvhd_v0(timescale: u32, duration: u32) -> Vec<u8> {
    let mut payload = vec![0_u8; 100];
    put_bytes(&mut payload, 12, &timescale.to_be_bytes());
    put_bytes(&mut payload, 16, &duration.to_be_bytes());
    mp4_box(*b"mvhd", &payload)
}

fn mvhd_v1(timescale: u32, duration: u64) -> Vec<u8> {
    let mut payload = vec![0_u8; 112];
    put_bytes(&mut payload, 0, &[1]);
    put_bytes(&mut payload, 20, &timescale.to_be_bytes());
    put_bytes(&mut payload, 24, &duration.to_be_bytes());
    mp4_box(*b"mvhd", &payload)
}

fn tkhd_v0(track_id: u32, enabled: bool, duration: u32, width: u32, height: u32) -> Vec<u8> {
    let mut payload = vec![0_u8; 84];
    put_bytes(&mut payload, 3, &[if enabled { 3 } else { 0 }]);
    put_bytes(&mut payload, 12, &track_id.to_be_bytes());
    put_bytes(&mut payload, 20, &duration.to_be_bytes());
    let identity: [i32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];
    for (idx, val) in identity.iter().enumerate() {
        put_bytes(&mut payload, 40 + idx * 4, &val.to_be_bytes());
    }
    put_bytes(&mut payload, 76, &(width << 16).to_be_bytes());
    put_bytes(&mut payload, 80, &(height << 16).to_be_bytes());
    mp4_box(*b"tkhd", &payload)
}

fn mdhd_v0(timescale: u32, duration: u32) -> Vec<u8> {
    let mut payload = vec![0_u8; 24];
    put_bytes(&mut payload, 12, &timescale.to_be_bytes());
    put_bytes(&mut payload, 16, &duration.to_be_bytes());
    mp4_box(*b"mdhd", &payload)
}

fn hdlr_box(subtype: [u8; 4]) -> Vec<u8> {
    let mut payload = vec![0_u8; 25];
    put_bytes(&mut payload, 8, &subtype);
    mp4_box(*b"hdlr", &payload)
}

fn elst_v0(entries: &[(u32, i32, i32)]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8 + entries.len() * 12);
    payload.extend_from_slice(&0_u32.to_be_bytes());
    payload.extend_from_slice(&u32::try_from(entries.len()).unwrap_or(0).to_be_bytes());
    for &(seg_dur, media_time, rate_fixed) in entries {
        payload.extend_from_slice(&seg_dur.to_be_bytes());
        payload.extend_from_slice(&media_time.to_be_bytes());
        payload.extend_from_slice(&rate_fixed.to_be_bytes());
    }
    mp4_box(*b"edts", &mp4_box(*b"elst", &payload))
}

fn elst_v1(entries: &[(u64, i64, i32)]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8 + entries.len() * 20);
    payload.extend_from_slice(&0x0100_0000_u32.to_be_bytes());
    payload.extend_from_slice(&u32::try_from(entries.len()).unwrap_or(0).to_be_bytes());
    for &(seg_dur, media_time, rate_fixed) in entries {
        payload.extend_from_slice(&seg_dur.to_be_bytes());
        payload.extend_from_slice(&media_time.to_be_bytes());
        payload.extend_from_slice(&rate_fixed.to_be_bytes());
    }
    mp4_box(*b"edts", &mp4_box(*b"elst", &payload))
}

fn stts_minf(entries: &[(u32, u32)]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8 + entries.len() * 8);
    payload.extend_from_slice(&0_u32.to_be_bytes());
    payload.extend_from_slice(&u32::try_from(entries.len()).unwrap_or(0).to_be_bytes());
    for &(count, delta) in entries {
        payload.extend_from_slice(&count.to_be_bytes());
        payload.extend_from_slice(&delta.to_be_bytes());
    }
    let stts = mp4_box(*b"stts", &payload);
    mp4_box(*b"minf", &mp4_box(*b"stbl", &stts))
}

fn build_trak(
    tkhd: &[u8],
    edts: Option<&[u8]>,
    mdhd: &[u8],
    handler: [u8; 4],
    minf: Option<&[u8]>,
) -> Vec<u8> {
    let mut mdia_body = Vec::new();
    mdia_body.extend_from_slice(mdhd);
    mdia_body.extend_from_slice(&hdlr_box(handler));
    if let Some(m) = minf {
        mdia_body.extend_from_slice(m);
    }
    let mut trak_body = Vec::new();
    trak_body.extend_from_slice(tkhd);
    if let Some(e) = edts {
        trak_body.extend_from_slice(e);
    }
    trak_body.extend_from_slice(&mp4_box(*b"mdia", &mdia_body));
    mp4_box(*b"trak", &trak_body)
}

fn wrap_mov(moov_children: &[&[u8]], trailing: &[&[u8]]) -> Vec<u8> {
    let mut moov_body = Vec::new();
    for child in moov_children {
        moov_body.extend_from_slice(child);
    }
    let mut out = Vec::new();
    out.extend_from_slice(&qt_ftyp());
    out.extend_from_slice(&mp4_box(*b"moov", &moov_body));
    for extra in trailing {
        out.extend_from_slice(extra);
    }
    out
}

fn trex_box(track_id: u32, default_sample_duration: u32) -> Vec<u8> {
    let mut payload = vec![0_u8; 24];
    put_bytes(&mut payload, 4, &track_id.to_be_bytes());
    put_bytes(&mut payload, 12, &default_sample_duration.to_be_bytes());
    mp4_box(*b"trex", &payload)
}

fn mehd_v0(duration: u32) -> Vec<u8> {
    let mut payload = vec![0_u8; 8];
    put_bytes(&mut payload, 4, &duration.to_be_bytes());
    mp4_box(*b"mehd", &payload)
}

fn moof_box(
    track_id: u32,
    tfdt: Option<u64>,
    default_dur: Option<u32>,
    sample_count: u32,
    per_sample_durs: Option<&[u32]>,
) -> Vec<u8> {
    let mut tfhd_payload = Vec::new();
    let tfhd_flags: u32 = if default_dur.is_some() { 0x00_0008 } else { 0 };
    tfhd_payload.extend_from_slice(&tfhd_flags.to_be_bytes());
    tfhd_payload.extend_from_slice(&track_id.to_be_bytes());
    if let Some(d) = default_dur {
        tfhd_payload.extend_from_slice(&d.to_be_bytes());
    }
    let tfhd = mp4_box(*b"tfhd", &tfhd_payload);

    let mut trun_payload = Vec::new();
    if let Some(durs) = per_sample_durs {
        trun_payload.extend_from_slice(&0x00_0100_u32.to_be_bytes());
        trun_payload.extend_from_slice(&u32::try_from(durs.len()).unwrap_or(0).to_be_bytes());
        for &d in durs {
            trun_payload.extend_from_slice(&d.to_be_bytes());
        }
    } else {
        trun_payload.extend_from_slice(&0_u32.to_be_bytes());
        trun_payload.extend_from_slice(&sample_count.to_be_bytes());
    }
    let trun = mp4_box(*b"trun", &trun_payload);

    let mut traf_body = Vec::new();
    traf_body.extend_from_slice(&tfhd);
    if let Some(base) = tfdt {
        let mut tfdt_payload = vec![0_u8; 12];
        put_bytes(&mut tfdt_payload, 0, &[1]);
        put_bytes(&mut tfdt_payload, 4, &base.to_be_bytes());
        traf_body.extend_from_slice(&mp4_box(*b"tfdt", &tfdt_payload));
    }
    traf_body.extend_from_slice(&trun);
    mp4_box(*b"moof", &mp4_box(*b"traf", &traf_body))
}

fn mfra_box(track_id: u32, entries: &[(u64, u64)]) -> Vec<u8> {
    let mut tfra_payload = Vec::new();
    tfra_payload.extend_from_slice(&0x0100_0000_u32.to_be_bytes());
    tfra_payload.extend_from_slice(&track_id.to_be_bytes());
    tfra_payload.extend_from_slice(&0_u32.to_be_bytes());
    tfra_payload.extend_from_slice(&u32::try_from(entries.len()).unwrap_or(0).to_be_bytes());
    for &(time, offset) in entries {
        tfra_payload.extend_from_slice(&time.to_be_bytes());
        tfra_payload.extend_from_slice(&offset.to_be_bytes());
        tfra_payload.extend_from_slice(&[1_u8, 1, 1]);
    }
    let tfra = mp4_box(*b"tfra", &tfra_payload);
    let mfra_total = u32::try_from(8 + tfra.len() + 16).unwrap_or(24);
    let mut mfro_payload = vec![0_u8; 8];
    put_bytes(&mut mfro_payload, 4, &mfra_total.to_be_bytes());
    let mfro = mp4_box(*b"mfro", &mfro_payload);
    let mut body = Vec::new();
    body.extend_from_slice(&tfra);
    body.extend_from_slice(&mfro);
    mp4_box(*b"mfra", &body)
}

#[derive(Debug)]
struct CountingFallbackProvider {
    details: VideoDetails,
    calls: AtomicU64,
}

impl VideoThumbnailProvider for CountingFallbackProvider {
    fn extract_thumbnail(
        &self,
        _resolved_path: &Path,
        _max_dimension: u32,
    ) -> Option<DecodedVideoThumbnail> {
        None
    }

    fn extract_metadata(&self, _resolved_path: &Path) -> Option<VideoDetails> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Some(self.details)
    }
}

#[test]
fn mov_rejects_zero_and_indeterminate_mvhd_sentinels_and_uses_track_duration()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("sentinels")?;
    let vid_trak = build_trak(
        &tkhd_v0(1, true, 12_000, 1280, 720),
        None,
        &mdhd_v0(30_000, 360_000),
        *b"vide",
        None,
    );
    fs::write(
        dir.0.join("zero_mvhd.mov"),
        wrap_mov(&[&mvhd_v0(1000, 0), &vid_trak], &[]),
    )?;
    fs::write(
        dir.0.join("i32max_mvhd.mov"),
        wrap_mov(&[&mvhd_v0(44_100, 0x7FFF_FFFF), &vid_trak], &[]),
    )?;
    fs::write(
        dir.0.join("u32max_mvhd.mov"),
        wrap_mov(&[&mvhd_v0(1000, u32::MAX), &vid_trak], &[]),
    )?;
    fs::write(
        dir.0.join("i64max_mvhd.mov"),
        wrap_mov(&[&mvhd_v1(1000, 0x7FFF_FFFF_FFFF_FFFF), &vid_trak], &[]),
    )?;
    let stts_only_trak = build_trak(
        &tkhd_v0(1, true, 0, 1920, 1080),
        None,
        &mdhd_v0(30_000, 0),
        *b"vide",
        Some(&stts_minf(&[(270, 1000)])),
    );
    fs::write(
        dir.0.join("stts_recovery.mov"),
        wrap_mov(&[&mvhd_v0(1000, 0), &stts_only_trak], &[]),
    )?;

    let mut runtime = CoreRuntime::open(&dir.0)?;
    let session = SessionId::new("mov-sentinels")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    for name in [
        "zero_mvhd.mov",
        "i32max_mvhd.mov",
        "u32max_mvhd.mov",
        "i64max_mvhd.mov",
    ] {
        assert_eq!(
            inspect_one(&mut runtime, &session, &tab_id, name)?,
            Some(VideoDetails {
                dimensions: Some(ImageDimensions {
                    width: 1280,
                    height: 720,
                }),
                duration_ms: Some(12_000),
            }),
            "failed for {name}"
        );
    }
    assert_eq!(
        inspect_one(&mut runtime, &session, &tab_id, "stts_recovery.mov")?,
        Some(VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 1920,
                height: 1080,
            }),
            duration_ms: Some(9_000),
        })
    );
    Ok(())
}

#[test]
fn mov_respects_edit_lists_for_trims_offsets_and_variable_playback_rates()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("elst")?;
    let trimmed_trak = build_trak(
        &tkhd_v0(1, true, 4_000, 640, 360),
        Some(&elst_v0(&[(4_000, 15_000, 0x0001_0000)])),
        &mdhd_v0(30_000, 360_000),
        *b"vide",
        None,
    );
    fs::write(
        dir.0.join("trimmed_stale_mvhd.mov"),
        wrap_mov(&[&mvhd_v0(1000, 12_000), &trimmed_trak], &[]),
    )?;

    let offset_trak = build_trak(
        &tkhd_v0(1, true, 6_500, 640, 360),
        Some(&elst_v0(&[
            (1_500, -1, 0x0001_0000),
            (5_000, 1024, 0x0001_0000),
        ])),
        &mdhd_v0(15_360, 184_320),
        *b"vide",
        None,
    );
    fs::write(
        dir.0.join("empty_edit_offset.mov"),
        wrap_mov(&[&mvhd_v0(1000, 12_000), &offset_trak], &[]),
    )?;

    let slomo_trak = build_trak(
        &tkhd_v0(1, true, 24_000, 1920, 1080),
        Some(&elst_v0(&[(24_000, 0, 0x0000_8000)])),
        &mdhd_v0(30_000, 360_000),
        *b"vide",
        None,
    );
    fs::write(
        dir.0.join("slomo_half_rate.mov"),
        wrap_mov(&[&mvhd_v0(1000, 12_000), &slomo_trak], &[]),
    )?;

    let open_ended_slomo_trak = build_trak(
        &tkhd_v0(1, true, 0, 1920, 1080),
        Some(&elst_v1(&[(0, 30_000, 0x0000_8000)])),
        &mdhd_v0(30_000, 120_000),
        *b"vide",
        None,
    );
    fs::write(
        dir.0.join("open_ended_slomo_v1.mov"),
        wrap_mov(&[&mvhd_v0(1000, 0), &open_ended_slomo_trak], &[]),
    )?;

    let mut runtime = CoreRuntime::open(&dir.0)?;
    let session = SessionId::new("mov-elst")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    assert_eq!(
        inspect_one(&mut runtime, &session, &tab_id, "trimmed_stale_mvhd.mov")?
            .and_then(|v| v.duration_ms),
        Some(4_000)
    );
    assert_eq!(
        inspect_one(&mut runtime, &session, &tab_id, "empty_edit_offset.mov")?
            .and_then(|v| v.duration_ms),
        Some(6_500)
    );
    assert_eq!(
        inspect_one(&mut runtime, &session, &tab_id, "slomo_half_rate.mov")?
            .and_then(|v| v.duration_ms),
        Some(24_000)
    );
    assert_eq!(
        inspect_one(&mut runtime, &session, &tab_id, "open_ended_slomo_v1.mov")?
            .and_then(|v| v.duration_ms),
        Some(6_000)
    );
    Ok(())
}

#[test]
fn mov_handles_fragmented_mehd_sidx_moof_and_mfra() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("fragmented")?;
    let empty_vid = build_trak(
        &tkhd_v0(1, true, 0, 1280, 720),
        None,
        &mdhd_v0(15_360, 0),
        *b"vide",
        None,
    );

    let mvex_with_mehd = mp4_box(*b"mvex", &[mehd_v0(15_000), trex_box(1, 512)].concat());
    fs::write(
        dir.0.join("frag_mehd.mov"),
        wrap_mov(&[&mvhd_v0(1000, 0), &empty_vid, &mvex_with_mehd], &[]),
    )?;

    let mvex_trex = mp4_box(*b"mvex", &trex_box(1, 512));
    let mut sidx_payload = vec![0_u8; 24 + 24];
    put_bytes(&mut sidx_payload, 4, &1_u32.to_be_bytes());
    put_bytes(&mut sidx_payload, 8, &1000_u32.to_be_bytes());
    put_bytes(&mut sidx_payload, 22, &2_u16.to_be_bytes());
    put_bytes(&mut sidx_payload, 28, &3_500_u32.to_be_bytes());
    put_bytes(&mut sidx_payload, 40, &4_500_u32.to_be_bytes());
    let sidx = mp4_box(*b"sidx", &sidx_payload);
    fs::write(
        dir.0.join("frag_sidx.mov"),
        wrap_mov(&[&mvhd_v0(1000, 0), &empty_vid, &mvex_trex], &[&sidx]),
    )?;

    let moof1 = moof_box(1, Some(0), None, 250, None);
    let mdat1 = mp4_box(*b"mdat", &[0_u8; 32]);
    let moof2 = moof_box(1, Some(128_000), None, 200, None);
    let mdat2 = mp4_box(*b"mdat", &[0_u8; 32]);
    fs::write(
        dir.0.join("frag_moof_scan.mov"),
        wrap_mov(
            &[&mvhd_v0(1000, 0), &empty_vid, &mvex_trex],
            &[&moof1, &mdat1, &moof2, &mdat2],
        ),
    )?;

    let prefix = wrap_mov(
        &[&mvhd_v0(1000, 0), &empty_vid, &mvex_trex],
        &[&moof1, &mdat1],
    );
    let moof2_offset = u64::try_from(prefix.len())?;
    let moof3 = moof_box(1, Some(230_400), None, 0, Some(&[7_680, 7_680]));
    let mdat3 = mp4_box(*b"mdat", &[0_u8; 16]);
    let mfra = mfra_box(1, &[(0, 0), (128_000, moof2_offset)]);
    let mut with_mfra = prefix;
    with_mfra.extend_from_slice(&moof2);
    with_mfra.extend_from_slice(&mdat2);
    with_mfra.extend_from_slice(&moof3);
    with_mfra.extend_from_slice(&mdat3);
    with_mfra.extend_from_slice(&mfra);
    fs::write(dir.0.join("frag_mfra.mov"), with_mfra)?;

    let fallback = Arc::new(CountingFallbackProvider {
        details: VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 1280,
                height: 720,
            }),
            duration_ms: Some(18_500),
        },
        calls: AtomicU64::new(0),
    });
    let mut runtime = CoreRuntime::open(&dir.0)?;
    runtime.set_video_thumbnail_provider(Some(fallback.clone()))?;
    let session = SessionId::new("mov-frag")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    for (name, expected_ms) in [
        ("frag_mehd.mov", 15_000),
        ("frag_moof_scan.mov", 15_000),
        ("frag_sidx.mov", 8_000),
        ("frag_mfra.mov", 16_000),
    ] {
        assert_eq!(
            inspect_one(&mut runtime, &session, &tab_id, name)?,
            Some(VideoDetails {
                dimensions: Some(ImageDimensions {
                    width: 1280,
                    height: 720,
                }),
                duration_ms: Some(expected_ms),
            }),
            "failed for {name}"
        );
    }
    assert_eq!(fallback.calls.load(Ordering::Relaxed), 0);
    Ok(())
}

#[test]
fn mov_falls_back_when_fragmented_duration_is_unreadable_and_sanitizes_zero()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("fragmented-fallback")?;
    let empty_vid = build_trak(
        &tkhd_v0(1, true, 0, 1280, 720),
        None,
        &mdhd_v0(15_360, 0),
        *b"vide",
        None,
    );
    let mvex_trex = mp4_box(*b"mvex", &trex_box(1, 512));
    fs::write(
        dir.0.join("frag_no_moof.mov"),
        wrap_mov(&[&mvhd_v0(1000, 0), &empty_vid, &mvex_trex], &[]),
    )?;

    let fallback = Arc::new(CountingFallbackProvider {
        details: VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 1280,
                height: 720,
            }),
            duration_ms: Some(18_500),
        },
        calls: AtomicU64::new(0),
    });
    let mut runtime = CoreRuntime::open(&dir.0)?;
    runtime.set_video_thumbnail_provider(Some(fallback.clone()))?;
    let session = SessionId::new("mov-frag-fallback")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    assert_eq!(
        inspect_one(&mut runtime, &session, &tab_id, "frag_no_moof.mov")?,
        Some(VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 1280,
                height: 720,
            }),
            duration_ms: Some(18_500),
        })
    );
    assert_eq!(fallback.calls.load(Ordering::Relaxed), 1);

    let zero_fallback = Arc::new(CountingFallbackProvider {
        details: VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 1280,
                height: 720,
            }),
            duration_ms: Some(0),
        },
        calls: AtomicU64::new(0),
    });
    runtime.set_video_thumbnail_provider(Some(zero_fallback))?;
    fs::write(
        dir.0.join("frag_no_moof.mov"),
        wrap_mov(
            &[
                &mvhd_v0(1000, 0),
                &build_trak(
                    &tkhd_v0(1, true, 0, 1280, 720),
                    None,
                    &mdhd_v0(30_000, 0),
                    *b"vide",
                    None,
                ),
                &mvex_trex,
            ],
            &[&mp4_box(*b"free", &[0_u8; 8])],
        ),
    )?;
    assert_eq!(
        inspect_one(&mut runtime, &session, &tab_id, "frag_no_moof.mov")?,
        Some(VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 1280,
                height: 720,
            }),
            duration_ms: None,
        })
    );
    Ok(())
}

#[test]
fn mov_prefers_main_video_over_poster_tracks_ignores_timecode_and_invalidates_cache()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("multitrack")?;
    let disabled_poster = build_trak(
        &tkhd_v0(1, false, 100, 320, 240),
        None,
        &mdhd_v0(1000, 100),
        *b"vide",
        Some(&stts_minf(&[(1, 100)])),
    );
    let enabled_still_poster = build_trak(
        &tkhd_v0(2, true, 12_000, 320, 240),
        None,
        &mdhd_v0(1000, 12_000),
        *b"vide",
        Some(&stts_minf(&[(1, 12_000)])),
    );
    let main_video = build_trak(
        &tkhd_v0(3, true, 10_000, 1920, 1080),
        Some(&elst_v0(&[(10_000, 0, 0x0001_0000)])),
        &mdhd_v0(30_000, 300_000),
        *b"vide",
        Some(&stts_minf(&[(300, 1000)])),
    );
    let timecode_track = build_trak(
        &tkhd_v0(4, true, 3_600_000, 0, 0),
        None,
        &mdhd_v0(1000, 3_600_000),
        *b"tmcd",
        None,
    );
    let audio_track = build_trak(
        &tkhd_v0(5, true, 11_000, 0, 0),
        Some(&elst_v0(&[(11_000, 0, 0x0001_0000)])),
        &mdhd_v0(44_100, 485_100),
        *b"soun",
        None,
    );

    fs::write(
        dir.0.join("multi.mov"),
        wrap_mov(
            &[
                &mvhd_v0(1000, 3_600_000),
                &disabled_poster,
                &enabled_still_poster,
                &main_video,
                &timecode_track,
                &audio_track,
            ],
            &[],
        ),
    )?;
    fs::write(
        dir.0.join("truncated.mov"),
        b"\x00\x00\x00\x14ftypqt  \x00\x00\x00\x20moov\x00\x00",
    )?;

    let mut runtime = CoreRuntime::open(&dir.0)?;
    let session = SessionId::new("mov-multi")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    assert_eq!(
        inspect_one(&mut runtime, &session, &tab_id, "multi.mov")?,
        Some(VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 1920,
                height: 1080,
            }),
            duration_ms: Some(11_000),
        })
    );
    assert_eq!(
        inspect_one(&mut runtime, &session, &tab_id, "truncated.mov")?,
        None
    );

    let replacement_vid = build_trak(
        &tkhd_v0(1, true, 5_000, 640, 360),
        Some(&elst_v0(&[(5_000, 0, 0x0001_0000)])),
        &mdhd_v0(30_000, 150_000),
        *b"vide",
        Some(&stts_minf(&[(150, 1000)])),
    );
    fs::write(
        dir.0.join("multi.mov"),
        wrap_mov(&[&mvhd_v0(1000, 5_000), &replacement_vid], &[]),
    )?;
    assert_eq!(
        inspect_one(&mut runtime, &session, &tab_id, "multi.mov")?,
        Some(VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 640,
                height: 360,
            }),
            duration_ms: Some(5_000),
        })
    );
    Ok(())
}
