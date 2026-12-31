use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use jpeg_encoder::{ColorType, Encoder as JpegEncoder};
use zeex_core::{
    CoreCommand, CoreEvent, CoreRuntime, DecodedVideoThumbnail, ElementaryVideoFrame,
    SessionAction, SessionId, TabId, ThumbnailDiskCacheSettings, ThumbnailMediaKind,
    VideoElementaryCodec, VideoThumbnailProvider, ZeexError,
};

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zeex-avi-thumbs-{prefix}-{nanos}-{seq}"));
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

fn riff_chunk(id: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len() + (payload.len() & 1));
    out.extend_from_slice(&id);
    out.extend_from_slice(&u32::try_from(payload.len()).unwrap_or(0).to_le_bytes());
    out.extend_from_slice(payload);
    if (payload.len() & 1) == 1 {
        out.push(0);
    }
    out
}

fn riff_list(list_type: [u8; 4], body: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(4 + body.len());
    payload.extend_from_slice(&list_type);
    payload.extend_from_slice(body);
    riff_chunk(*b"LIST", &payload)
}

fn build_bih(
    width: i32,
    height: i32,
    bit_count: u16,
    compression: [u8; 4],
    extradata: &[u8],
) -> Vec<u8> {
    let mut bih = vec![0_u8; 40 + extradata.len()];
    let size = u32::try_from(bih.len()).unwrap_or(40);
    put(&mut bih, 0, &size.to_le_bytes());
    put(&mut bih, 4, &width.to_le_bytes());
    put(&mut bih, 8, &height.to_le_bytes());
    put(&mut bih, 12, &1_u16.to_le_bytes());
    put(&mut bih, 14, &bit_count.to_le_bytes());
    put(&mut bih, 16, &compression);
    put(&mut bih, 40, extradata);
    bih
}

fn put(buf: &mut [u8], start: usize, bytes: &[u8]) {
    if let Some(slot) = buf.get_mut(start..start + bytes.len()) {
        slot.copy_from_slice(bytes);
    }
}

#[derive(Clone, Copy)]
enum AviLayout {
    StandardWithIdx1,
    StandardWithoutIdx1,
    OpenDmlAvixRecStream1,
}

struct AviSpec<'a> {
    width: i32,
    height: i32,
    bit_count: u16,
    handler: [u8; 4],
    compression: [u8; 4],
    extradata: &'a [u8],
    layout: AviLayout,
    frames: &'a [&'a [u8]],
}

fn build_avi(spec: &AviSpec<'_>) -> Vec<u8> {
    let mut avih = vec![0_u8; 56];
    put(&mut avih, 0, &40_000_u32.to_le_bytes());
    put(
        &mut avih,
        16,
        &u32::try_from(spec.frames.len()).unwrap_or(0).to_le_bytes(),
    );
    put(&mut avih, 32, &spec.width.unsigned_abs().to_le_bytes());
    put(&mut avih, 36, &spec.height.unsigned_abs().to_le_bytes());

    let mut hdrl_body = riff_chunk(*b"avih", &avih);
    let is_avix = matches!(spec.layout, AviLayout::OpenDmlAvixRecStream1);
    if is_avix {
        let mut audio_header = vec![0_u8; 56];
        put(&mut audio_header, 0, b"auds");
        let audio_list = riff_list(*b"strl", &riff_chunk(*b"strh", &audio_header));
        hdrl_body.extend_from_slice(&audio_list);
    }
    let mut vid_strh = vec![0_u8; 56];
    put(&mut vid_strh, 0, b"vids");
    put(&mut vid_strh, 4, &spec.handler);
    let bih = build_bih(
        spec.width,
        spec.height,
        spec.bit_count,
        spec.compression,
        spec.extradata,
    );
    let mut vid_strl_body = riff_chunk(*b"strh", &vid_strh);
    vid_strl_body.extend_from_slice(&riff_chunk(*b"strf", &bih));
    hdrl_body.extend_from_slice(&riff_list(*b"strl", &vid_strl_body));
    let hdrl = riff_list(*b"hdrl", &hdrl_body);

    let chunk_id: [u8; 4] = if is_avix { *b"01dc" } else { *b"00dc" };

    let mut movi_inner = Vec::new();
    let mut idx1_entries = Vec::new();
    for (idx, frame) in spec.frames.iter().enumerate() {
        let rel_off = u32::try_from(4 + movi_inner.len()).unwrap_or(4);
        let chunk = riff_chunk(chunk_id, frame);
        if is_avix {
            movi_inner.extend_from_slice(&riff_list(*b"rec ", &chunk));
        } else {
            movi_inner.extend_from_slice(&chunk);
        }
        let flags: u32 = if idx == 0 { 0x10 } else { 0 };
        idx1_entries.extend_from_slice(&chunk_id);
        idx1_entries.extend_from_slice(&flags.to_le_bytes());
        idx1_entries.extend_from_slice(&rel_off.to_le_bytes());
        idx1_entries.extend_from_slice(&u32::try_from(frame.len()).unwrap_or(0).to_le_bytes());
    }

    let mut riff_body = Vec::new();
    riff_body.extend_from_slice(b"AVI ");
    riff_body.extend_from_slice(&hdrl);
    if is_avix {
        riff_body.extend_from_slice(&riff_list(*b"movi", &[]));
    } else {
        riff_body.extend_from_slice(&riff_list(*b"movi", &movi_inner));
        if matches!(spec.layout, AviLayout::StandardWithIdx1) {
            riff_body.extend_from_slice(&riff_chunk(*b"idx1", &idx1_entries));
        }
    }

    let mut out = riff_chunk(*b"RIFF", &riff_body);
    if is_avix {
        let mut avix_body = Vec::new();
        avix_body.extend_from_slice(b"AVIX");
        avix_body.extend_from_slice(&riff_list(*b"movi", &movi_inner));
        out.extend_from_slice(&riff_chunk(*b"RIFF", &avix_body));
    }
    out
}

