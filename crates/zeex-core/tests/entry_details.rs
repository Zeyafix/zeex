use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::{
    CoreCommand, CoreEvent, CoreRuntime, DecodedVideoThumbnail, DirectoryChildCounts,
    ImageDimensions, MAX_INSPECT_ENTRIES_BATCH, MountedVolumeSpec, RotationDirection,
    SessionAction, SessionId, TabId, VideoDetails, VideoThumbnailProvider, VolumeId, ZeexError,
};

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zeex-entry-details-{prefix}-{nanos}-{seq}"));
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
        let data = vec![120_u8; row_bytes.saturating_mul(usize::try_from(height)?)];
        writer.write_image_data(&data)?;
    }
    Ok(out)
}

fn make_gif(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"GIF89a");
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&height.to_le_bytes());
    bytes.extend_from_slice(&[0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff]);
    bytes.extend_from_slice(&[0x2C, 0, 0, 0, 0]);
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&height.to_le_bytes());
    bytes.extend_from_slice(&[0x00, 0x02, 0x02, 0x4C, 0x01, 0x00, 0x3B]);
    bytes
}

fn make_svg(width: u32, height: u32) -> Vec<u8> {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\"><rect width=\"{width}\" height=\"{height}\" fill=\"#365b7e\"/></svg>"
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
fn inspect_directory_entries_reports_header_dimensions_and_omits_non_images_and_corrupt_files()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("mixed")?;
    fs::create_dir_all(dir.0.join("Sub"))?;
    fs::write(dir.0.join("photo.png"), make_png(320, 180)?)?;
    fs::write(dir.0.join("anim.gif"), make_gif(48, 32))?;
    fs::write(dir.0.join("vector.svg"), make_svg(640, 480))?;
    fs::write(dir.0.join("broken.png"), b"not a valid png header")?;
    fs::write(dir.0.join("notes.txt"), b"plain text content")?;

    let mut runtime = CoreRuntime::open(&dir.0)?;
    let session = SessionId::new("inspect-test")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    let event = runtime.execute(CoreCommand::InspectDirectoryEntries {
        session_id: session,
        tab_id,
        paths: vec![
            "photo.png".into(),
            "anim.gif".into(),
            "vector.svg".into(),
            "broken.png".into(),
            "notes.txt".into(),
            "Sub".into(),
        ],
    })?;

    let CoreEvent::DirectoryEntriesInspected { entries, .. } = event else {
        return Err("expected DirectoryEntriesInspected".into());
    };
    assert_eq!(entries.len(), 6);
    assert_eq!(
        entries.first().and_then(|e| e.image_dimensions),
        Some(ImageDimensions {
            width: 320,
            height: 180
        })
    );
    assert_eq!(
        entries.get(1).and_then(|e| e.image_dimensions),
        Some(ImageDimensions {
            width: 48,
            height: 32
        })
    );
    assert_eq!(
        entries.get(2).and_then(|e| e.image_dimensions),
        Some(ImageDimensions {
            width: 640,
            height: 480
        })
    );
    assert_eq!(entries.get(3).and_then(|e| e.image_dimensions), None);
    assert_eq!(entries.get(4).and_then(|e| e.image_dimensions), None);
    assert_eq!(entries.get(5).and_then(|e| e.image_dimensions), None);
    assert_eq!(
        entries.get(5).and_then(|e| e.folder_counts),
        Some(DirectoryChildCounts {
            folder_count: 0,
            file_count: 0
        })
    );
    Ok(())
}

fn inspect_folder_counts(
    runtime: &mut CoreRuntime,
    session_id: &SessionId,
    tab_id: &TabId,
    path: &str,
) -> Result<Option<DirectoryChildCounts>, Box<dyn std::error::Error>> {
    let event = runtime.execute(CoreCommand::InspectDirectoryEntries {
        session_id: session_id.clone(),
        tab_id: tab_id.clone(),
        paths: vec![path.to_owned()],
    })?;
    let CoreEvent::DirectoryEntriesInspected { entries, .. } = event else {
        return Err("expected DirectoryEntriesInspected".into());
    };
    Ok(entries.first().and_then(|e| e.folder_counts))
}

