use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zeex-cli-inspect-{prefix}-{nanos}-{seq}"));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn minimal_svg(width: u32, height: u32) -> Vec<u8> {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\"/>"
    )
    .into_bytes()
}

#[test]
fn cli_inspect_entries_reports_image_dimensions_and_folder_counts_and_omits_text_files()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("local")?;
    fs::create_dir_all(dir.0.join("Archive/Sub"))?;
    fs::create_dir_all(dir.0.join("EmptyDir"))?;
    fs::write(dir.0.join("Archive/a.txt"), b"a")?;
    fs::write(dir.0.join("Archive/b.txt"), b"b")?;
    fs::write(dir.0.join("diagram.svg"), minimal_svg(320, 240))?;
    fs::write(dir.0.join("notes.txt"), b"hello world")?;

    let output = Command::new(env!("CARGO_BIN_EXE_zeex-cli"))
        .args([
            "--json",
            "inspect-entries",
            "--root",
            &dir.0.to_string_lossy(),
            "--path",
            "diagram.svg",
            "--path",
            "notes.txt",
            "--path",
            "Archive",
            "--path",
            "EmptyDir",
        ])
        .output()?;
    assert!(
        output.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        parsed.pointer("/data/type"),
        Some(&Value::String("directory_entries_inspected".into()))
    );
    let entries = parsed
        .pointer("/data/entries")
        .and_then(Value::as_array)
        .ok_or("missing entries array")?;
    assert_eq!(entries.len(), 4);
    assert_eq!(
        entries
            .first()
            .and_then(|e| e.pointer("/imageDimensions/width")),
        Some(&Value::from(320))
    );
    assert_eq!(
        entries
            .first()
            .and_then(|e| e.pointer("/imageDimensions/height")),
        Some(&Value::from(240))
    );
    assert_eq!(entries.get(1).and_then(|e| e.get("imageDimensions")), None);
    assert_eq!(
        entries
            .get(2)
            .and_then(|e| e.pointer("/folderCounts/folderCount")),
        Some(&Value::from(1))
    );
    assert_eq!(
        entries
            .get(2)
            .and_then(|e| e.pointer("/folderCounts/fileCount")),
        Some(&Value::from(2))
    );
    assert_eq!(
        entries
            .get(3)
            .and_then(|e| e.pointer("/folderCounts/folderCount")),
        Some(&Value::from(0))
    );
    assert_eq!(
        entries
            .get(3)
            .and_then(|e| e.pointer("/folderCounts/fileCount")),
        Some(&Value::from(0))
    );
    Ok(())
}

#[test]
fn cli_entry_thumbnail_reports_bounded_image_thumbnail() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("thumb")?;
    fs::write(dir.0.join("diagram.svg"), minimal_svg(320, 240))?;

    let thumb_output = Command::new(env!("CARGO_BIN_EXE_zeex-cli"))
        .args([
            "--json",
            "entry-thumbnail",
            "--root",
            &dir.0.to_string_lossy(),
            "--path",
            "diagram.svg",
            "--max-size",
            "64",
        ])
        .output()?;
    assert!(
        thumb_output.status.success(),
        "cli thumbnail failed: {}",
        String::from_utf8_lossy(&thumb_output.stderr)
    );
    let thumb_json: Value = serde_json::from_slice(&thumb_output.stdout)?;
    assert_eq!(
        thumb_json.pointer("/data/type"),
        Some(&Value::String("entry_thumbnail_loaded".into()))
    );
    assert_eq!(
        thumb_json.pointer("/data/thumbnail/width"),
        Some(&Value::from(64))
    );
    assert_eq!(
        thumb_json.pointer("/data/thumbnail/height"),
        Some(&Value::from(48))
    );
    assert_eq!(
        thumb_json.pointer("/data/thumbnail/mediaKind"),
        Some(&Value::String("image".into()))
    );
    Ok(())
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