fn make_jpeg(width: u16, height: u16, rgb: [u8; 3]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut out = Vec::new();
    let mut pixels = Vec::with_capacity(usize::from(width) * usize::from(height) * 3);
    for _ in 0..(usize::from(width) * usize::from(height)) {
        pixels.extend_from_slice(&rgb);
    }
    let encoder = JpegEncoder::new(&mut out, 85);
    encoder.encode(&pixels, width, height, ColorType::Rgb)?;
    Ok(out)
}

fn strip_jpeg_dht(jpeg: &[u8]) -> Vec<u8> {
    if jpeg.len() < 4 || jpeg.get(0..2) != Some(&[0xFF, 0xD8]) {
        return jpeg.to_vec();
    }
    let mut out = Vec::with_capacity(jpeg.len());
    out.extend_from_slice(&[0xFF, 0xD8]);
    let mut pos = 2_usize;
    while pos + 2 <= jpeg.len() {
        let Some(&p0) = jpeg.get(pos) else {
            break;
        };
        if p0 != 0xFF {
            break;
        }
        let seg_start = pos;
        while pos < jpeg.len() && jpeg.get(pos) == Some(&0xFF) {
            pos += 1;
        }
        let Some(&marker) = jpeg.get(pos) else {
            break;
        };
        pos += 1;
        if marker == 0xDA {
            if let Some(rest) = jpeg.get(seg_start..) {
                out.extend_from_slice(rest);
            }
            break;
        }
        let Some(len_bytes) = jpeg.get(pos..pos + 2) else {
            break;
        };
        let seg_len = usize::from(u16::from_be_bytes([
            len_bytes.first().copied().unwrap_or(0),
            len_bytes.get(1).copied().unwrap_or(0),
        ]));
        let seg_end = pos.saturating_add(seg_len);
        if marker != 0xC4
            && let Some(slice) = jpeg.get(seg_start..seg_end)
        {
            out.extend_from_slice(slice);
        }
        pos = seg_end;
    }
    out
}

#[derive(Debug)]
struct ElementaryMockProvider {
    extract_calls: AtomicU64,
    decode_calls: AtomicU64,
    received: Mutex<Vec<ElementaryVideoFrame>>,
}

impl ElementaryMockProvider {
    fn new() -> Self {
        Self {
            extract_calls: AtomicU64::new(0),
            decode_calls: AtomicU64::new(0),
            received: Mutex::new(Vec::new()),
        }
    }
}

impl VideoThumbnailProvider for ElementaryMockProvider {
    fn extract_thumbnail(
        &self,
        _resolved_path: &Path,
        _max_dimension: u32,
    ) -> Option<DecodedVideoThumbnail> {
        self.extract_calls.fetch_add(1, Ordering::Relaxed);
        None
    }

    fn decode_video_frame(
        &self,
        frame: &ElementaryVideoFrame,
        max_dimension: u32,
    ) -> Option<DecodedVideoThumbnail> {
        self.decode_calls.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut guard) = self.received.lock() {
            guard.push(frame.clone());
        }
        let w = max_dimension.min(64);
        let h = (w / 2).max(1);
        let len = usize::try_from(w * h * 4).ok()?;
        Some(DecodedVideoThumbnail {
            width: w,
            height: h,
            rgba_bytes: vec![0x77_u8; len],
        })
    }
}

