#![forbid(unsafe_code)]

use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::{
    CoreCommand, CoreEvent, CoreRuntime, ExifOrientation, ImageEngine, ImageEngineConfig,
    ImageFormat, PreviewRequest, RotationDirection, SessionId, StorageRoot, ZeexError,
};

type TestResult = Result<(), Box<dyn Error>>;
static FORMAT_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn create(name: &str) -> Result<Self, Box<dyn Error>> {
        let root = repo_root()?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let seq = FORMAT_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = root.join("temp").join(format!(
            "zeex-img-fmt-{name}-{}-{nanos}-{seq}",
            process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn repo_root() -> Result<PathBuf, Box<dyn Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("failed to resolve workspace root")?;
    Ok(root.to_path_buf())
}

fn fixture_bytes(name: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let path = repo_root()?.join("tests/fixtures/images").join(name);
    Ok(fs::read(path)?)
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> Result<[u8; 4], Box<dyn Error>> {
    let idx = usize::try_from(y.saturating_mul(width).saturating_add(x))?.saturating_mul(4);
    let slice = rgba
        .get(idx..idx + 4)
        .ok_or("pixel coordinates out of bounds")?;
    Ok([
        *slice.first().ok_or("missing r")?,
        *slice.get(1).ok_or("missing g")?,
        *slice.get(2).ok_or("missing b")?,
        *slice.get(3).ok_or("missing a")?,
    ])
}

#[test]
fn valid_fixtures_inspect_and_decode_across_all_added_formats() -> TestResult {
    let temp = TempDir::create("valid-matrix")?;
    let cases = [
        (
            "valid.webp",
            ImageFormat::Webp,
            (32_u32, 16_u32),
            (32_u32, 16_u32),
            false,
        ),
        ("valid.avif", ImageFormat::Avif, (32, 16), (32, 16), false),
        ("valid.heic", ImageFormat::Heif, (32, 16), (32, 16), false),
        ("valid.heif", ImageFormat::Heif, (32, 16), (32, 16), false),
        ("valid.gif", ImageFormat::Gif, (32, 16), (32, 16), false),
        ("valid.svg", ImageFormat::Svg, (120, 60), (240, 120), true),
    ];

    for (name, _, _, _, _) in cases {
        fs::write(temp.path.join(name), fixture_bytes(name)?)?;
    }

    let root = StorageRoot::new(&temp.path)?;
    let engine = ImageEngine::new();

    for (name, expected_fmt, expected_dims, preview_dims, expected_vector) in cases {
        let meta = engine.inspect_image(&root, name)?;
        assert_eq!(meta.format, expected_fmt);
        assert_eq!((meta.display_width, meta.display_height), expected_dims);
        assert!(!meta.supports_lossless_rotation);
        assert!(!meta.is_animated);
        assert_eq!(meta.is_vector, expected_vector);
        assert_eq!(meta.frame_count, 1);

        let (preview, hit1) =
            engine.decode_preview_with_cache_status(&root, name, PreviewRequest::new(240, 240))?;
        assert!(!hit1);
        assert_eq!(preview.format, expected_fmt);
        assert_eq!((preview.width, preview.height), preview_dims);
        assert_eq!(
            preview.rgba_bytes.len(),
            usize::try_from(preview_dims.0 * preview_dims.1 * 4)?
        );

        let tl = pixel_at(&preview.rgba_bytes, preview.width, 2, 2)?;
        assert!(tl[0] > 150 && tl[1] < 100 && tl[2] < 100 && tl[3] == 255);
        let tr = pixel_at(&preview.rgba_bytes, preview.width, preview.width - 3, 2)?;
        assert!(tr[1] > 140 && tr[0] < 100 && tr[2] < 100 && tr[3] == 255);
        let bl = pixel_at(&preview.rgba_bytes, preview.width, 2, preview.height - 3)?;
        assert!(bl[2] > 140 && bl[0] < 100 && bl[1] < 110 && bl[3] == 255);

        let (cached, hit2) =
            engine.decode_preview_with_cache_status(&root, name, PreviewRequest::new(240, 240))?;
        assert!(hit2);
        assert_eq!(cached, preview);
    }

    Ok(())
}

#[test]
fn oriented_fixtures_apply_exif_and_container_transforms() -> TestResult {
    let temp = TempDir::create("oriented-matrix")?;
    let cases = [
        (
            "oriented.webp",
            ImageFormat::Webp,
            ExifOrientation::Rotate90Cw,
        ),
        ("oriented.avif", ImageFormat::Avif, ExifOrientation::Normal),
        ("oriented.heic", ImageFormat::Heif, ExifOrientation::Normal),
    ];

    for (name, _, _) in cases {
        fs::write(temp.path.join(name), fixture_bytes(name)?)?;
    }

    let root = StorageRoot::new(&temp.path)?;
    let engine = ImageEngine::new();

    for (name, expected_fmt, expected_orientation) in cases {
        let meta = engine.inspect_image(&root, name)?;
        assert_eq!(meta.format, expected_fmt);
        assert_eq!((meta.display_width, meta.display_height), (16, 32));
        assert_eq!(meta.orientation, expected_orientation);

        let preview = engine.decode_preview(&root, name, PreviewRequest::new(64, 64))?;
        assert_eq!((preview.width, preview.height), (16, 32));

        let top_right = pixel_at(&preview.rgba_bytes, preview.width, 13, 2)?;
        assert!(top_right[0] > 150 && top_right[1] < 100 && top_right[2] < 100);
    }

    Ok(())
}

#[test]
fn transparent_fixtures_preserve_alpha_channel() -> TestResult {
    let temp = TempDir::create("transparent-matrix")?;
    let raster_cases = [
        ("transparent.webp", ImageFormat::Webp),
        ("transparent.avif", ImageFormat::Avif),
        ("transparent.heic", ImageFormat::Heif),
        ("transparent.gif", ImageFormat::Gif),
    ];

    for (name, _) in raster_cases {
        fs::write(temp.path.join(name), fixture_bytes(name)?)?;
    }
    fs::write(
        temp.path.join("transparent.svg"),
        fixture_bytes("transparent.svg")?,
    )?;

    let root = StorageRoot::new(&temp.path)?;
    let engine = ImageEngine::new();

    for (name, expected_fmt) in raster_cases {
        let preview = engine.decode_preview(&root, name, PreviewRequest::new(64, 64))?;
        assert_eq!(preview.format, expected_fmt);
        let left = pixel_at(&preview.rgba_bytes, preview.width, 2, 8)?;
        let right = pixel_at(&preview.rgba_bytes, preview.width, preview.width - 3, 4)?;
        assert!(left[3] < 10);
        assert!(right[3] > 240);
    }

    let svg = engine.decode_preview(&root, "transparent.svg", PreviewRequest::new(64, 64))?;
    let corner = pixel_at(&svg.rgba_bytes, svg.width, 1, 1)?;
    let center = pixel_at(&svg.rgba_bytes, svg.width, 32, 32)?;
    assert_eq!(corner[3], 0);
    assert!(center[3] > 150 && center[3] < 220);
    assert!(center[2] > 180);

    Ok(())
}

#[test]
fn animated_gif_and_webp_support_bounded_playback_and_reduced_motion_fallback() -> TestResult {
    let temp = TempDir::create("animated-matrix")?;
    for name in ["animated.gif", "animated.webp"] {
        fs::write(temp.path.join(name), fixture_bytes(name)?)?;
    }

    let root = StorageRoot::new(&temp.path)?;
    let engine = ImageEngine::new();

    for (name, expected_fmt) in [
        ("animated.gif", ImageFormat::Gif),
        ("animated.webp", ImageFormat::Webp),
    ] {
        let meta = engine.inspect_image(&root, name)?;
        assert_eq!(meta.format, expected_fmt);
        assert!(meta.is_animated);
        assert_eq!(meta.frame_count, 3);
        assert!(!meta.supports_lossless_rotation);

        let preview = engine.decode_preview(&root, name, PreviewRequest::new(64, 64))?;
        let first_px = pixel_at(&preview.rgba_bytes, preview.width, 4, 4)?;
        assert!(first_px[0] > 180 && first_px[1] < 80);

        let anim = engine.decode_animation(&root, name, PreviewRequest::new(64, 64), false)?;
        assert_eq!(anim.format, expected_fmt);
        assert_eq!(anim.total_frame_count, 3);
        assert_eq!(anim.frames.len(), 3);
        assert!(!anim.static_fallback);
        assert!(!anim.truncated);
        assert_eq!(
            anim.frames.iter().map(|f| f.delay_ms).collect::<Vec<_>>(),
            vec![60, 80, 100]
        );
        let f0 = pixel_at(
            &anim.frames.first().ok_or("missing f0")?.rgba_bytes,
            anim.width,
            4,
            4,
        )?;
        let f1 = pixel_at(
            &anim.frames.get(1).ok_or("missing f1")?.rgba_bytes,
            anim.width,
            4,
            4,
        )?;
        let f2 = pixel_at(
            &anim.frames.get(2).ok_or("missing f2")?.rgba_bytes,
            anim.width,
            4,
            4,
        )?;
        assert!(f0[0] > 180 && f1[1] > 180 && f2[2] > 180);

        let reduced = engine.decode_animation(&root, name, PreviewRequest::new(64, 64), true)?;
        assert!(reduced.static_fallback);
        assert!(reduced.truncated);
        assert_eq!(reduced.frames.len(), 1);
    }

    let capped_engine = ImageEngine::with_config(ImageEngineConfig {
        max_animation_frames: 2,
        ..ImageEngineConfig::default()
    });
    let capped = capped_engine.decode_animation(
        &root,
        "animated.gif",
        PreviewRequest::new(64, 64),
        false,
    )?;
    assert_eq!(capped.frames.len(), 2);
    assert!(capped.truncated);
    assert!(!capped.static_fallback);

    Ok(())
}

#[test]
fn malformed_mismatched_and_non_rotatable_files_fail_cleanly() -> TestResult {
    let temp = TempDir::create("negative-matrix")?;
    let valid_webp = fixture_bytes("valid.webp")?;
    let valid_avif = fixture_bytes("valid.avif")?;
    let valid_heic = fixture_bytes("valid.heic")?;
    let valid_gif = fixture_bytes("valid.gif")?;
    let valid_svg = fixture_bytes("valid.svg")?;

    fs::write(temp.path.join("bad.webp"), b"RIFF\x10\x00\x00\x00WEBPtrunc")?;
    fs::write(
        temp.path.join("bad.avif"),
        b"\x00\x00\x00\x14ftypavif\x00\x00\x00\x00",
    )?;
    fs::write(
        temp.path.join("bad.heic"),
        b"\x00\x00\x00\x14ftypheic\x00\x00\x00\x00",
    )?;
    fs::write(
        temp.path.join("bad.heif"),
        b"\x00\x00\x00\x14ftypmif1\x00\x00\x00\x00",
    )?;
    fs::write(temp.path.join("bad.gif"), b"GIF89a\x00\x00\x00\x00")?;
    fs::write(temp.path.join("bad.svg"), b"<svg><broken")?;

    fs::write(temp.path.join("gif_as.webp"), &valid_gif)?;
    fs::write(temp.path.join("webp_as.gif"), &valid_webp)?;
    fs::write(temp.path.join("heic_as.avif"), &valid_heic)?;
    fs::write(temp.path.join("avif_as.heic"), &valid_avif)?;
    fs::write(temp.path.join("avif_as.heif"), &valid_avif)?;
    fs::write(temp.path.join("webp_as.svg"), &valid_webp)?;
    fs::write(
        temp.path.join("html_as.svg"),
        b"<html><body>nope</body></html>",
    )?;

    for (name, bytes) in [
        ("rot.webp", valid_webp.as_slice()),
        ("rot.avif", valid_avif.as_slice()),
        ("rot.heic", valid_heic.as_slice()),
        ("rot.gif", valid_gif.as_slice()),
        ("rot.svg", valid_svg.as_slice()),
    ] {
        fs::write(temp.path.join(name), bytes)?;
    }

    let root = StorageRoot::new(&temp.path)?;
    let engine = ImageEngine::new();

    for malformed in [
        "bad.webp", "bad.avif", "bad.heic", "bad.heif", "bad.gif", "bad.svg",
    ] {
        assert!(matches!(
            engine.inspect_image(&root, malformed),
            Err(ZeexError::InvalidImageData { .. })
        ));
        assert!(matches!(
            engine.decode_preview(&root, malformed, PreviewRequest::new(64, 64)),
            Err(ZeexError::InvalidImageData { .. })
        ));
    }

    for mismatched in [
        "gif_as.webp",
        "webp_as.gif",
        "heic_as.avif",
        "avif_as.heic",
        "avif_as.heif",
        "webp_as.svg",
        "html_as.svg",
    ] {
        assert!(matches!(
            engine.inspect_image(&root, mismatched),
            Err(ZeexError::InvalidImageData { .. })
        ));
    }

    for (name, original) in [
        ("rot.webp", valid_webp.as_slice()),
        ("rot.avif", valid_avif.as_slice()),
        ("rot.heic", valid_heic.as_slice()),
        ("rot.gif", valid_gif.as_slice()),
        ("rot.svg", valid_svg.as_slice()),
    ] {
        assert!(matches!(
            engine.rotate_image(&root, name, RotationDirection::Right90),
            Err(ZeexError::UnsupportedImageFormat { .. })
        ));
        assert_eq!(fs::read(temp.path.join(name))?, original);
    }

    Ok(())
}

#[test]
fn oversized_decode_limits_and_svg_security_guards_hold() -> TestResult {
    let temp = TempDir::create("limits-and-svg-sec")?;
    for name in [
        "valid.webp",
        "valid.avif",
        "valid.heic",
        "valid.gif",
        "valid.svg",
    ] {
        fs::write(temp.path.join(name), fixture_bytes(name)?)?;
    }

    let xxe_svg = br#"<?xml version="1.0"?>
<!DOCTYPE svg [<!ENTITY xxe SYSTEM "file:///etc/passwd">]>
<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><text>&xxe;</text></svg>"#;
    fs::write(temp.path.join("xxe.svg"), xxe_svg)?;

    let mut deep_svg =
        String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">"#);
    for _ in 0..80 {
        deep_svg.push_str("<g>");
    }
    deep_svg.push_str(r##"<rect width="10" height="10" fill="#ff0000"/>"##);
    for _ in 0..80 {
        deep_svg.push_str("</g>");
    }
    deep_svg.push_str("</svg>");
    fs::write(temp.path.join("deep.svg"), deep_svg)?;

    let mut use_bomb = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><defs><rect id="r0" width="1" height="1"/>"#,
    );
    for level in 1..=6 {
        let _ = write!(use_bomb, r#"<g id="r{level}">"#);
        for _ in 0..10 {
            let _ = write!(use_bomb, r##"<use href="#r{}"/>"##, level - 1);
        }
        use_bomb.push_str("</g>");
    }
    use_bomb.push_str(r##"</defs><use href="#r6"/></svg>"##);
    fs::write(temp.path.join("use_bomb.svg"), use_bomb)?;

    let external_ref_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40">
  <rect width="40" height="40" fill="#20a040"/>
  <image href="https://127.0.0.1:1/never-fetch.png" width="20" height="20"/>
  <image href="secret.png" width="20" height="20"/>
</svg>"##;
    fs::write(temp.path.join("external_ref.svg"), external_ref_svg)?;
    fs::write(temp.path.join("secret.png"), b"not-allowed-to-load")?;

    let root = StorageRoot::new(&temp.path)?;
    let tight = ImageEngine::with_config(ImageEngineConfig {
        max_webp_decode_bytes: 64,
        max_gif_decode_bytes: 64,
        max_heif_decode_bytes: 64,
        max_svg_file_bytes: 64,
        ..ImageEngineConfig::default()
    });

    for name in [
        "valid.webp",
        "valid.avif",
        "valid.heic",
        "valid.gif",
        "valid.svg",
    ] {
        assert!(matches!(
            tight.decode_preview(&root, name, PreviewRequest::new(64, 64)),
            Err(ZeexError::ImageMemoryLimitExceeded { .. })
        ));
    }

    let engine = ImageEngine::new();
    for hostile in ["xxe.svg", "deep.svg", "use_bomb.svg"] {
        assert!(matches!(
            engine.inspect_image(&root, hostile),
            Err(ZeexError::InvalidImageData { .. })
        ));
        assert!(matches!(
            engine.decode_preview(&root, hostile, PreviewRequest::new(64, 64)),
            Err(ZeexError::InvalidImageData { .. })
        ));
    }

    let safe_ext = engine.decode_preview(&root, "external_ref.svg", PreviewRequest::new(40, 40))?;
    let px = pixel_at(&safe_ext.rgba_bytes, safe_ext.width, 5, 5)?;
    assert!(px[1] > 120 && px[3] == 255);

    let mut runtime = CoreRuntime::open(&temp.path)?;
    let sid = SessionId::new("agent-anim")?;
    fs::write(
        temp.path.join("animated.gif"),
        fixture_bytes("animated.gif")?,
    )?;
    let event = runtime.execute(CoreCommand::LoadImageAnimation {
        session_id: sid,
        path: String::from("animated.gif"),
        request: PreviewRequest::new(32, 32),
        reduced_motion: false,
    })?;
    assert!(matches!(
        event,
        CoreEvent::ImageAnimationLoaded { animation, .. } if animation.frames.len() == 3
    ));

    Ok(())
}

#[test]
fn svg_text_renders_with_default_and_generic_sans_serif_fonts() -> TestResult {
    let temp = TempDir::create("svg-text-render")?;
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="240" height="80">
  <rect width="240" height="80" fill="#000000"/>
  <text x="16" y="34" font-size="24" fill="#ffffff">DEFAULT</text>
  <text x="16" y="68" font-family="sans-serif" font-size="24" fill="#00ff80">SANS</text>
</svg>"##;
    fs::write(temp.path.join("labels.svg"), svg)?;
    let root = StorageRoot::new(&temp.path)?;
    let engine = ImageEngine::new();
    let preview = engine.decode_preview(&root, "labels.svg", PreviewRequest::new(240, 80))?;

    let mut white_pixels = 0_usize;
    let mut green_pixels = 0_usize;
    for &[r, g, b, _] in preview.rgba_bytes.as_chunks::<4>().0 {
        if r > 180 && g > 180 && b > 180 {
            white_pixels += 1;
        } else if g > 180 && r < 80 {
            green_pixels += 1;
        }
    }
    assert!(white_pixels > 20);
    assert!(green_pixels > 20);
    Ok(())
}
