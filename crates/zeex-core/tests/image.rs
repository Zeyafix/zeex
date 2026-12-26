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
use png::{
    BitDepth, ColorType as PngColorType, Compression, Decoder as PngDecoder, Encoder as PngEncoder,
};

use zeex_core::ZeexError;
use zeex_core::fs::{INTERNAL_TEMP_DIR_NAME, StorageRoot, VolumeId};
use zeex_core::image::{
    ExifOrientation, ImageEngine, ImageEngineConfig, ImageFormat, ImagePreview, ImagePreviewCache,
    JpegRotationMode, PreviewCacheKey, PreviewRequest, RotationDirection,
};

type TestResult = Result<(), Box<dyn Error>>;
static IMAGE_TEST_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn create(name: &str) -> Result<Self, Box<dyn Error>> {
        let root = repo_root()?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let sequence = IMAGE_TEST_DIR_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = root.join("temp").join(format!(
            "zeex-image-{name}-{}-{nanos}-{sequence}",
            process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTestDir {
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

fn make_exif_app1_payload(orientation: ExifOrientation) -> Vec<u8> {
    let mut payload = Vec::with_capacity(32);
    payload.extend_from_slice(b"Exif\0\0");
    payload.extend_from_slice(b"II");
    payload.extend_from_slice(&0x002A_u16.to_le_bytes());
    payload.extend_from_slice(&8_u32.to_le_bytes());
    payload.extend_from_slice(&1_u16.to_le_bytes());
    payload.extend_from_slice(&0x0112_u16.to_le_bytes());
    payload.extend_from_slice(&3_u16.to_le_bytes());
    payload.extend_from_slice(&1_u32.to_le_bytes());
    payload.extend_from_slice(&orientation.to_exif_tag().to_le_bytes());
    payload.extend_from_slice(&[0_u8, 0_u8]);
    payload.extend_from_slice(&0_u32.to_le_bytes());
    payload
}

fn make_pattern_rgb(width: u32, height: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let w = usize::try_from(width)?;
    let h = usize::try_from(height)?;
    let mut pixels = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        for col in 0..w {
            let red = u8::try_from((col * 7 + row * 3 + 17) % 256)?;
            let green = u8::try_from((row * 11 + col * 2 + 43) % 256)?;
            let blue = u8::try_from(((col ^ row) * 5 + 91) % 256)?;
            pixels.extend_from_slice(&[red, green, blue]);
        }
    }
    Ok(pixels)
}

fn make_quadrant_rgb(width: u32, height: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let w = usize::try_from(width)?;
    let h = usize::try_from(height)?;
    let mut pixels = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        for col in 0..w {
            let color = match (row < h / 2, col < w / 2) {
                (true, true) => [220_u8, 30, 30],
                (true, false) => [30_u8, 220, 30],
                (false, true) => [30_u8, 30, 220],
                (false, false) => [230_u8, 220, 40],
            };
            pixels.extend_from_slice(&color);
        }
    }
    Ok(pixels)
}

fn make_pattern_rgba(width: u32, height: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let w = usize::try_from(width)?;
    let h = usize::try_from(height)?;
    let mut pixels = Vec::with_capacity(w * h * 4);
    for row in 0..h {
        for col in 0..w {
            let red = u8::try_from((col * 9 + row * 5 + 11) % 256)?;
            let green = u8::try_from((row * 13 + col * 3 + 29) % 256)?;
            let blue = u8::try_from((col * 4 + row * 7 + 71) % 256)?;
            let alpha = u8::try_from(128 + ((col + row * 3) % 128))?;
            pixels.extend_from_slice(&[red, green, blue, alpha]);
        }
    }
    Ok(pixels)
}

fn make_pattern_gray(width: u32, height: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let w = usize::try_from(width)?;
    let h = usize::try_from(height)?;
    let mut pixels = Vec::with_capacity(w * h);
    for row in 0..h {
        for col in 0..w {
            let gray = u8::try_from((col * 5 + row * 13 + (col ^ row) * 3) % 256)?;
            pixels.push(gray);
        }
    }
    Ok(pixels)
}

fn encode_png_bytes(
    width: u32,
    height: u32,
    color_type: PngColorType,
    pixels: &[u8],
) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut out = Vec::new();
    {
        let mut encoder = PngEncoder::new(&mut out, width, height);
        encoder.set_color(color_type);
        encoder.set_depth(BitDepth::Eight);
        encoder.set_compression(Compression::Fast);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(pixels)?;
    }
    Ok(out)
}

fn encode_solid_large_png(
    width: u32,
    height: u32,
    color: [u8; 3],
) -> Result<Vec<u8>, Box<dyn Error>> {
    let row_len = usize::try_from(width)? * 3;
    let mut single_row = Vec::with_capacity(row_len);
    for _ in 0..width {
        single_row.extend_from_slice(&color);
    }

    let mut out = Vec::new();
    {
        let mut encoder = PngEncoder::new(&mut out, width, height);
        encoder.set_color(PngColorType::Rgb);
        encoder.set_depth(BitDepth::Eight);
        encoder.set_compression(Compression::Fastest);
        let mut writer = encoder.write_header()?;
        let mut stream_writer = writer.stream_writer()?;
        for _ in 0..height {
            std::io::Write::write_all(&mut stream_writer, &single_row)?;
        }
        stream_writer.finish()?;
    }
    Ok(out)
}

struct JpegEncodeOptions {
    color_type: JpegColorType,
    sampling: SamplingFactor,
    progressive: bool,
    restart_interval: u16,
    optimize_huffman: bool,
    exif_orientation: Option<ExifOrientation>,
}

impl Default for JpegEncodeOptions {
    fn default() -> Self {
        Self {
            color_type: JpegColorType::Rgb,
            sampling: SamplingFactor::F_2_2,
            progressive: false,
            restart_interval: 0,
            optimize_huffman: false,
            exif_orientation: None,
        }
    }
}

fn encode_jpeg_with_options(
    width: u16,
    height: u16,
    pixels: &[u8],
    options: &JpegEncodeOptions,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new(&mut out, 88);
    encoder.set_sampling_factor(options.sampling);
    encoder.set_progressive(options.progressive);
    encoder.set_restart_interval(options.restart_interval);
    encoder.set_optimized_huffman_tables(options.optimize_huffman);
    if let Some(orientation) = options.exif_orientation {
        encoder.add_app_segment(1, make_exif_app1_payload(orientation))?;
    }
    encoder.encode(pixels, width, height, options.color_type)?;
    Ok(out)
}

fn decode_jpeg_raw(bytes: &[u8]) -> Result<(u16, u16, Vec<u8>), Box<dyn Error>> {
    let mut decoder = JpegDecoder::new(Cursor::new(bytes));
    let pixels = decoder.decode()?;
    let info = decoder.info().ok_or("missing JPEG info after decode")?;
    Ok((info.width, info.height, pixels))
}

fn decode_png_raw(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), Box<dyn Error>> {
    let decoder = PngDecoder::new(Cursor::new(bytes));
    let mut reader = decoder.read_info()?;
    let buf_size = reader
        .output_buffer_size()
        .ok_or("missing PNG output buffer size")?;
    let mut buf = vec![0_u8; buf_size];
    let info = reader.next_frame(&mut buf)?;
    let valid = buf
        .get(..info.buffer_size())
        .ok_or("PNG buffer shorter than reported frame size")?;
    Ok((info.width, info.height, valid.to_vec()))
}

fn rotate_pixels_cw90(
    pixels: &[u8],
    width: usize,
    height: usize,
    bpp: usize,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let out_w = height;
    let out_h = width;
    let mut out = vec![0_u8; out_w * out_h * bpp];
    for dst_row in 0..out_h {
        for dst_col in 0..out_w {
            let src_col = dst_row;
            let src_row = height - 1 - dst_col;
            let src_off = (src_row * width + src_col) * bpp;
            let dst_off = (dst_row * out_w + dst_col) * bpp;
            let src_px = pixels
                .get(src_off..src_off + bpp)
                .ok_or("source pixel out of bounds")?;
            let dst_px = out
                .get_mut(dst_off..dst_off + bpp)
                .ok_or("destination pixel out of bounds")?;
            dst_px.copy_from_slice(src_px);
        }
    }
    Ok(out)
}

fn find_jpeg_sos_offset(bytes: &[u8]) -> Option<usize> {
    let mut idx = 2_usize;
    while idx + 1 < bytes.len() {
        if bytes.get(idx).copied() != Some(0xFF) {
            return None;
        }
        while bytes.get(idx).copied() == Some(0xFF) {
            idx += 1;
        }
        let marker = bytes.get(idx).copied()?;
        idx += 1;
        if marker == 0xDA {
            return Some(idx - 2);
        }
        if marker == 0xD9 {
            return None;
        }
        let hi = bytes.get(idx).copied()?;
        let lo = bytes.get(idx + 1).copied()?;
        let seg_len = usize::from(u16::from_be_bytes([hi, lo]));
        if seg_len < 2 {
            return None;
        }
        idx = idx.checked_add(seg_len)?;
    }
    None
}

fn assert_internal_temp_is_empty(root: &StorageRoot) -> TestResult {
    let temp_dir = root.internal_temp_dir();
    if temp_dir.exists() {
        let count = fs::read_dir(&temp_dir)?.count();
        assert_eq!(
            count, 0,
            "expected {INTERNAL_TEMP_DIR_NAME} to contain zero leftover files"
        );
    }
    Ok(())
}

fn build_synthetic_png_header_with_corrupt_idat(
    width: u32,
    height: u32,
    exif_orientation: ExifOrientation,
) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    bytes.extend_from_slice(&13_u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
    bytes.extend_from_slice(&0_u32.to_be_bytes());

    let exif_full = make_exif_app1_payload(exif_orientation);
    let tiff_slice = exif_full.get(6..).unwrap_or(&[]);
    let exif_len = u32::try_from(tiff_slice.len()).unwrap_or(0);
    bytes.extend_from_slice(&exif_len.to_be_bytes());
    bytes.extend_from_slice(b"eXIf");
    bytes.extend_from_slice(tiff_slice);
    bytes.extend_from_slice(&0_u32.to_be_bytes());

    bytes.extend_from_slice(&8_u32.to_be_bytes());
    bytes.extend_from_slice(b"IDAT");
    bytes.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x11, 0x22, 0x33]);
    bytes.extend_from_slice(&0_u32.to_be_bytes());

    bytes.extend_from_slice(&0_u32.to_be_bytes());
    bytes.extend_from_slice(b"IEND");
    bytes.extend_from_slice(&0_u32.to_be_bytes());
    bytes
}