#[test]
fn inspect_directory_entries_counts_direct_children_only_and_invalidates_on_mutations()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("folder-counts")?;
    fs::create_dir_all(dir.0.join("Archive/2025/DeepNested"))?;
    fs::create_dir_all(dir.0.join("Archive/2026"))?;
    fs::create_dir_all(dir.0.join("EmptyDir"))?;
    fs::write(dir.0.join("Archive/2025/DeepNested/grandchild.txt"), b"x")?;
    fs::write(dir.0.join("Archive/a.txt"), b"a")?;
    fs::write(dir.0.join("Archive/b.txt"), b"b")?;
    fs::write(dir.0.join("Archive/c.txt"), b"c")?;

    let mut runtime = CoreRuntime::open(&dir.0)?;
    let session = SessionId::new("inspect-folders")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    assert_eq!(
        inspect_folder_counts(&mut runtime, &session, &tab_id, "Archive")?,
        Some(DirectoryChildCounts {
            folder_count: 2,
            file_count: 3
        })
    );
    assert_eq!(
        inspect_folder_counts(&mut runtime, &session, &tab_id, "EmptyDir")?,
        Some(DirectoryChildCounts {
            folder_count: 0,
            file_count: 0
        })
    );

    let _ = runtime.execute(CoreCommand::CreateFile {
        session_id: session.clone(),
        path: "Archive/d.txt".into(),
    })?;
    let _ = runtime.execute(CoreCommand::CreateDirectory {
        session_id: session.clone(),
        path: "EmptyDir/NewSub".into(),
    })?;
    assert_eq!(
        inspect_folder_counts(&mut runtime, &session, &tab_id, "Archive")?,
        Some(DirectoryChildCounts {
            folder_count: 2,
            file_count: 4
        })
    );
    assert_eq!(
        inspect_folder_counts(&mut runtime, &session, &tab_id, "EmptyDir")?,
        Some(DirectoryChildCounts {
            folder_count: 1,
            file_count: 0
        })
    );

    let trashed = runtime.execute(CoreCommand::MoveToTrash {
        session_id: session.clone(),
        paths: vec!["Archive/d.txt".into()],
    })?;
    let CoreEvent::TrashItemsMoved { items, .. } = trashed else {
        return Err("expected TrashItemsMoved".into());
    };
    let trashed_id = items.first().ok_or("missing trashed item")?.id.clone();
    assert_eq!(
        inspect_folder_counts(&mut runtime, &session, &tab_id, "Archive")?,
        Some(DirectoryChildCounts {
            folder_count: 2,
            file_count: 3
        })
    );

    let _ = runtime.execute(CoreCommand::RestoreFromTrash {
        session_id: session.clone(),
        item_ids: vec![trashed_id],
        conflict_resolution: None,
    })?;
    assert_eq!(
        inspect_folder_counts(&mut runtime, &session, &tab_id, "Archive")?,
        Some(DirectoryChildCounts {
            folder_count: 2,
            file_count: 4
        })
    );

    let job = runtime.begin_entry_inspection(session, tab_id, vec!["Archive".into()])?;
    let cancelled = job.run(|| true);
    assert!(matches!(cancelled, Err(ZeexError::StaleDirectory { .. })));
    Ok(())
}

