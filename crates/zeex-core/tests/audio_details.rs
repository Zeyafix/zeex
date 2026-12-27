#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::{
    AudioDetails, ClientKind, CoreCommand, CoreEvent, CoreRuntime, DecodedVideoThumbnail,
    SessionId, VideoThumbnailProvider,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../temp")
            .join(format!("audio-details-{label}-{stamp}-{seq}"));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn put_bytes(buf: &mut [u8], start: usize, bytes: &[u8]) {
    if let Some(slot) = buf.get_mut(start..start + bytes.len()) {
        slot.copy_from_slice(bytes);
    }
}

fn make_cbr_mp3(bitrate_index: u8, frame_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + frame_len * 2);
    out.extend_from_slice(b"ID3\x03\x00\x00\x00\x00\x00\x00");
    let header = [0xFF, 0xFB, (bitrate_index << 4), 0x00];
    for _ in 0..2 {
        out.extend_from_slice(&header);
        out.resize(out.len() + frame_len.saturating_sub(4), 0);
    }
    out
}

fn make_vbr_mp3_xing(frame_count: u32, total_bytes: u32) -> Vec<u8> {
    let block_len = 417_usize;
    let mut first_block = vec![0_u8; block_len];
    put_bytes(&mut first_block, 0, &[0xFF, 0xFB, 0x90, 0x00]);
    let xing = 36_usize;
    put_bytes(&mut first_block, xing, b"Xing");
    put_bytes(&mut first_block, xing + 4, &0x03_u32.to_be_bytes());
    put_bytes(&mut first_block, xing + 8, &frame_count.to_be_bytes());
    put_bytes(&mut first_block, xing + 12, &total_bytes.to_be_bytes());
    let mut second_block = vec![0_u8; block_len];
    put_bytes(&mut second_block, 0, &[0xFF, 0xFB, 0x90, 0x00]);
    let mut out = first_block;
    out.extend_from_slice(&second_block);
    out
}

fn make_wav(sample_rate: u32, channels: u16, bits_per_sample: u16) -> Vec<u8> {
    let avg_bytes_per_sec = sample_rate * u32::from(channels) * u32::from(bits_per_sample) / 8;
    let block_align = channels * (bits_per_sample / 8);
    let mut fmt = Vec::with_capacity(16);
    fmt.extend_from_slice(&1_u16.to_le_bytes());
    fmt.extend_from_slice(&channels.to_le_bytes());
    fmt.extend_from_slice(&sample_rate.to_le_bytes());
    fmt.extend_from_slice(&avg_bytes_per_sec.to_le_bytes());
    fmt.extend_from_slice(&block_align.to_le_bytes());
    fmt.extend_from_slice(&bits_per_sample.to_le_bytes());

    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&36_u32.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&fmt);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&0_u32.to_le_bytes());
    out
}

fn make_flac(sample_rate: u32, total_samples: u64, audio_bytes: usize) -> Vec<u8> {
    let mut info = [0_u8; 34];
    put_bytes(
        &mut info,
        10,
        &[
            u8::try_from((sample_rate >> 12) & 0xFF).unwrap_or(0),
            u8::try_from((sample_rate >> 4) & 0xFF).unwrap_or(0),
            u8::try_from((sample_rate & 0x0F) << 4).unwrap_or(0),
            u8::try_from((total_samples >> 32) & 0x0F).unwrap_or(0),
            u8::try_from((total_samples >> 24) & 0xFF).unwrap_or(0),
            u8::try_from((total_samples >> 16) & 0xFF).unwrap_or(0),
            u8::try_from((total_samples >> 8) & 0xFF).unwrap_or(0),
            u8::try_from(total_samples & 0xFF).unwrap_or(0),
        ],
    );

    let mut out = Vec::with_capacity(42 + audio_bytes);
    out.extend_from_slice(b"fLaC");
    out.extend_from_slice(&[0x80, 0x00, 0x00, 34]);
    out.extend_from_slice(&info);
    out.resize(out.len() + audio_bytes, 0xAA);
    out
}