#[test]
fn inspects_png_and_jpeg_headers_without_full_decode() -> TestResult {
    let temp_dir = TempTestDir::create("inspect-headers")?;
    let root = StorageRoot::new(temp_dir.path())?;
    let engine = ImageEngine::new();

    let huge_png_header_only =
        build_synthetic_png_header_with_corrupt_idat(12_000, 8_000, ExifOrientation::Rotate90Cw);
    let png_target = root.resolve_non_root("huge-header.png")?;
    root.atomic_write_bytes(&png_target, &huge_png_header_only)?;

    let png_meta = engine.inspect_image(&root, "huge-header.png")?;
    assert_eq!(png_meta.format, ImageFormat::Png);
    assert_eq!(png_meta.stored_width, 12_000);
    assert_eq!(png_meta.stored_height, 8_000);
    assert_eq!(png_meta.display_width, 8_000);
    assert_eq!(png_meta.display_height, 12_000);
    assert_eq!(png_meta.orientation, ExifOrientation::Rotate90Cw);
    assert_eq!(
        png_meta.file_size_bytes,
        u64::try_from(huge_png_header_only.len())?
    );

    let rgb = make_pattern_rgb(64, 48)?;
    let mut jpeg_with_truncated_scan = encode_jpeg_with_options(
        64,
        48,
        &rgb,
        &JpegEncodeOptions {
            exif_orientation: Some(ExifOrientation::Rotate270Cw),
            ..JpegEncodeOptions::default()
        },
    )?;
    let sos_offset = find_jpeg_sos_offset(&jpeg_with_truncated_scan)
        .ok_or("failed to locate SOS marker in encoded test JPEG")?;
    jpeg_with_truncated_scan.truncate(sos_offset + 2);
    jpeg_with_truncated_scan.extend_from_slice(&[0x00, 0x05, 0xAA, 0xBB, 0xCC]);

    let jpeg_target = root.resolve_non_root("header-only.JPG")?;
    root.atomic_write_bytes(&jpeg_target, &jpeg_with_truncated_scan)?;

    let jpeg_meta = engine.inspect_image(&root, "header-only.JPG")?;
    assert_eq!(jpeg_meta.format, ImageFormat::Jpeg);
    assert_eq!(jpeg_meta.stored_width, 64);
    assert_eq!(jpeg_meta.stored_height, 48);
    assert_eq!(jpeg_meta.display_width, 48);
    assert_eq!(jpeg_meta.display_height, 64);
    assert_eq!(jpeg_meta.orientation, ExifOrientation::Rotate270Cw);

    let stats = engine.cache_stats()?;
    assert_eq!(stats.entries, 0);
    Ok(())
}