#[test]
fn inspect_directory_entries_invalidates_cached_dimensions_after_rotation_and_overwrite()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("invalidation")?;
    fs::write(dir.0.join("rect.png"), make_png(120, 40)?)?;

    let mut runtime = CoreRuntime::open(&dir.0)?;
    let session = SessionId::new("inspect-rotate")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    let first = runtime.execute(CoreCommand::InspectDirectoryEntries {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        paths: vec!["rect.png".into()],
    })?;
    let CoreEvent::DirectoryEntriesInspected { entries, .. } = first else {
        return Err("expected DirectoryEntriesInspected".into());
    };
    assert_eq!(
        entries.first().and_then(|e| e.image_dimensions),
        Some(ImageDimensions {
            width: 120,
            height: 40
        })
    );

    let _ = runtime.execute(CoreCommand::RotateImage {
        session_id: session.clone(),
        path: "rect.png".into(),
        direction: RotationDirection::Right90,
    })?;

    let after_rotate = runtime.execute(CoreCommand::InspectDirectoryEntries {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        paths: vec!["rect.png".into()],
    })?;
    let CoreEvent::DirectoryEntriesInspected { entries, .. } = after_rotate else {
        return Err("expected DirectoryEntriesInspected".into());
    };
    assert_eq!(
        entries.first().and_then(|e| e.image_dimensions),
        Some(ImageDimensions {
            width: 40,
            height: 120
        })
    );

    fs::write(dir.0.join("rect.png"), make_png(64, 96)?)?;
    let after_overwrite = runtime.execute(CoreCommand::InspectDirectoryEntries {
        session_id: session,
        tab_id,
        paths: vec!["rect.png".into()],
    })?;
    let CoreEvent::DirectoryEntriesInspected { entries, .. } = after_overwrite else {
        return Err("expected DirectoryEntriesInspected".into());
    };
    assert_eq!(
        entries.first().and_then(|e| e.image_dimensions),
        Some(ImageDimensions {
            width: 64,
            height: 96
        })
    );
    Ok(())
}

#[test]
fn inspect_directory_entries_enforces_batch_limit_traversal_and_volume_isolation()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("limits")?;
    let primary = dir.0.join("primary");
    let sd = dir.0.join("sd");
    fs::create_dir_all(&primary)?;
    fs::create_dir_all(&sd)?;
    fs::write(primary.join("a.png"), make_png(16, 16)?)?;
    fs::write(sd.join("b.png"), make_png(80, 50)?)?;

    let mut runtime = CoreRuntime::open_volumes(vec![
        MountedVolumeSpec::primary(&primary),
        MountedVolumeSpec {
            volume_id: VolumeId::new("sd")?,
            label: "SD Card".into(),
            root_path: sd,
            is_primary: false,
            removable: true,
            capacity: None,
        },
    ])?;
    let session = SessionId::new("inspect-limits")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    let too_many: Vec<String> = (0..=MAX_INSPECT_ENTRIES_BATCH)
        .map(|i| format!("f-{i}.png"))
        .collect();
    let limit_err = runtime.execute(CoreCommand::InspectDirectoryEntries {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        paths: too_many,
    });
    assert!(matches!(
        limit_err,
        Err(ZeexError::ResourceLimitExceeded { .. })
    ));

    let traversal_err = runtime.execute(CoreCommand::InspectDirectoryEntries {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        paths: vec!["../secret.png".into()],
    });
    assert!(matches!(traversal_err, Err(ZeexError::InvalidPath { .. })));

    let _ = runtime.execute(CoreCommand::Session {
        session_id: session.clone(),
        action: SessionAction::SwitchVolume {
            volume_id: VolumeId::new("sd")?,
        },
    })?;
    let sd_event = runtime.execute(CoreCommand::InspectDirectoryEntries {
        session_id: session,
        tab_id,
        paths: vec!["b.png".into()],
    })?;
    let CoreEvent::DirectoryEntriesInspected { entries, .. } = sd_event else {
        return Err("expected DirectoryEntriesInspected".into());
    };
    assert_eq!(
        entries.first().and_then(|e| e.image_dimensions),
        Some(ImageDimensions {
            width: 80,
            height: 50
        })
    );
    Ok(())
}

