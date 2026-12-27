#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use jpeg_decoder::Decoder as JpegDecoder;
use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder, SamplingFactor};
use zeex_core::fs::StorageRoot;
use zeex_core::image::{
    ExifOrientation, ImageEngine, ImageEngineConfig, ImageFormat,
    MAX_JPEG_DCT_ROTATION_MEMORY_BYTES, MAX_JPEG_PREVIEW_DECODE_BYTES, PreviewRequest,
};
use zeex_core::{CoreCommand, CoreEvent, CoreRuntime, SessionAction, SessionId, ZeexError};

type TestResult = Result<(), Box<dyn Error>>;
static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn create(name: &str) -> Result<Self, Box<dyn Error>> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .ok_or("failed to resolve workspace root")?
            .to_path_buf();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = root.join("temp").join(format!(
            "zeex-jpeg-mem-{name}-{}-{nanos}-{seq}",
            process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn make_quadrant_rgb(width: u32, height: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let w = usize::try_from(width)?;
    let h = usize::try_from(height)?;
    let mut pixels = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        let bottom = row >= h / 2;
        for col in 0..w {
            let right = col >= w / 2;
            let color = match (bottom, right) {
                (false, false) => [220_u8, 36, 36],
                (false, true) => [36, 210, 48],
                (true, false) => [42, 64, 224],
                (true, true) => [235, 215, 40],
            };
            pixels.extend_from_slice(&color);
        }
    }
    Ok(pixels)
}

fn make_gradient_rgb(width: u32, height: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let cols = usize::try_from(width)?;
    let rows = usize::try_from(height)?;
    let mut pixels = Vec::with_capacity(cols * rows * 3);
    for row in 0..rows {
        for col in 0..cols {
            let red = u8::try_from((col * 255) / cols.max(1))?;
            let green = u8::try_from((row * 255) / rows.max(1))?;
            let blue = u8::try_from(((col + row) * 127) / (cols + rows).max(1))?;
            pixels.extend_from_slice(&[red, green, blue]);
        }
    }
    Ok(pixels)
}

fn encode_jpeg(
    width: u32,
    height: u32,
    pixels: &[u8],
    color_type: JpegColorType,
    sampling: SamplingFactor,
    progressive: bool,
    restart_interval: u16,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new(&mut out, 85);
    encoder.set_sampling_factor(sampling);
    encoder.set_progressive(progressive);
    encoder.set_restart_interval(restart_interval);
    encoder.encode(
        pixels,
        u16::try_from(width)?,
        u16::try_from(height)?,
        color_type,
    )?;
    Ok(out)
}

fn pixel_rgb(rgba: &[u8], width: u32, col: u32, row: u32) -> Result<[u8; 3], Box<dyn Error>> {
    let idx = usize::try_from(row.saturating_mul(width).saturating_add(col))?.saturating_mul(4);
    let slice = rgba.get(idx..idx + 4).ok_or("pixel out of bounds")?;
    let &[red, green, blue, alpha] = slice else {
        return Err("invalid RGBA slice".into());
    };
    assert_eq!(alpha, 255);
    Ok([red, green, blue])
}

fn build_synthetic_sof_jpeg(sof_marker: u8, width: u16, height: u16, comp_count: u8) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xD8, 0xFF, sof_marker];
    let seg_len = u16::from(comp_count) * 3 + 8;
    bytes.extend_from_slice(&seg_len.to_be_bytes());
    bytes.push(8);
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.push(comp_count);
    for idx in 1..=comp_count {
        bytes.push(idx);
        bytes.push(0x11);
        bytes.push(0);
    }
    bytes.extend_from_slice(&[0xFF, 0xD9]);
    bytes
}