#[test]
fn decodes_downsampled_preview_within_target_bounds_and_caches_with_lru_eviction() -> TestResult {
    let temp_dir = TempTestDir::create("preview-downsample-lru")?;
    let root = StorageRoot::new(temp_dir.path())?;

    let png_pixels = make_pattern_rgba(320, 160)?;
    let png_bytes = encode_png_bytes(320, 160, PngColorType::Rgba, &png_pixels)?;
    let png_path = root.resolve_non_root("wide.png")?;
    root.atomic_write_bytes(&png_path, &png_bytes)?;

    let jpeg_pixels = make_quadrant_rgb(128, 64)?;
    let jpeg_bytes = encode_jpeg_with_options(
        128,
        64,
        &jpeg_pixels,
        &JpegEncodeOptions {
            exif_orientation: Some(ExifOrientation::Rotate90Cw),
            ..JpegEncodeOptions::default()
        },
    )?;
    let jpeg_path = root.resolve_non_root("oriented.jpeg")?;
    root.atomic_write_bytes(&jpeg_path, &jpeg_bytes)?;

    let small_png_pixels = make_pattern_rgba(20, 12)?;
    let small_png_bytes = encode_png_bytes(20, 12, PngColorType::Rgba, &small_png_pixels)?;
    let small_png_path = root.resolve_non_root("tiny.png")?;
    root.atomic_write_bytes(&small_png_path, &small_png_bytes)?;

    let engine = ImageEngine::with_cache_budget(18_000);

    let png_preview = engine.decode_preview(&root, "wide.png", PreviewRequest::new(80, 80))?;
    assert_eq!(png_preview.width, 80);
    assert_eq!(png_preview.height, 40);
    assert_eq!(png_preview.source_width, 320);
    assert_eq!(png_preview.source_height, 160);
    assert_eq!(png_preview.format, ImageFormat::Png);
    assert_eq!(png_preview.rgba_bytes.len(), 80 * 40 * 4);

    let png_preview_hit = engine.decode_preview(&root, "wide.png", PreviewRequest::new(80, 80))?;
    assert_eq!(png_preview, png_preview_hit);
    let stats_after_hit = engine.cache_stats()?;
    assert_eq!(stats_after_hit.hits, 1);
    assert_eq!(stats_after_hit.misses, 1);
    assert!(stats_after_hit.used_bytes <= 18_000);

    let tiny_preview = engine.decode_preview(&root, "tiny.png", PreviewRequest::new(500, 500))?;
    assert_eq!(tiny_preview.width, 20);
    assert_eq!(tiny_preview.height, 12);

    let zero_clamped = engine.decode_preview(&root, "tiny.png", PreviewRequest::new(0, 0))?;
    assert_eq!(zero_clamped.width, 1);
    assert_eq!(zero_clamped.height, 1);

    let jpeg_preview =
        engine.decode_preview(&root, "oriented.jpeg", PreviewRequest::new(64, 64))?;
    assert_eq!(jpeg_preview.source_width, 64);
    assert_eq!(jpeg_preview.source_height, 128);
    assert_eq!(jpeg_preview.width, 32);
    assert_eq!(jpeg_preview.height, 64);
    assert_eq!(jpeg_preview.format, ImageFormat::Jpeg);
    assert_eq!(jpeg_preview.rgba_bytes.len(), 32 * 64 * 4);

    let top_left = jpeg_preview
        .rgba_bytes
        .get(0..4)
        .ok_or("missing top-left preview pixel")?;
    let top_right_off = (31_usize) * 4;
    let top_right = jpeg_preview
        .rgba_bytes
        .get(top_right_off..top_right_off + 4)
        .ok_or("missing top-right preview pixel")?;
    let &[left_red, left_green, left_blue, left_alpha] = top_left else {
        return Err("unexpected top-left pixel slice".into());
    };
    let &[right_red, right_green, right_blue, right_alpha] = top_right else {
        return Err("unexpected top-right pixel slice".into());
    };
    assert_eq!(left_alpha, 255);
    assert_eq!(right_alpha, 255);
    assert!(left_blue > 160 && left_red < 90 && left_green < 90);
    assert!(right_red > 160 && right_green < 90 && right_blue < 90);

    let stats_after_eviction = engine.cache_stats()?;
    assert!(stats_after_eviction.evictions >= 1);
    assert!(stats_after_eviction.used_bytes <= 18_000);

    let mut lru = ImagePreviewCache::new(200);
    let make_dummy = |fill: u8| ImagePreview {
        width: 5,
        height: 5,
        rgba_bytes: vec![fill; 100],
        source_width: 5,
        source_height: 5,
        format: ImageFormat::Png,
        revision: 1,
    };
    let key_a = PreviewCacheKey::new("a.png", 5, 5, 1);
    let key_b = PreviewCacheKey::new("b.png", 5, 5, 1);
    let key_c = PreviewCacheKey::new("c.png", 5, 5, 1);

    assert!(lru.insert(key_a.clone(), make_dummy(1)));
    assert!(lru.insert(key_b.clone(), make_dummy(2)));
    assert!(lru.get(&key_a).is_some());
    assert!(lru.insert(key_c.clone(), make_dummy(3)));
    assert!(lru.get(&key_a).is_some());
    assert!(lru.get(&key_b).is_none());
    assert!(lru.get(&key_c).is_some());
    assert_eq!(lru.used_bytes(), 200);
    assert_eq!(lru.stats().evictions, 1);

    Ok(())
}

fn assert_jpeg_four_rotations_lossless(
    root: &StorageRoot,
    engine: &ImageEngine,
    name: &str,
    width: u16,
    height: u16,
    initial_bytes: &[u8],
) -> TestResult {
    let target = root.resolve_non_root(name)?;
    root.atomic_write_bytes(&target, initial_bytes)?;
    let (orig_w, orig_h, orig_pixels) = decode_jpeg_raw(initial_bytes)?;
    assert_eq!((orig_w, orig_h), (width, height));

    let bpp = orig_pixels.len() / (usize::from(width) * usize::from(height));
    let expected_after_one_cw =
        rotate_pixels_cw90(&orig_pixels, usize::from(width), usize::from(height), bpp)?;

    for step in 1..=4_u32 {
        let report = engine.rotate_image(root, name, RotationDirection::Right90)?;
        assert_eq!(report.format, ImageFormat::Jpeg);
        assert_eq!(
            report.jpeg_rotation_mode,
            Some(JpegRotationMode::LosslessDct)
        );
        assert_eq!(report.orientation, ExifOrientation::Normal);

        let (expected_w, expected_h) = if step % 2 == 1 {
            (u32::from(height), u32::from(width))
        } else {
            (u32::from(width), u32::from(height))
        };
        assert_eq!((report.width, report.height), (expected_w, expected_h));

        if step == 1 {
            let on_disk = fs::read(target.resolved_path())?;
            let (rot_w, rot_h, rot_pixels) = decode_jpeg_raw(&on_disk)?;
            assert_eq!((rot_w, rot_h), (height, width));
            let max_diff = rot_pixels
                .iter()
                .zip(&expected_after_one_cw)
                .map(|(&a, &b)| a.abs_diff(b))
                .max()
                .unwrap_or(255);
            let max_allowed = if bpp == 1 { 1 } else { 4 };
            assert!(
                max_diff <= max_allowed,
                "expected lossless 90-degree DCT rotation for {name} within IDCT transpose rounding tolerance ({max_allowed}), got max_diff={max_diff}"
            );
        }
    }

    let final_bytes = fs::read(target.resolved_path())?;
    let (final_w, final_h, final_pixels) = decode_jpeg_raw(&final_bytes)?;
    assert_eq!((final_w, final_h), (width, height));
    assert_eq!(
        final_pixels, orig_pixels,
        "4x Right90 lossless DCT rotations on {name} must preserve exact pixels"
    );

    for _ in 0..4 {
        let report = engine.rotate_image(root, name, RotationDirection::Left90)?;
        assert_eq!(
            report.jpeg_rotation_mode,
            Some(JpegRotationMode::LosslessDct)
        );
    }
    let after_four_left = fs::read(target.resolved_path())?;
    let (_, _, left_pixels) = decode_jpeg_raw(&after_four_left)?;
    assert_eq!(
        left_pixels, orig_pixels,
        "4x Left90 lossless DCT rotations on {name} must preserve exact pixels"
    );
    Ok(())
}