#[test]
fn inspect_directory_entries_reads_dimensions_for_misnamed_jpg_files()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("misnamed-jpg")?;
    let fixture_webp = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .ok_or("missing workspace root")?
        .join("tests/fixtures/images/valid.webp");
    fs::write(dir.0.join("webp_as.jpg"), fs::read(fixture_webp)?)?;
    fs::write(dir.0.join("png_as.jpg"), make_png(200, 110)?)?;
    fs::write(dir.0.join("html_as.jpg"), b"<html>not an image</html>")?;

    let mut runtime = CoreRuntime::open(&dir.0)?;
    let session = SessionId::new("inspect-misnamed")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    let event = runtime.execute(CoreCommand::InspectDirectoryEntries {
        session_id: session,
        tab_id,
        paths: vec![
            "webp_as.jpg".into(),
            "png_as.jpg".into(),
            "html_as.jpg".into(),
        ],
    })?;
    let CoreEvent::DirectoryEntriesInspected { entries, .. } = event else {
        return Err("expected DirectoryEntriesInspected".into());
    };
    assert_eq!(
        entries.first().and_then(|e| e.image_dimensions),
        Some(ImageDimensions {
            width: 32,
            height: 16
        })
    );
    assert_eq!(
        entries.get(1).and_then(|e| e.image_dimensions),
        Some(ImageDimensions {
            width: 200,
            height: 110
        })
    );
    assert_eq!(entries.get(2).and_then(|e| e.image_dimensions), None);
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

fn make_synthetic_mp4(width: u32, height: u32, duration_secs: u32, rotation_deg: u16) -> Vec<u8> {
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
    let matrix: [i32; 9] = match rotation_deg {
        90 => [0, 0x0001_0000, 0, -0x0001_0000, 0, 0, 0, 0, 0x4000_0000],
        270 => [0, -0x0001_0000, 0, 0x0001_0000, 0, 0, 0, 0, 0x4000_0000],
        180 => [-0x0001_0000, 0, 0, 0, -0x0001_0000, 0, 0, 0, 0x4000_0000],
        _ => [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000],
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
    let mdat = mp4_box(*b"mdat", &[0_u8; 16]);

    let mut out = Vec::new();
    out.extend_from_slice(&ftyp);
    out.extend_from_slice(&mdat);
    out.extend_from_slice(&moov);
    out
}

fn ebml_vint_size(len: usize) -> Vec<u8> {
    if len < 0x7E {
        vec![0x80 | u8::try_from(len).unwrap_or(0)]
    } else {
        let v = u16::try_from(len).unwrap_or(0) | 0x4000;
        v.to_be_bytes().to_vec()
    }
}

fn ebml_elem(id: &[u8], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(id);
    out.extend_from_slice(&ebml_vint_size(body.len()));
    out.extend_from_slice(body);
    out
}

fn make_synthetic_mkv(width: u16, height: u16, duration_ms: f64) -> Vec<u8> {
    let ebml_header = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &ebml_elem(&[0x42, 0x86], &[1]));
    let ts_scale = ebml_elem(&[0x2A, 0xD7, 0xB1], &1_000_000_u32.to_be_bytes());
    let dur = ebml_elem(&[0x44, 0x89], &duration_ms.to_be_bytes());
    let mut info_body = Vec::new();
    info_body.extend_from_slice(&ts_scale);
    info_body.extend_from_slice(&dur);
    let info = ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &info_body);

    let mut video_body = Vec::new();
    video_body.extend_from_slice(&ebml_elem(&[0xB0], &width.to_be_bytes()));
    video_body.extend_from_slice(&ebml_elem(&[0xBA], &height.to_be_bytes()));
    let video = ebml_elem(&[0xE0], &video_body);
    let mut track_entry_body = Vec::new();
    track_entry_body.extend_from_slice(&ebml_elem(&[0x83], &[1]));
    track_entry_body.extend_from_slice(&video);
    let track_entry = ebml_elem(&[0xAE], &track_entry_body);
    let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &track_entry);

    let mut seg_body = Vec::new();
    seg_body.extend_from_slice(&info);
    seg_body.extend_from_slice(&tracks);
    let segment = ebml_elem(&[0x18, 0x53, 0x80, 0x67], &seg_body);

    let mut out = Vec::new();
    out.extend_from_slice(&ebml_header);
    out.extend_from_slice(&segment);
    out
}