fn make_ogg_page(serial: u32, granule: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(28 + payload.len());
    out.extend_from_slice(b"OggS");
    out.push(0);
    out.push(0);
    out.extend_from_slice(&granule.to_le_bytes());
    out.extend_from_slice(&serial.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.push(1);
    out.push(u8::try_from(payload.len()).unwrap_or(0));
    out.extend_from_slice(payload);
    out
}

fn make_ogg_vorbis(nominal_bps: i32) -> Vec<u8> {
    let mut id = vec![0_u8; 30];
    put_bytes(&mut id, 0, b"\x01vorbis");
    put_bytes(&mut id, 12, &44_100_u32.to_le_bytes());
    put_bytes(&mut id, 20, &nominal_bps.to_le_bytes());
    make_ogg_page(42, 0, &id)
}

fn make_ogg_opus(total_samples_48k: u64, padding_bytes: usize) -> Vec<u8> {
    let mut head = vec![0_u8; 19];
    put_bytes(&mut head, 0, b"OpusHead");
    put_bytes(&mut head, 8, &[1, 2]);
    put_bytes(&mut head, 10, &312_u16.to_le_bytes());
    let mut out = make_ogg_page(77, 0, &head);
    out.resize(out.len() + padding_bytes, 0);
    out.extend_from_slice(&make_ogg_page(77, total_samples_48k + 312, b"end"));
    out
}

fn mp4_box(fourcc: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let total = u32::try_from(payload.len() + 8).unwrap_or(8);
    let mut out = Vec::with_capacity(payload.len() + 8);
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(&fourcc);
    out.extend_from_slice(payload);
    out
}

fn make_m4a_esds(avg_bps: u32) -> Vec<u8> {
    let mut dec_cfg = vec![0_u8; 13];
    put_bytes(&mut dec_cfg, 0, &[0x40, 0x15]);
    put_bytes(&mut dec_cfg, 5, &avg_bps.to_be_bytes());
    put_bytes(&mut dec_cfg, 9, &avg_bps.to_be_bytes());

    let mut esds = vec![0_u8; 4];
    esds.push(0x03);
    esds.push(u8::try_from(3 + 2 + dec_cfg.len()).unwrap_or(0));
    esds.extend_from_slice(&[0, 1, 0]);
    esds.push(0x04);
    esds.push(u8::try_from(dec_cfg.len()).unwrap_or(0));
    esds.extend_from_slice(&dec_cfg);
    let esds_box = mp4_box(*b"esds", &esds);

    let mut mp4a_payload = vec![0_u8; 28];
    mp4a_payload.extend_from_slice(&esds_box);
    let mp4a_box = mp4_box(*b"mp4a", &mp4a_payload);

    let mut stsd_payload = vec![0_u8; 4];
    stsd_payload.extend_from_slice(&1_u32.to_be_bytes());
    stsd_payload.extend_from_slice(&mp4a_box);
    let stsd = mp4_box(*b"stsd", &stsd_payload);
    let stbl = mp4_box(*b"stbl", &stsd);
    let minf = mp4_box(*b"minf", &stbl);
    let mdia = mp4_box(*b"mdia", &minf);
    let trak = mp4_box(*b"trak", &mdia);
    let moov = mp4_box(*b"moov", &trak);
    let ftyp = mp4_box(*b"ftyp", b"M4A \0\0\0\0M4A isom");
    let mut out = ftyp;
    out.extend_from_slice(&moov);
    out
}

fn make_adts_aac(frame_len: usize) -> Vec<u8> {
    let mut frame = vec![0_u8; frame_len];
    put_bytes(
        &mut frame,
        0,
        &[
            0xFF,
            0xF1,
            (1 << 6) | (4 << 2),
            u8::try_from((frame_len >> 11) & 0x03).unwrap_or(0),
            u8::try_from((frame_len >> 3) & 0xFF).unwrap_or(0),
            u8::try_from((frame_len & 0x07) << 5).unwrap_or(0),
            0xFC,
        ],
    );
    let mut out = frame.clone();
    out.extend_from_slice(&frame);
    out
}

#[derive(Debug)]
struct FallbackAudioProvider {
    bitrate_kbps: u32,
    calls: AtomicU64,
}

impl VideoThumbnailProvider for FallbackAudioProvider {
    fn extract_thumbnail(
        &self,
        _resolved_path: &Path,
        _max_dimension: u32,
    ) -> Option<DecodedVideoThumbnail> {
        None
    }

    fn extract_audio_metadata(&self, _resolved_path: &Path) -> Option<AudioDetails> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Some(AudioDetails {
            bitrate_kbps: Some(self.bitrate_kbps),
        })
    }
}