#[test]
fn jpeg_four_ninety_degree_rotations_preserve_exact_dct_pixels_losslessly() -> TestResult {
    let temp_dir = TempTestDir::create("jpeg-four-rotations")?;
    let root = StorageRoot::new(temp_dir.path())?;
    let engine = ImageEngine::new();

    let rgb_64x48 = make_pattern_rgb(64, 48)?;
    let gray_48x32 = make_pattern_gray(48, 32)?;

    let cases: [(&str, u16, u16, Vec<u8>); 5] = [
        (
            "photo-420.jpg",
            64,
            48,
            encode_jpeg_with_options(64, 48, &rgb_64x48, &JpegEncodeOptions::default())?,
        ),
        (
            "photo-422-dri.jpeg",
            64,
            48,
            encode_jpeg_with_options(
                64,
                48,
                &rgb_64x48,
                &JpegEncodeOptions {
                    sampling: SamplingFactor::F_2_1,
                    restart_interval: 2,
                    ..JpegEncodeOptions::default()
                },
            )?,
        ),
        (
            "photo-444-opt.jpg",
            64,
            48,
            encode_jpeg_with_options(
                64,
                48,
                &rgb_64x48,
                &JpegEncodeOptions {
                    sampling: SamplingFactor::F_1_1,
                    optimize_huffman: true,
                    ..JpegEncodeOptions::default()
                },
            )?,
        ),
        (
            "photo-gray-dri.jpg",
            48,
            32,
            encode_jpeg_with_options(
                48,
                32,
                &gray_48x32,
                &JpegEncodeOptions {
                    color_type: JpegColorType::Luma,
                    sampling: SamplingFactor::F_1_1,
                    restart_interval: 3,
                    ..JpegEncodeOptions::default()
                },
            )?,
        ),
        (
            "photo-420-opt.jpg",
            64,
            48,
            encode_jpeg_with_options(
                64,
                48,
                &rgb_64x48,
                &JpegEncodeOptions {
                    optimize_huffman: true,
                    ..JpegEncodeOptions::default()
                },
            )?,
        ),
    ];

    for (name, width, height, initial_bytes) in cases {
        assert_jpeg_four_rotations_lossless(&root, &engine, name, width, height, &initial_bytes)?;
    }

    assert_internal_temp_is_empty(&root)?;
    Ok(())
}

fn assert_exif_fallback_and_progressive_rotations(
    root: &StorageRoot,
    engine: &ImageEngine,
    rgb_64x48: &[u8],
) -> TestResult {
    let non_mcu_rgb = make_pattern_rgb(50, 35)?;
    let non_mcu_bytes =
        encode_jpeg_with_options(50, 35, &non_mcu_rgb, &JpegEncodeOptions::default())?;
    let non_mcu_target = root.resolve_non_root("non-mcu.jpg")?;
    root.atomic_write_bytes(&non_mcu_target, &non_mcu_bytes)?;
    let orig_non_mcu_sos =
        find_jpeg_sos_offset(&non_mcu_bytes).ok_or("missing SOS in non-MCU JPEG")?;
    let orig_non_mcu_scan = non_mcu_bytes
        .get(orig_non_mcu_sos..)
        .ok_or("missing scan slice in non-MCU JPEG")?;

    let non_mcu_rot = engine.rotate_image(root, "non-mcu.jpg", RotationDirection::Right90)?;
    assert_eq!(
        non_mcu_rot.jpeg_rotation_mode,
        Some(JpegRotationMode::LosslessExifOrientation)
    );
    assert_eq!(non_mcu_rot.orientation, ExifOrientation::Rotate90Cw);
    assert_eq!((non_mcu_rot.width, non_mcu_rot.height), (35, 50));

    let after_exif_bytes = fs::read(non_mcu_target.resolved_path())?;
    let after_exif_sos =
        find_jpeg_sos_offset(&after_exif_bytes).ok_or("missing SOS after EXIF rotation")?;
    let after_exif_scan = after_exif_bytes
        .get(after_exif_sos..)
        .ok_or("missing scan slice after EXIF rotation")?;
    assert_eq!(after_exif_scan, orig_non_mcu_scan);

    let non_mcu_back = engine.rotate_image(root, "non-mcu.jpg", RotationDirection::Left90)?;
    assert_eq!(
        non_mcu_back.jpeg_rotation_mode,
        Some(JpegRotationMode::LosslessExifOrientation)
    );
    assert_eq!(non_mcu_back.orientation, ExifOrientation::Normal);
    assert_eq!((non_mcu_back.width, non_mcu_back.height), (50, 35));

    let progressive_bytes = encode_jpeg_with_options(
        64,
        48,
        rgb_64x48,
        &JpegEncodeOptions {
            progressive: true,
            ..JpegEncodeOptions::default()
        },
    )?;
    let progressive_target = root.resolve_non_root("progressive.jpeg")?;
    root.atomic_write_bytes(&progressive_target, &progressive_bytes)?;
    let prog_report = engine.rotate_image(root, "progressive.jpeg", RotationDirection::Left90)?;
    assert_eq!(
        prog_report.jpeg_rotation_mode,
        Some(JpegRotationMode::LosslessExifOrientation)
    );
    assert_eq!(prog_report.orientation, ExifOrientation::Rotate270Cw);
    assert_eq!((prog_report.width, prog_report.height), (48, 64));
    Ok(())
}