fn make_synthetic_avi(width: u32, height: u32, total_frames: u32, usec_per_frame: u32) -> Vec<u8> {
    let mut avih = vec![0_u8; 56];
    put_bytes(&mut avih, 0, &usec_per_frame.to_le_bytes());
    put_bytes(&mut avih, 16, &total_frames.to_le_bytes());
    put_bytes(&mut avih, 32, &width.to_le_bytes());
    put_bytes(&mut avih, 36, &height.to_le_bytes());

    let mut hdrl_data = Vec::new();
    hdrl_data.extend_from_slice(b"hdrl");
    hdrl_data.extend_from_slice(b"avih");
    hdrl_data.extend_from_slice(&u32::try_from(avih.len()).unwrap_or(0).to_le_bytes());
    hdrl_data.extend_from_slice(&avih);

    let mut riff_body = Vec::new();
    riff_body.extend_from_slice(b"AVI ");
    riff_body.extend_from_slice(b"LIST");
    riff_body.extend_from_slice(&u32::try_from(hdrl_data.len()).unwrap_or(0).to_le_bytes());
    riff_body.extend_from_slice(&hdrl_data);

    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&u32::try_from(riff_body.len()).unwrap_or(0).to_le_bytes());
    out.extend_from_slice(&riff_body);
    out
}

#[derive(Debug)]
struct FallbackVideoProvider {
    details: VideoDetails,
    calls: AtomicU64,
}

impl VideoThumbnailProvider for FallbackVideoProvider {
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
fn inspect_directory_entries_extracts_oriented_isobmff_video_metadata_and_refreshes_cache()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("video-isobmff")?;
    fs::write(
        dir.0.join("landscape.mp4"),
        make_synthetic_mp4(1920, 1080, 85, 0),
    )?;
    fs::write(
        dir.0.join("portrait90.mp4"),
        make_synthetic_mp4(1920, 1080, 42, 90),
    )?;
    fs::write(
        dir.0.join("portrait270.mov"),
        make_synthetic_mp4(1280, 720, 120, 270),
    )?;

    let mut runtime = CoreRuntime::open(&dir.0)?;
    let session = SessionId::new("inspect-isobmff")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    let event = runtime.execute(CoreCommand::InspectDirectoryEntries {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        paths: vec![
            "landscape.mp4".into(),
            "portrait90.mp4".into(),
            "portrait270.mov".into(),
        ],
    })?;
    let CoreEvent::DirectoryEntriesInspected { entries, .. } = event else {
        return Err("expected DirectoryEntriesInspected".into());
    };
    assert_eq!(
        entries.first().and_then(|e| e.video_details),
        Some(VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 1920,
                height: 1080
            }),
            duration_ms: Some(85_000),
        })
    );
    assert_eq!(
        entries.get(1).and_then(|e| e.video_details),
        Some(VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 1080,
                height: 1920
            }),
            duration_ms: Some(42_000),
        })
    );
    assert_eq!(
        entries.get(2).and_then(|e| e.video_details),
        Some(VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 720,
                height: 1280
            }),
            duration_ms: Some(120_000),
        })
    );

    fs::write(
        dir.0.join("landscape.mp4"),
        make_synthetic_mp4(3840, 2160, 15, 0),
    )?;
    let refreshed = runtime.execute(CoreCommand::InspectDirectoryEntries {
        session_id: session,
        tab_id,
        paths: vec!["landscape.mp4".into()],
    })?;
    let CoreEvent::DirectoryEntriesInspected { entries, .. } = refreshed else {
        return Err("expected DirectoryEntriesInspected".into());
    };
    assert_eq!(
        entries.first().and_then(|e| e.video_details),
        Some(VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 3840,
                height: 2160
            }),
            duration_ms: Some(15_000),
        })
    );
    Ok(())
}