fn simple_avi(width: i32, height: i32, fourcc: [u8; 4], frame: &[u8]) -> Vec<u8> {
    build_avi(&AviSpec {
        width,
        height,
        bit_count: 24,
        handler: fourcc,
        compression: fourcc,
        extradata: &[],
        layout: AviLayout::StandardWithIdx1,
        frames: &[frame],
    })
}

fn load_thumb(
    runtime: &mut CoreRuntime,
    session_id: &SessionId,
    tab_id: &TabId,
    path: &str,
    max_size: u32,
) -> Result<(zeex_core::EntryThumbnail, bool), Box<dyn std::error::Error>> {
    let event = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session_id.clone(),
        tab_id: tab_id.clone(),
        path: path.to_owned(),
        max_size,
    })?;
    let CoreEvent::EntryThumbnailLoaded {
        thumbnail,
        cache_hit,
        ..
    } = event
    else {
        return Err("expected EntryThumbnailLoaded".into());
    };
    Ok((thumbnail, cache_hit))
}

#[test]
fn avi_mjpeg_decodes_natively_with_and_without_dht_and_invalidates_memory_and_disk_caches()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("mjpeg")?;
    let cache_dir = dir.0.join("thumb_cache");
    let frame_a = make_jpeg(320, 160, [220, 40, 30])?;
    let frame_no_dht = strip_jpeg_dht(&frame_a);
    let frame_b = make_jpeg(160, 320, [30, 60, 220])?;

    fs::write(
        dir.0.join("camera.avi"),
        simple_avi(320, 160, *b"MJPG", &frame_a),
    )?;
    fs::write(
        dir.0.join("nodht_avix.avi"),
        build_avi(&AviSpec {
            width: 320,
            height: 160,
            bit_count: 24,
            handler: *b"MJPG",
            compression: *b"mjpg",
            extradata: &[],
            layout: AviLayout::OpenDmlAvixRecStream1,
            frames: &[&frame_no_dht],
        }),
    )?;

    let mut runtime = CoreRuntime::open(&dir.0)?;
    runtime
        .image_engine()
        .configure_thumbnail_disk_cache(&cache_dir, ThumbnailDiskCacheSettings::default())?;
    let session = SessionId::new("avi-mjpeg")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    let (first, first_hit) = load_thumb(&mut runtime, &session, &tab_id, "camera.avi", 96)?;
    assert!(!first_hit);
    assert_eq!(first.media_kind, ThumbnailMediaKind::Video);
    assert_eq!((first.width, first.height), (96, 48));

    let (_, second_hit) = load_thumb(&mut runtime, &session, &tab_id, "camera.avi", 96)?;
    assert!(second_hit);

    let (nodht_thumb, _) = load_thumb(&mut runtime, &session, &tab_id, "nodht_avix.avi", 96)?;
    assert_eq!(nodht_thumb.media_kind, ThumbnailMediaKind::Video);
    assert_eq!((nodht_thumb.width, nodht_thumb.height), (96, 48));

    runtime.image_engine().flush_thumbnail_disk_cache()?;
    fs::write(
        dir.0.join("camera.avi"),
        simple_avi(160, 320, *b"MJPG", &frame_b),
    )?;
    runtime.image_engine().invalidate_path("camera.avi")?;
    let (after, after_hit) = load_thumb(&mut runtime, &session, &tab_id, "camera.avi", 96)?;
    assert!(!after_hit);
    assert_eq!((after.width, after.height), (48, 96));
    Ok(())
}