#[test]
fn jpeg_rotate_left_then_right_is_bit_for_bit_reversible_and_atomic() -> TestResult {
    let temp_dir = TempTestDir::create("jpeg-left-right-reversible")?;
    let root = StorageRoot::new(temp_dir.path())?;
    let engine = ImageEngine::new();

    let rgb_64x48 = make_pattern_rgb(64, 48)?;
    let baseline_bytes =
        encode_jpeg_with_options(64, 48, &rgb_64x48, &JpegEncodeOptions::default())?;
    let baseline_target = root.resolve_non_root("reversible.jpg")?;
    root.atomic_write_bytes(&baseline_target, &baseline_bytes)?;
    let (_, _, baseline_pixels) = decode_jpeg_raw(&baseline_bytes)?;

    let left_report = engine.rotate_image(&root, "reversible.jpg", RotationDirection::Left90)?;
    assert_eq!(
        left_report.jpeg_rotation_mode,
        Some(JpegRotationMode::LosslessDct)
    );
    assert_eq!((left_report.width, left_report.height), (48, 64));

    let right_report = engine.rotate_image(&root, "reversible.jpg", RotationDirection::Right90)?;
    assert_eq!(
        right_report.jpeg_rotation_mode,
        Some(JpegRotationMode::LosslessDct)
    );
    assert_eq!((right_report.width, right_report.height), (64, 48));

    let restored_bytes = fs::read(baseline_target.resolved_path())?;
    let (restored_w, restored_h, restored_pixels) = decode_jpeg_raw(&restored_bytes)?;
    assert_eq!((restored_w, restored_h), (64, 48));
    assert_eq!(restored_pixels, baseline_pixels);

    let oriented_bytes = encode_jpeg_with_options(
        64,
        48,
        &rgb_64x48,
        &JpegEncodeOptions {
            sampling: SamplingFactor::F_1_1,
            exif_orientation: Some(ExifOrientation::Rotate90Cw),
            ..JpegEncodeOptions::default()
        },
    )?;
    let oriented_target = root.resolve_non_root("exif-oriented.jpg")?;
    root.atomic_write_bytes(&oriented_target, &oriented_bytes)?;
    let initial_oriented_preview =
        engine.decode_preview(&root, "exif-oriented.jpg", PreviewRequest::new(64, 64))?;
    assert_eq!(
        (
            initial_oriented_preview.width,
            initial_oriented_preview.height
        ),
        (48, 64)
    );

    let normalized_right =
        engine.rotate_image(&root, "exif-oriented.jpg", RotationDirection::Right90)?;
    assert_eq!(
        normalized_right.jpeg_rotation_mode,
        Some(JpegRotationMode::LosslessDct)
    );
    assert_eq!(normalized_right.orientation, ExifOrientation::Normal);
    assert_eq!((normalized_right.width, normalized_right.height), (64, 48));

    let normalized_back =
        engine.rotate_image(&root, "exif-oriented.jpg", RotationDirection::Left90)?;
    assert_eq!(
        normalized_back.jpeg_rotation_mode,
        Some(JpegRotationMode::LosslessDct)
    );
    assert_eq!(normalized_back.orientation, ExifOrientation::Normal);
    assert_eq!((normalized_back.width, normalized_back.height), (48, 64));
    let restored_oriented_preview =
        engine.decode_preview(&root, "exif-oriented.jpg", PreviewRequest::new(64, 64))?;
    let baked_max_diff = restored_oriented_preview
        .rgba_bytes
        .iter()
        .zip(&initial_oriented_preview.rgba_bytes)
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap_or(255);
    assert!(
        baked_max_diff <= 4,
        "expected EXIF-normalized DCT rotation to match initial oriented preview within IDCT transpose rounding tolerance, got {baked_max_diff}"
    );
    let _ = engine.rotate_image(&root, "exif-oriented.jpg", RotationDirection::Right90)?;
    let _ = engine.rotate_image(&root, "exif-oriented.jpg", RotationDirection::Left90)?;
    let second_cycle_preview =
        engine.decode_preview(&root, "exif-oriented.jpg", PreviewRequest::new(64, 64))?;
    assert_eq!(
        second_cycle_preview.rgba_bytes,
        restored_oriented_preview.rgba_bytes
    );

    assert_exif_fallback_and_progressive_rotations(&root, &engine, &rgb_64x48)?;
    assert_internal_temp_is_empty(&root)?;
    Ok(())
}

#[test]
fn png_rotate_left_and_right_preserves_exact_pixels_and_auto_saves_atomically() -> TestResult {
    let temp_dir = TempTestDir::create("png-rotate-atomic")?;
    let root = StorageRoot::new(temp_dir.path())?;
    let engine = ImageEngine::new();

    let rgba_pixels = make_pattern_rgba(37, 23)?;
    let png_bytes = encode_png_bytes(37, 23, PngColorType::Rgba, &rgba_pixels)?;
    let target = root.resolve_non_root("sprite.png")?;
    root.atomic_write_bytes(&target, &png_bytes)?;

    let expected_cw90 = rotate_pixels_cw90(&rgba_pixels, 37, 23, 4)?;
    let right_report = engine.rotate_image(&root, "sprite.png", RotationDirection::Right90)?;
    assert_eq!(right_report.format, ImageFormat::Png);
    assert_eq!(right_report.jpeg_rotation_mode, None);
    assert_eq!((right_report.width, right_report.height), (23, 37));
    assert_eq!(right_report.orientation, ExifOrientation::Normal);
    let change_event = right_report.change_event();
    assert_eq!(change_event.relative_path, "sprite.png");
    assert_eq!((change_event.width, change_event.height), (23, 37));
    assert_eq!(change_event.revision, right_report.revision);

    let after_right_bytes = fs::read(target.resolved_path())?;
    let (rw, rh, after_right_pixels) = decode_png_raw(&after_right_bytes)?;
    assert_eq!((rw, rh), (23, 37));
    assert_eq!(after_right_pixels, expected_cw90);

    let left_report = engine.rotate_image(&root, "sprite.png", RotationDirection::Left90)?;
    assert_eq!((left_report.width, left_report.height), (37, 23));
    assert_ne!(left_report.revision, right_report.revision);

    let restored_bytes = fs::read(target.resolved_path())?;
    let (w, h, restored_pixels) = decode_png_raw(&restored_bytes)?;
    assert_eq!((w, h), (37, 23));
    assert_eq!(restored_pixels, rgba_pixels);

    for _ in 0..4 {
        let _ = engine.rotate_image(&root, "sprite.png", RotationDirection::Left90)?;
    }
    let after_four_left = fs::read(target.resolved_path())?;
    let (fw, fh, four_left_pixels) = decode_png_raw(&after_four_left)?;
    assert_eq!((fw, fh), (37, 23));
    assert_eq!(four_left_pixels, rgba_pixels);

    assert_internal_temp_is_empty(&root)?;
    Ok(())
}

