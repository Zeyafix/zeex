use std::fs;
use std::path::PathBuf;

use zeex_core::{
    CoreCommand, CoreEvent, CoreRuntime, ImageNavigationDirection, SessionAction, SessionId,
    TabActiveView,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!(
            "zeex-img-nav-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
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

fn step(
    runtime: &mut CoreRuntime,
    session: &SessionId,
    current_path: &str,
    direction: ImageNavigationDirection,
) -> Result<(Option<String>, zeex_core::ImageSiblings), Box<dyn std::error::Error>> {
    let CoreEvent::ImageSiblingStepped {
        target_path,
        siblings,
        ..
    } = runtime.execute(CoreCommand::StepImageSibling {
        session_id: session.clone(),
        current_path: current_path.into(),
        direction,
    })?
    else {
        return Err("expected ImageSiblingStepped".into());
    };
    Ok((target_path, siblings))
}

#[test]
fn image_siblings_follow_directory_order_and_step_reversibly_across_boundaries()
-> Result<(), Box<dyn std::error::Error>> {
    let root = TempDir::new("order")?;
    let photos = root.0.join("photos");
    fs::create_dir_all(photos.join("sub.png"))?;
    fs::write(photos.join("01-notes.txt"), b"not an image")?;
    fs::write(photos.join("alpha.png"), b"png")?;
    fs::write(photos.join("Beta.jpg"), b"jpg")?;
    fs::write(photos.join("gamma.webp"), b"webp")?;
    fs::write(photos.join("video.mp4"), b"mp4")?;

    let mut runtime = CoreRuntime::open_persisted(&root.0)?;
    let session = SessionId::new("img-nav-order")?;
    let _ = runtime.execute(CoreCommand::Session {
        session_id: session.clone(),
        action: SessionAction::NavigateTo {
            path: "photos".into(),
        },
    })?;

    let CoreEvent::ImageSiblingsResolved { siblings, .. } =
        runtime.execute(CoreCommand::ResolveImageSiblings {
            session_id: session.clone(),
            path: "photos/alpha.png".into(),
        })?
    else {
        return Err("expected ImageSiblingsResolved".into());
    };
    assert_eq!(siblings.position, 1);
    assert_eq!(siblings.total, 3);
    assert_eq!(siblings.previous_path, None);
    assert_eq!(siblings.next_path.as_deref(), Some("photos/Beta.jpg"));

    let (boundary_prev, still_first) = step(
        &mut runtime,
        &session,
        "photos/alpha.png",
        ImageNavigationDirection::Previous,
    )?;
    assert_eq!(boundary_prev, None);
    assert_eq!(still_first.position, 1);

    let (stepped_second, second) = step(
        &mut runtime,
        &session,
        "photos/alpha.png",
        ImageNavigationDirection::Next,
    )?;
    assert_eq!(stepped_second.as_deref(), Some("photos/Beta.jpg"));
    assert_eq!(second.position, 2);
    assert_eq!(second.previous_path.as_deref(), Some("photos/alpha.png"));
    assert_eq!(second.next_path.as_deref(), Some("photos/gamma.webp"));

    let snapshot = runtime.sessions().session_snapshot(&session)?;
    assert_eq!(
        snapshot.active_tab().map(|t| &t.active_view),
        Some(&TabActiveView::ImageViewer {
            path: "photos/Beta.jpg".into(),
        })
    );

    let (stepped_third, third) = step(
        &mut runtime,
        &session,
        "photos/Beta.jpg",
        ImageNavigationDirection::Next,
    )?;
    assert_eq!(stepped_third.as_deref(), Some("photos/gamma.webp"));
    assert_eq!(third.position, 3);
    assert_eq!(third.next_path, None);

    let (boundary_next, _) = step(
        &mut runtime,
        &session,
        "photos/gamma.webp",
        ImageNavigationDirection::Next,
    )?;
    assert_eq!(boundary_next, None);

    let (back_to_second, _) = step(
        &mut runtime,
        &session,
        "photos/gamma.webp",
        ImageNavigationDirection::Previous,
    )?;
    assert_eq!(back_to_second.as_deref(), Some("photos/Beta.jpg"));

    let (back_to_first, _) = step(
        &mut runtime,
        &session,
        "photos/Beta.jpg",
        ImageNavigationDirection::Previous,
    )?;
    assert_eq!(back_to_first.as_deref(), Some("photos/alpha.png"));
    Ok(())
}

#[test]
fn image_stepping_recovers_when_sibling_or_current_image_is_deleted_concurrently()
-> Result<(), Box<dyn std::error::Error>> {
    let root = TempDir::new("deleted")?;
    fs::write(root.0.join("a.png"), b"a")?;
    fs::write(root.0.join("b.png"), b"b")?;
    fs::write(root.0.join("c.png"), b"c")?;

    let mut runtime = CoreRuntime::open_persisted(&root.0)?;
    let session = SessionId::new("img-nav-del")?;
    let _ = runtime.execute(CoreCommand::Session {
        session_id: session.clone(),
        action: SessionAction::GetSnapshot,
    })?;

    fs::remove_file(root.0.join("b.png"))?;

    let CoreEvent::ImageSiblingStepped {
        target_path: skipped_to_c,
        siblings,
        ..
    } = runtime.execute(CoreCommand::StepImageSibling {
        session_id: session.clone(),
        current_path: "a.png".into(),
        direction: ImageNavigationDirection::Next,
    })?
    else {
        return Err("expected ImageSiblingStepped".into());
    };
    assert_eq!(skipped_to_c.as_deref(), Some("c.png"));
    assert_eq!(siblings.position, 2);
    assert_eq!(siblings.total, 2);

    let CoreEvent::ImageSiblingStepped {
        target_path: recovered_next,
        ..
    } = runtime.execute(CoreCommand::StepImageSibling {
        session_id: session.clone(),
        current_path: "b.png".into(),
        direction: ImageNavigationDirection::Next,
    })?
    else {
        return Err("expected ImageSiblingStepped".into());
    };
    assert_eq!(recovered_next.as_deref(), Some("c.png"));

    let CoreEvent::ImageSiblingStepped {
        target_path: recovered_prev,
        ..
    } = runtime.execute(CoreCommand::StepImageSibling {
        session_id: session,
        current_path: "b.png".into(),
        direction: ImageNavigationDirection::Previous,
    })?
    else {
        return Err("expected ImageSiblingStepped".into());
    };
    assert_eq!(recovered_prev.as_deref(), Some("a.png"));
    Ok(())
}

fn make_tiny_png(rgb: [u8; 3]) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xffff_ffff_u32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        !crc
    }
    fn adler32(bytes: &[u8]) -> u32 {
        const MOD: u32 = 65_521;
        let mut s1 = 1_u32;
        let mut s2 = 0_u32;
        for &byte in bytes {
            s1 = (s1 + u32::from(byte)) % MOD;
            s2 = (s2 + s1) % MOD;
        }
        (s2 << 16) | s1
    }
    fn chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
        out.extend_from_slice(&u32::try_from(data.len()).unwrap_or(0).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(&kind);
        out.extend_from_slice(data);
        let crc = crc32(out.get(start..).unwrap_or(&[]));
        out.extend_from_slice(&crc.to_be_bytes());
    }
    let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&8_u32.to_be_bytes());
    ihdr.extend_from_slice(&6_u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, *b"IHDR", &ihdr);
    let mut row = Vec::with_capacity(25);
    row.push(0);
    for _ in 0..8 {
        row.extend_from_slice(&rgb);
    }
    let mut raw = Vec::with_capacity(row.len() * 6);
    for _ in 0..6 {
        raw.extend_from_slice(&row);
    }
    let raw_len = u16::try_from(raw.len()).unwrap_or(0);
    let mut zlib = Vec::with_capacity(raw.len() + 11);
    zlib.extend_from_slice(&[0x78, 0x01, 0x01]);
    zlib.extend_from_slice(&raw_len.to_le_bytes());
    zlib.extend_from_slice(&(!raw_len).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    chunk(&mut out, *b"IDAT", &zlib);
    chunk(&mut out, *b"IEND", &[]);
    out
}