fn assert_progressive_case_matches_reference(
    root: &StorageRoot,
    engine: &ImageEngine,
    name: &str,
    bytes: &[u8],
) -> TestResult {
    let target = root.resolve_non_root(name)?;
    root.atomic_write_bytes(&target, bytes)?;

    let mut ref_decoder = JpegDecoder::new(Cursor::new(bytes));
    let ref_pixels = ref_decoder.decode()?;
    let ref_info = ref_decoder.info().ok_or("missing reference JPEG info")?;

    let full = engine.decode_preview(root, name, PreviewRequest::new(160, 128))?;
    assert_eq!((full.width, full.height), (160, 128));
    assert_eq!(full.format, ImageFormat::Jpeg);

    let mut total_abs_err = 0_u64;
    let mut max_abs_err = 0_u16;
    let pixel_count = usize::from(ref_info.width) * usize::from(ref_info.height);
    for idx in 0..pixel_count {
        let dst_off = idx * 4;
        let got = full
            .rgba_bytes
            .get(dst_off..dst_off + 3)
            .ok_or("missing decoded RGB")?;
        let expected = if ref_pixels.len() == pixel_count {
            let gray = ref_pixels.get(idx).copied().unwrap_or(0);
            [gray, gray, gray]
        } else {
            let src_off = idx * 3;
            [
                ref_pixels.get(src_off).copied().unwrap_or(0),
                ref_pixels.get(src_off + 1).copied().unwrap_or(0),
                ref_pixels.get(src_off + 2).copied().unwrap_or(0),
            ]
        };
        for (actual, exp) in got.iter().copied().zip(expected) {
            let diff = u16::from(actual.abs_diff(exp));
            total_abs_err += u64::from(diff);
            max_abs_err = max_abs_err.max(diff);
        }
    }
    let mean_err = total_abs_err / u64::try_from(pixel_count * 3)?;
    assert!(
        mean_err <= 2 && max_abs_err <= 12,
        "{name}: mean_err={mean_err}, max_abs_err={max_abs_err}"
    );

    for (req_w, req_h) in [(80, 64), (40, 32), (20, 16)] {
        let scaled = engine.decode_preview(root, name, PreviewRequest::new(req_w, req_h))?;
        assert_eq!((scaled.width, scaled.height), (req_w, req_h));
        let top_left = pixel_rgb(&scaled.rgba_bytes, req_w, 1, 1)?;
        let bottom_right = pixel_rgb(&scaled.rgba_bytes, req_w, req_w - 2, req_h - 2)?;
        assert!(bottom_right[0] > top_left[0] && bottom_right[1] > top_left[1]);
    }
    Ok(())
}

#[test]
fn progressive_scaled_decoder_matches_reference_across_sampling_modes_and_scales() -> TestResult {
    let temp = TempTestDir::create("prog-accuracy")?;
    let root = StorageRoot::new(&temp.path)?;
    let engine = ImageEngine::new();

    let rgb = make_gradient_rgb(160, 128)?;
    let gray: Vec<u8> = rgb
        .as_chunks::<3>()
        .0
        .iter()
        .map(|&[r, g, b]| {
            u8::try_from((u16::from(r) + u16::from(g) + u16::from(b)) / 3).unwrap_or(0)
        })
        .collect();

    let cases: [(&str, Vec<u8>); 4] = [
        (
            "prog_444.jpg",
            encode_jpeg(
                160,
                128,
                &rgb,
                JpegColorType::Rgb,
                SamplingFactor::F_1_1,
                true,
                0,
            )?,
        ),
        (
            "prog_422_dri.jpg",
            encode_jpeg(
                160,
                128,
                &rgb,
                JpegColorType::Rgb,
                SamplingFactor::F_2_1,
                true,
                7,
            )?,
        ),
        (
            "prog_420.jpg",
            encode_jpeg(
                160,
                128,
                &rgb,
                JpegColorType::Rgb,
                SamplingFactor::F_2_2,
                true,
                0,
            )?,
        ),
        (
            "prog_gray.jpg",
            encode_jpeg(
                160,
                128,
                &gray,
                JpegColorType::Luma,
                SamplingFactor::F_1_1,
                true,
                5,
            )?,
        ),
    ];

    for (name, bytes) in cases {
        assert_progressive_case_matches_reference(&root, &engine, name, &bytes)?;
    }

    Ok(())
}

