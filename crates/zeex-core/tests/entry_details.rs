use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::{
    CoreCommand, CoreEvent, CoreRuntime, DirectoryChildCounts, ImageDimensions,
    MAX_INSPECT_ENTRIES_BATCH, MountedVolumeSpec, RotationDirection, SessionAction, SessionId,
    TabId, VolumeId, ZeexError,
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