#[test]
fn multi_step_siblings_prefetch_cancellation_budget_and_rotation_invalidation()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("prefetch-core")?;
    fs::write(dir.0.join("01.png"), make_tiny_png([200, 10, 10]))?;
    fs::write(dir.0.join("02.png"), make_tiny_png([10, 200, 10]))?;
    fs::write(dir.0.join("03.png"), make_tiny_png([10, 10, 200]))?;
    fs::write(dir.0.join("04.png"), make_tiny_png([200, 200, 10]))?;

    let root = zeex_core::StorageRoot::new(&dir.0)?;
    let (jumped, sibs) =
        zeex_core::step_image_siblings_by(&root, "01.png", ImageNavigationDirection::Next, 3)?;
    assert_eq!(jumped.as_deref(), Some("04.png"));
    assert_eq!(sibs.position, 4);
    assert_eq!(sibs.total, 4);
    assert_eq!(sibs.previous_path.as_deref(), Some("03.png"));
    assert_eq!(sibs.next_path, None);

    let (clamped, clamped_sibs) =
        zeex_core::step_image_siblings_by(&root, "02.png", ImageNavigationDirection::Next, 10)?;
    assert_eq!(clamped.as_deref(), Some("04.png"));
    assert_eq!(clamped_sibs.position, 4);

    let engine = zeex_core::ImageEngine::with_cache_budget(512);
    let vol = zeex_core::VolumeId::primary();
    let req = zeex_core::PreviewRequest::new(64, 64);

    assert!(!engine.prefetch_preview_for_volume(&vol, &root, "02.png", req, || true)?);
    assert_eq!(engine.cache_stats()?.entries, 0);

    assert!(engine.prefetch_preview_for_volume(&vol, &root, "02.png", req, || false)?);
    assert_eq!(engine.cache_stats()?.entries, 1);
    assert!(!engine.prefetch_preview_for_volume(&vol, &root, "02.png", req, || false)?);

    let (_, preview_opt) =
        engine.inspect_and_decode_static_preview_for_volume(&vol, &root, "02.png", req)?;
    let (preview, cache_hit) = preview_opt.ok_or("expected static preview")?;
    assert!(cache_hit);
    assert_eq!(preview.width, 8);
    assert_eq!(preview.height, 6);

    let _ = engine.rotate_image_for_volume(
        &vol,
        &root,
        "02.png",
        zeex_core::RotationDirection::Right90,
    )?;
    let (_, after_rot_opt) =
        engine.inspect_and_decode_static_preview_for_volume(&vol, &root, "02.png", req)?;
    let (after_rot, after_rot_hit) = after_rot_opt.ok_or("expected rotated preview")?;
    assert!(!after_rot_hit);
    assert_eq!(after_rot.width, 6);
    assert_eq!(after_rot.height, 8);

    let tiny_budget = zeex_core::ImageEngine::with_cache_budget(256);
    assert!(!tiny_budget.prefetch_preview_for_volume(&vol, &root, "03.png", req, || false)?);
    assert_eq!(tiny_budget.cache_stats()?.entries, 0);
    Ok(())
}