#[test]
fn rotation_invalidates_preview_cache_for_rotated_image() -> TestResult {
    let temp_dir = TempTestDir::create("rotation-cache-invalidation")?;
    let root = StorageRoot::new(temp_dir.path())?;
    let engine = ImageEngine::new();

    let jpeg_pixels = make_quadrant_rgb(64, 32)?;
    let jpeg_bytes = encode_jpeg_with_options(
        64,
        32,
        &jpeg_pixels,
        &JpegEncodeOptions {
            sampling: SamplingFactor::F_1_1,
            ..JpegEncodeOptions::default()
        },
    )?;
    let jpeg_path = root.resolve_non_root("album/photo.jpg")?;
    root.create_directory("album")?;
    root.atomic_write_bytes(&jpeg_path, &jpeg_bytes)?;

    let png_pixels = make_pattern_rgba(40, 20)?;
    let png_bytes = encode_png_bytes(40, 20, PngColorType::Rgba, &png_pixels)?;
    let png_path = root.resolve_non_root("album/keep.png")?;
    root.atomic_write_bytes(&png_path, &png_bytes)?;

    let preview_large =
        engine.decode_preview(&root, "album/photo.jpg", PreviewRequest::new(64, 64))?;
    let preview_small =
        engine.decode_preview(&root, "album/photo.jpg", PreviewRequest::new(32, 32))?;
    let keep_preview =
        engine.decode_preview(&root, "album/keep.png", PreviewRequest::new(40, 40))?;
    assert_eq!((preview_large.width, preview_large.height), (64, 32));
    assert_eq!((preview_small.width, preview_small.height), (32, 16));
    assert_eq!(engine.cache_stats()?.entries, 3);

    let report = engine.rotate_image(&root, "album/photo.jpg", RotationDirection::Right90)?;
    assert_eq!(report.invalidated_cache_entries, 2);
    assert_ne!(report.revision, preview_large.revision);
    assert_eq!(engine.cache_stats()?.entries, 1);

    let hits_before_keep = engine.cache_stats()?.hits;
    let keep_hit = engine.decode_preview(&root, "album/keep.png", PreviewRequest::new(40, 40))?;
    assert_eq!(keep_hit, keep_preview);
    assert_eq!(engine.cache_stats()?.hits, hits_before_keep + 1);

    let rotated_preview =
        engine.decode_preview(&root, "album/photo.jpg", PreviewRequest::new(64, 64))?;
    assert_eq!((rotated_preview.width, rotated_preview.height), (32, 64));
    assert_eq!(rotated_preview.revision, report.revision);
    assert_ne!(rotated_preview.rgba_bytes, preview_large.rgba_bytes);

    let removed = engine.invalidate_path("album/keep.png")?;
    assert_eq!(removed, 1);
    Ok(())
}

#[test]
fn rejects_unsupported_formats_corrupt_files_and_oversized_png_rotation() -> TestResult {
    let temp_dir = TempTestDir::create("reject-invalid-and-oversized")?;
    let root = StorageRoot::new(temp_dir.path())?;
    let engine = ImageEngine::new();

    let text_path = root.resolve_non_root("notes.txt")?;
    root.atomic_write_bytes(&text_path, b"hello world")?;
    assert!(matches!(
        engine.inspect_image(&root, "notes.txt"),
        Err(ZeexError::UnsupportedImageFormat { .. })
    ));
    assert!(matches!(
        engine.rotate_image(&root, "notes.txt", RotationDirection::Right90),
        Err(ZeexError::UnsupportedImageFormat { .. })
    ));

    let bmp_path = root.resolve_non_root("image.bmp")?;
    root.atomic_write_bytes(&bmp_path, b"BM\x00\x00\x00\x00")?;
    assert!(matches!(
        engine.decode_preview(&root, "image.bmp", PreviewRequest::new(64, 64)),
        Err(ZeexError::UnsupportedImageFormat { .. })
    ));

    let truncated_webp_path = root.resolve_non_root("truncated.webp")?;
    root.atomic_write_bytes(&truncated_webp_path, b"RIFF\x00\x00\x00\x00WEBP")?;
    assert!(matches!(
        engine.decode_preview(&root, "truncated.webp", PreviewRequest::new(64, 64)),
        Err(ZeexError::InvalidImageData { .. })
    ));

    assert!(matches!(
        engine.inspect_image(&root, "../escape.png"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        engine.inspect_image(&root, "missing.png"),
        Err(ZeexError::NotFound { .. })
    ));
    root.create_directory("folder.png")?;
    assert!(matches!(
        engine.inspect_image(&root, "folder.png"),
        Err(ZeexError::InvalidPath { .. })
    ));

    let corrupt_png_bytes = b"\x89PNG\r\n\x1a\nnot-a-valid-ihdr-chunk";
    let corrupt_png_path = root.resolve_non_root("corrupt.png")?;
    root.atomic_write_bytes(&corrupt_png_path, corrupt_png_bytes)?;
    assert!(matches!(
        engine.inspect_image(&root, "corrupt.png"),
        Err(ZeexError::InvalidImageData { .. })
    ));
    assert!(matches!(
        engine.rotate_image(&root, "corrupt.png", RotationDirection::Left90),
        Err(ZeexError::InvalidImageData { .. })
    ));
    assert_eq!(
        fs::read(corrupt_png_path.resolved_path())?,
        corrupt_png_bytes
    );

    let corrupt_jpeg_bytes = b"\xFF\xD8\xFF\xC0\x00\x02\x00";
    let corrupt_jpeg_path = root.resolve_non_root("corrupt.jpg")?;
    root.atomic_write_bytes(&corrupt_jpeg_path, corrupt_jpeg_bytes)?;
    assert!(matches!(
        engine.inspect_image(&root, "corrupt.jpg"),
        Err(ZeexError::InvalidImageData { .. })
    ));
    assert!(matches!(
        engine.rotate_image(&root, "corrupt.jpg", RotationDirection::Right90),
        Err(ZeexError::InvalidImageData { .. })
    ));
    assert_eq!(
        fs::read(corrupt_jpeg_path.resolved_path())?,
        corrupt_jpeg_bytes
    );

    let huge_png_bytes = encode_solid_large_png(5_000, 5_000, [42, 128, 210])?;
    let huge_png_path = root.resolve_non_root("oversized.png")?;
    root.atomic_write_bytes(&huge_png_path, &huge_png_bytes)?;

    let huge_meta = engine.inspect_image(&root, "oversized.png")?;
    assert_eq!(
        (huge_meta.display_width, huge_meta.display_height),
        (5_000, 5_000)
    );

    let huge_preview =
        engine.decode_preview(&root, "oversized.png", PreviewRequest::new(128, 128))?;
    assert_eq!((huge_preview.width, huge_preview.height), (128, 128));
    assert_eq!(huge_preview.rgba_bytes.len(), 128 * 128 * 4);
    assert_eq!(
        huge_preview.rgba_bytes.get(0..4),
        Some([42, 128, 210, 255].as_slice())
    );

    let rotate_err = engine.rotate_image(&root, "oversized.png", RotationDirection::Right90);
    assert!(matches!(
        rotate_err,
        Err(ZeexError::ImageMemoryLimitExceeded { .. })
    ));
    assert_eq!(fs::read(huge_png_path.resolved_path())?, huge_png_bytes);

    assert_internal_temp_is_empty(&root)?;
    Ok(())
}

fn create_escape_dir_link(link_path: &Path, target_dir: &Path) -> Result<(), Box<dyn Error>> {
    #[cfg(windows)]
    {
        let output = process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link_path)
            .arg(target_dir)
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("failed to create NTFS junction: {stderr}").into());
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(target_dir, link_path)?;
        Ok(())
    }
}

