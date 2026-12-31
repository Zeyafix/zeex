use std::fs;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use zeex_core::{ImageNavigationDirection, MountedVolumeSpec, RotationDirection};

use crate::phone::Phone;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn create(label: &str) -> TestResult<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "zeex-android-media-{label}-{}-{stamp}",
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

fn push_png_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).unwrap_or(0);
    out.extend_from_slice(&len.to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let checksum = crc32(out.get(crc_start..).unwrap_or(&[]));
    out.extend_from_slice(&checksum.to_be_bytes());
}

fn make_solid_png(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_png_chunk(&mut out, *b"IHDR", &ihdr);

    let mut row = Vec::with_capacity(usize::try_from(width).unwrap_or(0) * 3 + 1);
    row.push(0);
    for _ in 0..width {
        row.extend_from_slice(&rgb);
    }
    let mut raw = Vec::with_capacity(row.len() * usize::try_from(height).unwrap_or(0));
    for _ in 0..height {
        raw.extend_from_slice(&row);
    }
    let raw_len = u16::try_from(raw.len()).unwrap_or(0);
    let mut zlib = Vec::with_capacity(raw.len() + 11);
    zlib.extend_from_slice(&[0x78, 0x01, 0x01]);
    zlib.extend_from_slice(&raw_len.to_le_bytes());
    zlib.extend_from_slice(&(!raw_len).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    push_png_chunk(&mut out, *b"IDAT", &zlib);
    push_png_chunk(&mut out, *b"IEND", &[]);
    out
}

#[tokio::test]
async fn adjacent_sibling_prefetch_warms_cache_and_rapid_multi_step_lands_in_order() -> TestResult {
    let temp = TempDir::create("prefetch")?;
    let state = temp.0.join("state");
    let storage = temp.0.join("storage");
    fs::create_dir_all(storage.join("Photos"))?;
    fs::write(
        storage.join("Photos/01.png"),
        make_solid_png(12, 8, [220, 40, 40]),
    )?;
    fs::write(
        storage.join("Photos/02.png"),
        make_solid_png(12, 8, [40, 220, 40]),
    )?;
    fs::write(
        storage.join("Photos/03.png"),
        make_solid_png(12, 8, [40, 40, 220]),
    )?;
    fs::write(
        storage.join("Photos/04.png"),
        make_solid_png(12, 8, [220, 220, 40]),
    )?;

    let phone = Phone::open_volumes(&state, vec![MountedVolumeSpec::primary(&storage)])?;
    let (first_header, first_rgba) = phone
        .image_preview(String::from("Photos/01.png"), 512, 512, false)
        .await?;
    assert_eq!(
        first_header.get("cacheHit"),
        Some(&serde_json::json!(false))
    );
    assert_eq!(first_rgba.get(0..4), Some(&[220, 40, 40, 255][..]));

    for _ in 0..40 {
        let entries = phone
            .server
            .with_runtime(|core| core.image_engine().cache_stats())
            .await?
            .entries;
        if entries >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let (second_header, second_rgba) = phone
        .step_image(
            String::from("Photos/01.png"),
            ImageNavigationDirection::Next,
            1,
            512,
            512,
            false,
        )
        .await?;
    assert_eq!(
        second_header.pointer("/meta/relativePath"),
        Some(&serde_json::json!("Photos/02.png"))
    );
    assert_eq!(
        second_header.get("cacheHit"),
        Some(&serde_json::json!(true))
    );
    assert_eq!(second_rgba.get(0..4), Some(&[40, 220, 40, 255][..]));

    let (jumped_header, jumped_rgba) = phone
        .step_image(
            String::from("Photos/02.png"),
            ImageNavigationDirection::Next,
            2,
            512,
            512,
            false,
        )
        .await?;
    assert_eq!(
        jumped_header.pointer("/meta/relativePath"),
        Some(&serde_json::json!("Photos/04.png"))
    );
    assert_eq!(
        jumped_header.pointer("/siblings/position"),
        Some(&serde_json::json!(4))
    );
    assert_eq!(jumped_rgba.get(0..4), Some(&[220, 220, 40, 255][..]));

    let (boundary_header, boundary_rgba) = phone
        .step_image(
            String::from("Photos/04.png"),
            ImageNavigationDirection::Next,
            1,
            512,
            512,
            false,
        )
        .await?;
    assert_eq!(
        boundary_header.get("boundary"),
        Some(&serde_json::json!(true))
    );
    assert_eq!(boundary_rgba.len(), 0);
    Ok(())
}

#[tokio::test]
async fn rotation_and_disk_edits_invalidate_prefetched_previews_and_back_cancels_prefetch()
-> TestResult {
    let temp = TempDir::create("invalidate")?;
    let state = temp.0.join("state");
    let storage = temp.0.join("storage");
    fs::create_dir_all(storage.join("Photos"))?;
    fs::write(
        storage.join("Photos/a.png"),
        make_solid_png(10, 6, [10, 20, 30]),
    )?;
    fs::write(
        storage.join("Photos/b.png"),
        make_solid_png(10, 6, [90, 100, 110]),
    )?;

    let mut phone = Phone::open_volumes(&state, vec![MountedVolumeSpec::primary(&storage)])?;
    let _ = phone
        .image_preview(String::from("Photos/a.png"), 512, 512, false)
        .await?;

    let mut prefetched = false;
    for _ in 0..40 {
        let entries = phone
            .server
            .with_runtime(|core| core.image_engine().cache_stats())
            .await?
            .entries;
        if entries >= 2 {
            prefetched = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(prefetched);

    fs::write(
        storage.join("Photos/b.png"),
        make_solid_png(8, 8, [200, 50, 150]),
    )?;
    let (edited_header, edited_rgba) = phone
        .step_image(
            String::from("Photos/a.png"),
            ImageNavigationDirection::Next,
            1,
            512,
            512,
            false,
        )
        .await?;
    assert_eq!(
        edited_header.get("cacheHit"),
        Some(&serde_json::json!(false))
    );
    assert_eq!(edited_header.get("width"), Some(&serde_json::json!(8)));
    assert_eq!(edited_header.get("height"), Some(&serde_json::json!(8)));
    assert_eq!(edited_rgba.get(0..4), Some(&[200, 50, 150, 255][..]));

    let (rot_header, _) = phone
        .rotate_image(
            String::from("Photos/a.png"),
            RotationDirection::Right90,
            512,
            512,
        )
        .await?;
    assert_eq!(rot_header.get("cacheHit"), Some(&serde_json::json!(false)));
    assert_eq!(rot_header.get("width"), Some(&serde_json::json!(6)));
    assert_eq!(rot_header.get("height"), Some(&serde_json::json!(10)));

    let _ = phone
        .navigate(zeex_ui::NavigationAction::ReturnToFolder, 0, 0)
        .await?;
    phone.cancel_image_prefetch();

    let cache_stats = phone
        .server
        .with_runtime(|core| core.image_engine().cache_stats())
        .await?;
    assert!(cache_stats.used_bytes <= cache_stats.max_bytes);
    Ok(())
}