#[test]
fn inspect_directory_entries_extracts_ebml_avi_and_omits_corrupt_video_metadata()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("video-containers")?;
    fs::write(
        dir.0.join("movie.mkv"),
        make_synthetic_mkv(1280, 720, 3_725_000.0),
    )?;
    fs::write(
        dir.0.join("clip.webm"),
        make_synthetic_mkv(854, 480, 9_000.0),
    )?;
    fs::write(
        dir.0.join("legacy.avi"),
        make_synthetic_avi(640, 480, 300, 40_000),
    )?;
    fs::write(dir.0.join("broken.mp4"), b"not-a-valid-video-container")?;

    let mut runtime = CoreRuntime::open(&dir.0)?;
    let session = SessionId::new("inspect-containers")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    let event = runtime.execute(CoreCommand::InspectDirectoryEntries {
        session_id: session,
        tab_id,
        paths: vec![
            "movie.mkv".into(),
            "clip.webm".into(),
            "legacy.avi".into(),
            "broken.mp4".into(),
        ],
    })?;
    let CoreEvent::DirectoryEntriesInspected { entries, .. } = event else {
        return Err("expected DirectoryEntriesInspected".into());
    };
    assert_eq!(
        entries.first().and_then(|e| e.video_details),
        Some(VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 1280,
                height: 720
            }),
            duration_ms: Some(3_725_000),
        })
    );
    assert_eq!(
        entries.get(1).and_then(|e| e.video_details),
        Some(VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 854,
                height: 480
            }),
            duration_ms: Some(9_000),
        })
    );
    assert_eq!(
        entries.get(2).and_then(|e| e.video_details),
        Some(VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 640,
                height: 480
            }),
            duration_ms: Some(12_000),
        })
    );
    assert_eq!(entries.get(3).and_then(|e| e.video_details), None);
    Ok(())
}

#[test]
fn inspect_directory_entries_uses_platform_fallback_provider_only_when_header_missing_and_caches()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("video-fallback")?;
    fs::write(
        dir.0.join("native.mp4"),
        make_synthetic_mp4(1920, 1080, 30, 0),
    )?;
    fs::write(dir.0.join("exotic.3gp"), b"opaque-container-payload")?;

    let provider = Arc::new(FallbackVideoProvider {
        details: VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 720,
                height: 1280,
            }),
            duration_ms: Some(61_000),
        },
        calls: AtomicU64::new(0),
    });
    let mut runtime = CoreRuntime::open(&dir.0)?;
    runtime.set_video_thumbnail_provider(Some(provider.clone()))?;
    let session = SessionId::new("inspect-fallback")?;
    let tab_id = active_tab(&mut runtime, &session)?;

    let first = runtime.execute(CoreCommand::InspectDirectoryEntries {
        session_id: session.clone(),
        tab_id: tab_id.clone(),
        paths: vec!["native.mp4".into(), "exotic.3gp".into()],
    })?;
    let CoreEvent::DirectoryEntriesInspected { entries, .. } = first else {
        return Err("expected DirectoryEntriesInspected".into());
    };
    assert_eq!(
        entries.first().and_then(|e| e.video_details),
        Some(VideoDetails {
            dimensions: Some(ImageDimensions {
                width: 1920,
                height: 1080
            }),
            duration_ms: Some(30_000),
        })
    );
    assert_eq!(
        entries.get(1).and_then(|e| e.video_details),
        Some(provider.details)
    );
    assert_eq!(provider.calls.load(Ordering::Relaxed), 1);

    let _ = runtime.execute(CoreCommand::InspectDirectoryEntries {
        session_id: session,
        tab_id,
        paths: vec!["native.mp4".into(), "exotic.3gp".into()],
    })?;
    assert_eq!(provider.calls.load(Ordering::Relaxed), 1);
    Ok(())
}