#[test]
fn avi_raw_bgr_decodes_both_top_down_and_bottom_up_frames_natively()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("raw-bgr")?;
    let mut bgr_frame = Vec::with_capacity(64 * 32 * 3);
    for y in 0..32_u32 {
        for _ in 0..64_u32 {
            if y < 16 {
                bgr_frame.extend_from_slice(&[10, 20, 240]);
            } else {
                bgr_frame.extend_from_slice(&[240, 20, 10]);
            }
        }
    }
    fs::write(
        dir.0.join("topdown.avi"),
        build_avi(&AviSpec {
            width: 64,
            height: -32,
            bit_count: 24,
            handler: [0; 4],
            compression: [0; 4],
            extradata: &[],
            layout: AviLayout::StandardWithoutIdx1,
            frames: &[&bgr_frame],
        }),
    )?;
    fs::write(
        dir.0.join("bottomup.avi"),
        build_avi(&AviSpec {
            width: 64,
            height: 32,
            bit_count: 24,
            handler: *b"DIB ",
            compression: *b"DIB ",
            extradata: &[],
            layout: AviLayout::StandardWithIdx1,
            frames: &[&bgr_frame],
        }),
    )?;

    let mut runtime = CoreRuntime::open(&dir.0)?;
    let session = SessionId::new("avi-raw")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    let top = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        path: "topdown.avi".into(),
        max_size: 64,
    })?;
    let CoreEvent::EntryThumbnailLoaded {
        thumbnail: top_thumb,
        ..
    } = top
    else {
        return Err("expected EntryThumbnailLoaded for topdown.avi".into());
    };
    assert_eq!((top_thumb.width, top_thumb.height), (64, 32));
    assert_eq!(
        top_thumb.rgba_bytes.get(0..4),
        Some(&[240, 20, 10, 255][..])
    );

    let bottom = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session,
        tab_id,
        path: "bottomup.avi".into(),
        max_size: 64,
    })?;
    let CoreEvent::EntryThumbnailLoaded {
        thumbnail: bottom_thumb,
        ..
    } = bottom
    else {
        return Err("expected EntryThumbnailLoaded for bottomup.avi".into());
    };
    assert_eq!((bottom_thumb.width, bottom_thumb.height), (64, 32));
    assert_eq!(
        bottom_thumb.rgba_bytes.get(0..4),
        Some(&[10, 20, 240, 255][..])
    );
    Ok(())
}

#[test]
fn avi_elementary_demux_extracts_codec_config_for_xvid_and_h264_and_rejects_corrupt_or_unsupported()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("elementary")?;
    let xvid_frame = [
        0x00, 0x00, 0x01, 0xB0, 0x01, 0x00, 0x00, 0x01, 0x20, 0x00, 0x84, 0x00, 0x00, 0x01, 0xB6,
        0x10, 0x20, 0x30,
    ];
    let h264_frame = [
        0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x1E, 0x00, 0x00, 0x00, 0x01, 0x68, 0xEB, 0xE3,
        0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21,
    ];

    fs::write(
        dir.0.join("xvid.avi"),
        simple_avi(640, 360, *b"XVID", &xvid_frame),
    )?;
    fs::write(
        dir.0.join("h264.avi"),
        simple_avi(640, 360, *b"H264", &h264_frame),
    )?;
    fs::write(
        dir.0.join("unsupported_div3.avi"),
        simple_avi(320, 240, *b"MP43", &[1, 2, 3, 4]),
    )?;
    fs::write(dir.0.join("corrupt.avi"), b"RIFFxxxxAVI garbage")?;
    fs::write(dir.0.join("empty.avi"), b"")?;

    let provider = Arc::new(ElementaryMockProvider::new());
    let mut runtime = CoreRuntime::open(&dir.0)?;
    runtime.set_video_thumbnail_provider(Some(Arc::clone(&provider) as _))?;
    let session = SessionId::new("avi-elem")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    let _ = load_thumb(&mut runtime, &session, &tab_id, "xvid.avi", 96)?;
    let _ = load_thumb(&mut runtime, &session, &tab_id, "h264.avi", 96)?;

    for bad in ["unsupported_div3.avi", "corrupt.avi", "empty.avi"] {
        let err = runtime.execute(CoreCommand::LoadEntryThumbnail {
            session_id: session.clone(),
            tab_id: tab_id.clone(),
            path: bad.into(),
            max_size: 96,
        });
        assert!(
            matches!(err, Err(ZeexError::InvalidImageData { .. })),
            "expected InvalidImageData for {bad}"
        );
    }

    assert_eq!(provider.decode_calls.load(Ordering::Relaxed), 2);
    let received = provider.received.lock().map_err(|_| "poisoned")?;
    let first = received.first().ok_or("missing xvid frame")?;
    assert_eq!(first.codec, VideoElementaryCodec::Mpeg4);
    assert_eq!(Some(first.codec_config.as_slice()), xvid_frame.get(..11));
    assert_eq!(Some(first.frame_bytes.as_slice()), xvid_frame.get(11..));

    let second = received.get(1).ok_or("missing h264 frame")?;
    assert_eq!(second.codec, VideoElementaryCodec::Avc);
    assert_eq!(Some(second.codec_config.as_slice()), h264_frame.get(..15));
    assert_eq!(Some(second.frame_bytes.as_slice()), h264_frame.get(15..));
    Ok(())
}