#[test]
fn large_progressive_444_jpeg_opens_previews_and_thumbnails_within_default_budget() -> TestResult {
    let temp = TempTestDir::create("large-prog-444")?;
    let width = 3_670_u32;
    let height = 4_890_u32;
    let pixels = make_quadrant_rgb(width, height)?;
    let bytes = encode_jpeg(
        width,
        height,
        &pixels,
        JpegColorType::Rgb,
        SamplingFactor::F_1_1,
        true,
        0,
    )?;

    fs::write(temp.path.join("JS01-like.jpg"), &bytes)?;
    let root = StorageRoot::new(&temp.path)?;
    let engine = ImageEngine::new();
    assert_eq!(
        engine.config().max_jpeg_preview_decode_bytes,
        MAX_JPEG_PREVIEW_DECODE_BYTES
    );
    assert_eq!(
        engine.config().max_jpeg_dct_rotation_memory_bytes,
        MAX_JPEG_DCT_ROTATION_MEMORY_BYTES
    );

    let meta = engine.inspect_image(&root, "JS01-like.jpg")?;
    assert_eq!(meta.format, ImageFormat::Jpeg);
    assert_eq!((meta.display_width, meta.display_height), (width, height));

    for (req_w, req_h) in [(1_600, 1_600), (1_920, 1_080), (4_096, 4_096)] {
        let preview =
            engine.decode_preview(&root, "JS01-like.jpg", PreviewRequest::new(req_w, req_h))?;
        assert_eq!(preview.format, ImageFormat::Jpeg);
        assert_eq!(
            (preview.source_width, preview.source_height),
            (width, height)
        );
        assert!(preview.width <= req_w && preview.height <= req_h);
        let top_left = pixel_rgb(
            &preview.rgba_bytes,
            preview.width,
            preview.width / 4,
            preview.height / 4,
        )?;
        let top_right = pixel_rgb(
            &preview.rgba_bytes,
            preview.width,
            preview.width * 3 / 4,
            preview.height / 4,
        )?;
        let bottom_left = pixel_rgb(
            &preview.rgba_bytes,
            preview.width,
            preview.width / 4,
            preview.height * 3 / 4,
        )?;
        let bottom_right = pixel_rgb(
            &preview.rgba_bytes,
            preview.width,
            preview.width * 3 / 4,
            preview.height * 3 / 4,
        )?;
        assert!(top_left[0] > 170 && top_left[1] < 80 && top_left[2] < 80);
        assert!(top_right[1] > 160 && top_right[0] < 80 && top_right[2] < 80);
        assert!(bottom_left[2] > 170 && bottom_left[0] < 80 && bottom_left[1] < 100);
        assert!(bottom_right[0] > 180 && bottom_right[1] > 170 && bottom_right[2] < 90);
    }

    let mut runtime = CoreRuntime::open(&temp.path)?;
    let session = SessionId::new("thumb-large-prog")?;
    let CoreEvent::SessionState { snapshot } = runtime.execute(CoreCommand::Session {
        session_id: session.clone(),
        action: SessionAction::GetSnapshot,
    })?
    else {
        return Err("expected SessionState".into());
    };
    let thumb_event = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: session,
        tab_id: snapshot.active_tab_id,
        path: String::from("JS01-like.jpg"),
        max_size: 96,
    })?;
    let CoreEvent::EntryThumbnailLoaded { thumbnail, .. } = thumb_event else {
        return Err("expected EntryThumbnailLoaded".into());
    };
    assert_eq!(thumbnail.height, 96);
    assert_eq!(thumbnail.width, 72);
    assert_eq!(thumbnail.rgba_bytes.len(), 72 * 96 * 4);
    Ok(())
}