struct RemoveEscapeLinkOnDrop(PathBuf);

impl Drop for RemoveEscapeLinkOnDrop {
    fn drop(&mut self) {
        if fs::remove_dir(&self.0).is_err() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

#[test]
fn image_inspect_preview_and_rotate_reject_symlink_and_junction_escapes() -> TestResult {
    let temp_dir = TempTestDir::create("image-handle-confinement")?;
    let storage_dir = temp_dir.path().join("storage");
    let outside_dir = temp_dir.path().join("outside");
    fs::create_dir_all(&storage_dir)?;
    fs::create_dir_all(&outside_dir)?;

    let png_pixels = make_pattern_rgba(32, 16)?;
    let outside_png = encode_png_bytes(32, 16, PngColorType::Rgba, &png_pixels)?;
    fs::write(outside_dir.join("photo.png"), &outside_png)?;

    let jpeg_pixels = make_pattern_rgb(32, 16)?;
    let outside_jpeg =
        encode_jpeg_with_options(32, 16, &jpeg_pixels, &JpegEncodeOptions::default())?;
    fs::write(outside_dir.join("photo.jpg"), &outside_jpeg)?;

    let album_link = storage_dir.join("album");
    create_escape_dir_link(&album_link, &outside_dir)?;
    let _link_guard = RemoveEscapeLinkOnDrop(album_link);

    let root = StorageRoot::new(&storage_dir)?;
    let engine = ImageEngine::new();

    for candidate in ["album/photo.png", "album/photo.jpg"] {
        assert!(matches!(
            engine.inspect_image(&root, candidate),
            Err(ZeexError::InvalidPath { .. })
        ));
        assert!(matches!(
            engine.decode_preview(&root, candidate, PreviewRequest::new(16, 16)),
            Err(ZeexError::InvalidPath { .. })
        ));
        assert!(matches!(
            engine.rotate_image(&root, candidate, RotationDirection::Right90),
            Err(ZeexError::InvalidPath { .. })
        ));
    }

    assert_eq!(fs::read(outside_dir.join("photo.png"))?, outside_png);
    assert_eq!(fs::read(outside_dir.join("photo.jpg"))?, outside_jpeg);
    assert_internal_temp_is_empty(&root)?;
    Ok(())
}

#[test]
fn inspects_and_previews_read_only_image_while_rejecting_rotation() -> TestResult {
    let temp_dir = TempTestDir::create("readonly-image")?;
    let root = StorageRoot::new(temp_dir.path())?;
    let engine = ImageEngine::new();

    let png_pixels = make_pattern_rgba(24, 12)?;
    let png_bytes = encode_png_bytes(24, 12, PngColorType::Rgba, &png_pixels)?;
    let jpeg_pixels = make_pattern_rgb(32, 16)?;
    let jpeg_bytes = encode_jpeg_with_options(32, 16, &jpeg_pixels, &JpegEncodeOptions::default())?;
    fs::create_dir_all(root.internal_temp_dir())?;
    fs::write(root.internal_temp_dir().join("sample.png"), &png_bytes)?;
    fs::write(root.internal_temp_dir().join("sample.jpg"), &jpeg_bytes)?;

    let meta = engine.inspect_image(&root, ".zeex-temp/sample.png")?;
    assert!(meta.readonly);
    assert_eq!(meta.protection, zeex_core::PathProtection::InternalReadOnly);
    let preview =
        engine.decode_preview(&root, ".zeex-temp/sample.png", PreviewRequest::new(24, 24))?;
    assert_eq!((preview.width, preview.height), (24, 12));
    assert!(matches!(
        engine.rotate_image(&root, ".zeex-temp/sample.png", RotationDirection::Right90),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    assert_eq!(
        fs::read(root.internal_temp_dir().join("sample.png"))?,
        png_bytes
    );

    let jpg_meta = engine.inspect_image(&root, ".zeex-temp/sample.jpg")?;
    assert!(jpg_meta.readonly);
    assert_eq!(
        jpg_meta.protection,
        zeex_core::PathProtection::InternalReadOnly
    );
    let jpg_preview =
        engine.decode_preview(&root, ".zeex-temp/sample.jpg", PreviewRequest::new(32, 32))?;
    assert_eq!((jpg_preview.width, jpg_preview.height), (32, 16));
    assert!(matches!(
        engine.rotate_image(&root, ".zeex-temp/sample.jpg", RotationDirection::Right90),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    assert_eq!(
        fs::read(root.internal_temp_dir().join("sample.jpg"))?,
        jpeg_bytes
    );

    let locked_target = root.resolve_non_root("locked.jpg")?;
    root.atomic_write_bytes(&locked_target, &jpeg_bytes)?;
    let orig_perms = fs::metadata(locked_target.resolved_path())?.permissions();
    let mut ro_perms = orig_perms.clone();
    ro_perms.set_readonly(true);
    fs::set_permissions(locked_target.resolved_path(), ro_perms)?;

    let locked_result = (|| -> TestResult {
        let locked_meta = engine.inspect_image(&root, "locked.jpg")?;
        assert!(locked_meta.readonly);
        assert_eq!(
            locked_meta.protection,
            zeex_core::PathProtection::SystemReadOnly
        );
        let locked_preview =
            engine.decode_preview(&root, "locked.jpg", PreviewRequest::new(32, 32))?;
        assert_eq!((locked_preview.width, locked_preview.height), (32, 16));
        assert!(matches!(
            engine.rotate_image(&root, "locked.jpg", RotationDirection::Left90),
            Err(ZeexError::ReadOnlyPath { .. })
        ));
        assert_eq!(fs::read(locked_target.resolved_path())?, jpeg_bytes);
        Ok(())
    })();

    let _ = fs::set_permissions(locked_target.resolved_path(), orig_perms);
    locked_result
}

fn write_volume_album_jpeg(
    dir: &Path,
    width: u16,
    height: u16,
    pixels: &[u8],
) -> Result<(StorageRoot, Vec<u8>), Box<dyn Error>> {
    fs::create_dir_all(dir)?;
    let root = StorageRoot::new(dir)?;
    root.create_directory("album")?;
    let bytes = encode_jpeg_with_options(
        width,
        height,
        pixels,
        &JpegEncodeOptions {
            sampling: SamplingFactor::F_1_1,
            ..JpegEncodeOptions::default()
        },
    )?;
    let target = root.resolve_non_root("album/photo.jpg")?;
    root.atomic_write_bytes(&target, &bytes)?;
    Ok((root, bytes))
}

#[test]
fn previews_and_invalidation_stay_isolated_across_volumes_for_identical_paths() -> TestResult {
    let temp_dir = TempTestDir::create("volume-image-isolation")?;
    let primary_rgb = make_quadrant_rgb(64, 32)?;
    let sd_rgb = make_pattern_rgb(32, 48)?;
    let (primary_root, _) =
        write_volume_album_jpeg(&temp_dir.path().join("primary"), 64, 32, &primary_rgb)?;
    let (sd_root, sd_jpg) = write_volume_album_jpeg(&temp_dir.path().join("sd"), 32, 48, &sd_rgb)?;
    let sd_target = sd_root.resolve_non_root("album/photo.jpg")?;

    let primary_vol = VolumeId::primary();
    let sd_vol = VolumeId::new("sd-card")?;
    let engine = ImageEngine::new();
    let req = PreviewRequest::new(64, 64);

    let p_meta = engine.inspect_image_in_volume(&primary_vol, &primary_root, "album/photo.jpg")?;
    let s_meta = engine.inspect_image_in_volume(&sd_vol, &sd_root, "album/photo.jpg")?;
    assert_eq!((p_meta.display_width, p_meta.display_height), (64, 32));
    assert_eq!((s_meta.display_width, s_meta.display_height), (32, 48));

    let (p_preview, p_hit0) = engine.decode_preview_with_cache_status_for_volume(
        &primary_vol,
        &primary_root,
        "album/photo.jpg",
        req,
    )?;
    let (s_preview, s_hit0) = engine.decode_preview_with_cache_status_for_volume(
        &sd_vol,
        &sd_root,
        "album/photo.jpg",
        req,
    )?;
    assert!(!p_hit0 && !s_hit0);
    assert_ne!(p_preview.rgba_bytes, s_preview.rgba_bytes);
    assert_eq!(engine.cache_stats()?.entries, 2);

    let (p_cached, p_hit1) = engine.decode_preview_with_cache_status_for_volume(
        &primary_vol,
        &primary_root,
        "album/photo.jpg",
        req,
    )?;
    let (s_cached, s_hit1) = engine.decode_preview_with_cache_status_for_volume(
        &sd_vol,
        &sd_root,
        "album/photo.jpg",
        req,
    )?;
    assert!(p_hit1 && s_hit1);
    assert_eq!((p_cached, s_cached), (p_preview, s_preview.clone()));

    let rot = engine.rotate_image_for_volume(
        &primary_vol,
        &primary_root,
        "album/photo.jpg",
        RotationDirection::Right90,
    )?;
    assert_eq!(rot.invalidated_cache_entries, 1);
    assert_eq!((rot.width, rot.height), (32, 64));
    assert_eq!(engine.cache_stats()?.entries, 1);

    let (s_still_cached, s_hit2) = engine.decode_preview_with_cache_status_for_volume(
        &sd_vol,
        &sd_root,
        "album/photo.jpg",
        req,
    )?;
    assert!(s_hit2 && s_still_cached == s_preview);
    assert_eq!(fs::read(sd_target.resolved_path())?, sd_jpg);

    let (p_rotated, p_hit2) = engine.decode_preview_with_cache_status_for_volume(
        &primary_vol,
        &primary_root,
        "album/photo.jpg",
        req,
    )?;
    assert!(!p_hit2);
    assert_eq!((p_rotated.width, p_rotated.height), (32, 64));

    assert_eq!(
        engine.invalidate_path_or_prefix_in_volume(&sd_vol, "album")?,
        1
    );
    let (_, p_hit3) = engine.decode_preview_with_cache_status_for_volume(
        &primary_vol,
        &primary_root,
        "album/photo.jpg",
        req,
    )?;
    let (_, s_hit3) = engine.decode_preview_with_cache_status_for_volume(
        &sd_vol,
        &sd_root,
        "album/photo.jpg",
        req,
    )?;
    assert!(p_hit3 && !s_hit3);

    assert_eq!(engine.invalidate_volume(&primary_vol)?, 1);
    let (_, s_hit4) = engine.decode_preview_with_cache_status_for_volume(
        &sd_vol,
        &sd_root,
        "album/photo.jpg",
        req,
    )?;
    assert!(s_hit4);
    Ok(())
}

#[test]
fn tight_dct_memory_budget_falls_back_to_reversible_exif_orientation() -> TestResult {
    let temp_dir = TempTestDir::create("dct-budget-fallback")?;
    let root = StorageRoot::new(temp_dir.path())?;
    let engine = ImageEngine::with_config(ImageEngineConfig {
        max_jpeg_dct_rotation_memory_bytes: 128,
        ..ImageEngineConfig::default()
    });

    let rgb = make_pattern_rgb(64, 48)?;
    let initial = encode_jpeg_with_options(64, 48, &rgb, &JpegEncodeOptions::default())?;
    let target = root.resolve_non_root("budget.jpg")?;
    root.atomic_write_bytes(&target, &initial)?;

    let orig_sos = find_jpeg_sos_offset(&initial).ok_or("missing SOS")?;
    let orig_scan = initial.get(orig_sos..).ok_or("missing scan slice")?;

    let mut last_orient = ExifOrientation::Normal;
    for _ in 0..4 {
        let rep = engine.rotate_image(&root, "budget.jpg", RotationDirection::Right90)?;
        assert_eq!(
            rep.jpeg_rotation_mode,
            Some(JpegRotationMode::LosslessExifOrientation)
        );
        last_orient = rep.orientation;
    }
    assert_eq!(last_orient, ExifOrientation::Normal);

    let after = fs::read(target.resolved_path())?;
    let after_sos = find_jpeg_sos_offset(&after).ok_or("missing SOS after fallback")?;
    assert_eq!(after.get(after_sos..), Some(orig_scan));
    assert_internal_temp_is_empty(&root)?;
    Ok(())
}