#[test]
fn inspect_directory_entries_extracts_audio_bitrates_across_common_formats_and_caches()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("formats")?;
    fs::write(dir.0.join("cbr.mp3"), make_cbr_mp3(14, 1044))?;
    fs::write(dir.0.join("vbr.mp3"), make_vbr_mp3_xing(100, 62_694))?;
    fs::write(
        dir.0.join("lossless.flac"),
        make_flac(44_100, 44_100, 100_000),
    )?;
    fs::write(dir.0.join("voice.wav"), make_wav(44_100, 2, 16))?;
    fs::write(dir.0.join("vorbis.ogg"), make_ogg_vorbis(160_000))?;
    fs::write(dir.0.join("talk.opus"), make_ogg_opus(48_000, 12_000))?;
    fs::write(dir.0.join("song.m4a"), make_m4a_esds(192_000))?;
    fs::write(dir.0.join("raw.aac"), make_adts_aac(372))?;
    fs::write(dir.0.join("broken.mp3"), b"not-valid-audio")?;

    let mut runtime = CoreRuntime::open(&dir.0)?;
    let session_id = SessionId::new("audio-test")?;
    let snap = runtime
        .sessions_mut()
        .create_session(session_id.clone(), ClientKind::Android)?;
    let tab_id = snap.active_tab_id;

    let paths: Vec<String> = [
        "cbr.mp3",
        "vbr.mp3",
        "lossless.flac",
        "voice.wav",
        "vorbis.ogg",
        "talk.opus",
        "song.m4a",
        "raw.aac",
        "broken.mp3",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    let CoreEvent::DirectoryEntriesInspected { entries, .. } =
        runtime.execute(CoreCommand::InspectDirectoryEntries {
            session_id: session_id.clone(),
            tab_id: tab_id.clone(),
            paths: paths.clone(),
        })?
    else {
        return Err("expected DirectoryEntriesInspected".into());
    };
    let kbps_of = |name: &str| {
        entries
            .iter()
            .find(|e| e.relative_path == name)
            .and_then(|e| e.audio_details)
            .and_then(|a| a.bitrate_kbps)
    };
    assert_eq!(kbps_of("cbr.mp3"), Some(320));
    assert_eq!(kbps_of("vbr.mp3"), Some(192));
    assert_eq!(kbps_of("lossless.flac"), Some(800));
    assert_eq!(kbps_of("voice.wav"), Some(1411));
    assert_eq!(kbps_of("vorbis.ogg"), Some(160));
    assert_eq!(kbps_of("talk.opus"), Some(97));
    assert_eq!(kbps_of("song.m4a"), Some(192));
    assert_eq!(kbps_of("raw.aac"), Some(128));
    assert_eq!(kbps_of("broken.mp3"), None);

    fs::write(dir.0.join("cbr.mp3"), make_cbr_mp3(9, 417))?;
    let CoreEvent::DirectoryEntriesInspected {
        entries: updated, ..
    } = runtime.execute(CoreCommand::InspectDirectoryEntries {
        session_id,
        tab_id,
        paths: vec!["cbr.mp3".into()],
    })?
    else {
        return Err("expected refreshed DirectoryEntriesInspected".into());
    };
    assert_eq!(
        updated
            .first()
            .and_then(|e| e.audio_details)
            .and_then(|a| a.bitrate_kbps),
        Some(128)
    );
    Ok(())
}

#[test]
fn inspect_directory_entries_uses_platform_audio_fallback_when_headers_omit_bitrate()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("fallback")?;
    fs::write(dir.0.join("opaque.m4a"), b"unreadable-m4a-payload-data")?;

    let provider = Arc::new(FallbackAudioProvider {
        bitrate_kbps: 256,
        calls: AtomicU64::new(0),
    });
    let mut runtime = CoreRuntime::open(&dir.0)?;
    let _ = runtime.set_video_thumbnail_provider(Some(provider.clone()));
    let session_id = SessionId::new("audio-fallback")?;
    let snap = runtime
        .sessions_mut()
        .create_session(session_id.clone(), ClientKind::Android)?;
    let tab_id = snap.active_tab_id;

    for _ in 0..2 {
        let CoreEvent::DirectoryEntriesInspected { entries, .. } =
            runtime.execute(CoreCommand::InspectDirectoryEntries {
                session_id: session_id.clone(),
                tab_id: tab_id.clone(),
                paths: vec!["opaque.m4a".into()],
            })?
        else {
            return Err("expected DirectoryEntriesInspected".into());
        };
        assert_eq!(
            entries
                .first()
                .and_then(|e| e.audio_details)
                .and_then(|a| a.bitrate_kbps),
            Some(256)
        );
    }
    assert_eq!(provider.calls.load(Ordering::Relaxed), 1);
    Ok(())
}