#[test]
fn large_baseline_jpeg_and_hostile_oversized_jpegs_enforce_memory_guards() -> TestResult {
    let temp = TempTestDir::create("baseline-and-bombs")?;
    let root = StorageRoot::new(&temp.path)?;

    let baseline_pixels = make_quadrant_rgb(2_400, 1_600)?;
    let baseline_bytes = encode_jpeg(
        2_400,
        1_600,
        &baseline_pixels,
        JpegColorType::Rgb,
        SamplingFactor::F_2_2,
        false,
        0,
    )?;
    fs::write(temp.path.join("large_baseline.jpg"), &baseline_bytes)?;

    let prog_bomb = build_synthetic_sof_jpeg(0xC2, 65_535, 65_535, 3);
    fs::write(temp.path.join("prog_bomb.jpg"), &prog_bomb)?;

    let base_bomb = build_synthetic_sof_jpeg(0xC0, 65_535, 65_535, 3);
    fs::write(temp.path.join("base_bomb.jpg"), &base_bomb)?;

    let mut truncated_prog = encode_jpeg(
        128,
        128,
        &make_quadrant_rgb(128, 128)?,
        JpegColorType::Rgb,
        SamplingFactor::F_1_1,
        true,
        0,
    )?;
    truncated_prog.truncate(truncated_prog.len() / 2);
    fs::write(temp.path.join("trunc_prog.jpg"), &truncated_prog)?;

    let engine = ImageEngine::new();
    let base_preview =
        engine.decode_preview(&root, "large_baseline.jpg", PreviewRequest::new(1_200, 800))?;
    assert_eq!((base_preview.width, base_preview.height), (1_200, 800));
    let tl = pixel_rgb(&base_preview.rgba_bytes, 1_200, 300, 200)?;
    assert!(tl[0] > 170 && tl[1] < 80 && tl[2] < 80);

    for bomb in ["prog_bomb.jpg", "base_bomb.jpg"] {
        let meta = engine.inspect_image(&root, bomb)?;
        assert_eq!((meta.display_width, meta.display_height), (65_535, 65_535));
        assert!(matches!(
            engine.decode_preview(&root, bomb, PreviewRequest::new(1_600, 1_600)),
            Err(ZeexError::ImageMemoryLimitExceeded { .. })
        ));
    }

    assert!(matches!(
        engine.decode_preview(&root, "trunc_prog.jpg", PreviewRequest::new(128, 128)),
        Err(ZeexError::InvalidImageData { .. })
    ));

    let tight_engine = ImageEngine::with_config(ImageEngineConfig {
        max_jpeg_preview_decode_bytes: 1_024,
        ..ImageEngineConfig::default()
    });
    assert!(matches!(
        tight_engine.decode_preview(&root, "large_baseline.jpg", PreviewRequest::new(64, 64)),
        Err(ZeexError::ImageMemoryLimitExceeded { .. })
    ));

    let small_prog = encode_jpeg(
        160,
        128,
        &make_quadrant_rgb(160, 128)?,
        JpegColorType::Rgb,
        SamplingFactor::F_1_1,
        true,
        0,
    )?;
    fs::write(temp.path.join("small_prog.jpg"), &small_prog)?;
    assert!(matches!(
        tight_engine.decode_preview(&root, "small_prog.jpg", PreviewRequest::new(64, 64)),
        Err(ZeexError::ImageMemoryLimitExceeded { .. })
    ));

    let rotated_preview =
        engine.decode_preview(&root, "small_prog.jpg", PreviewRequest::new(80, 64))?;
    assert_eq!((rotated_preview.width, rotated_preview.height), (80, 64));
    let small_tl = pixel_rgb(&rotated_preview.rgba_bytes, 80, 20, 16)?;
    let small_br = pixel_rgb(&rotated_preview.rgba_bytes, 80, 60, 48)?;
    assert!(small_tl[0] > 170 && small_tl[1] < 80 && small_tl[2] < 80);
    assert!(small_br[0] > 180 && small_br[1] > 170 && small_br[2] < 90);
    assert_eq!(
        ExifOrientation::Rotate90Cw.oriented_dimensions(100, 200),
        (200, 100)
    );
    Ok(())
}
