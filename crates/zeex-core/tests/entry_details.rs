use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::{
    CoreCommand, CoreEvent, CoreRuntime, ImageDimensions, MAX_INSPECT_ENTRIES_BATCH,
    MountedVolumeSpec, RotationDirection, SessionAction, SessionId, TabId, VolumeId, ZeexError,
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