fn make_rotated_mp4(width: u32, height: u32, duration_secs: u32, rotation_deg: u16) -> Vec<u8> {
    let ftyp = mp4_box(*b"ftyp", b"isom\0\0\x02\0isomiso2mp41");
    let mut mvhd_payload = vec![0_u8; 100];
    put_bytes(&mut mvhd_payload, 12, &1000_u32.to_be_bytes());
    put_bytes(
        &mut mvhd_payload,
        16,
        &(duration_secs.saturating_mul(1000)).to_be_bytes(),
    );
    let mvhd = mp4_box(*b"mvhd", &mvhd_payload);

    let mut tkhd_payload = vec![0_u8; 84];
    let matrix: [i32; 9] = if rotation_deg == 90 {
        [0, 0x0001_0000, 0, -0x0001_0000, 0, 0, 0, 0, 0x4000_0000]
    } else {
        [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000]
    };
    for (idx, val) in matrix.iter().enumerate() {
        put_bytes(&mut tkhd_payload, 40 + idx * 4, &val.to_be_bytes());
    }
    put_bytes(&mut tkhd_payload, 76, &(width << 16).to_be_bytes());
    put_bytes(&mut tkhd_payload, 80, &(height << 16).to_be_bytes());
    let tkhd = mp4_box(*b"tkhd", &tkhd_payload);

    let mut hdlr_payload = vec![0_u8; 25];
    put_bytes(&mut hdlr_payload, 8, b"vide");
    let hdlr = mp4_box(*b"hdlr", &hdlr_payload);
    let mdia = mp4_box(*b"mdia", &hdlr);

    let mut trak_body = Vec::new();
    trak_body.extend_from_slice(&tkhd);
    trak_body.extend_from_slice(&mdia);
    let trak = mp4_box(*b"trak", &trak_body);

    let mut moov_body = Vec::new();
    moov_body.extend_from_slice(&mvhd);
    moov_body.extend_from_slice(&trak);
    let moov = mp4_box(*b"moov", &moov_body);

    let mut out = Vec::new();
    out.extend_from_slice(&ftyp);
    out.extend_from_slice(&moov);
    out
}

#[test]
fn cli_inspect_entries_reports_oriented_video_resolution_and_duration_and_omits_corrupt()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("video")?;
    fs::write(
        dir.0.join("portrait.mp4"),
        make_rotated_mp4(1920, 1080, 42, 90),
    )?;
    fs::write(dir.0.join("broken.mp4"), b"corrupt-mp4-bytes")?;

    let output = Command::new(env!("CARGO_BIN_EXE_zeex-cli"))
        .args([
            "--json",
            "inspect-entries",
            "--root",
            &dir.0.to_string_lossy(),
            "--path",
            "portrait.mp4",
            "--path",
            "broken.mp4",
        ])
        .output()?;
    assert!(
        output.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: Value = serde_json::from_slice(&output.stdout)?;
    let entries = parsed
        .pointer("/data/entries")
        .and_then(Value::as_array)
        .ok_or("missing entries array")?;
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries
            .first()
            .and_then(|e| e.pointer("/videoDetails/dimensions/width")),
        Some(&Value::from(1080))
    );
    assert_eq!(
        entries
            .first()
            .and_then(|e| e.pointer("/videoDetails/dimensions/height")),
        Some(&Value::from(1920))
    );
    assert_eq!(
        entries
            .first()
            .and_then(|e| e.pointer("/videoDetails/durationMs")),
        Some(&Value::from(42_000))
    );
    assert_eq!(entries.get(1).and_then(|e| e.get("videoDetails")), None);
    Ok(())
}

fn make_cbr_mp3_320() -> Vec<u8> {
    let mut out = Vec::with_capacity(2100);
    let hdr = [0xFF, 0xFB, 0xE0, 0x00];
    for _ in 0..2 {
        out.extend_from_slice(&hdr);
        out.resize(out.len() + 1040, 0);
    }
    out
}

#[test]
fn cli_inspect_entries_reports_audio_bitrate_kbps_and_omits_corrupt()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("audio")?;
    fs::write(dir.0.join("track.mp3"), make_cbr_mp3_320())?;
    fs::write(dir.0.join("broken.mp3"), b"not-valid-mp3")?;

    let output = Command::new(env!("CARGO_BIN_EXE_zeex-cli"))
        .args([
            "--json",
            "inspect-entries",
            "--root",
            &dir.0.to_string_lossy(),
            "--path",
            "track.mp3",
            "--path",
            "broken.mp3",
        ])
        .output()?;
    assert!(
        output.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: Value = serde_json::from_slice(&output.stdout)?;
    let entries = parsed
        .pointer("/data/entries")
        .and_then(Value::as_array)
        .ok_or("missing entries array")?;
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries
            .first()
            .and_then(|e| e.pointer("/audioDetails/bitrateKbps")),
        Some(&Value::from(320))
    );
    assert_eq!(entries.get(1).and_then(|e| e.get("audioDetails")), None);
    Ok(())
}
