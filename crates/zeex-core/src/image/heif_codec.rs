use std::io::{BufReader, Read, Seek, SeekFrom};

use heifer::{Error as HeiferError, FileKind, Options, PreviewOptions, ReadError};

use crate::contracts::ZeexError;
use crate::image::transform::{compute_preview_dimensions, downsample_rgba_box};
use crate::image::{
    ImageFormat, MAX_HEIF_CANVAS_PIXELS, MAX_HEIF_SINGLE_DECODE_PIXELS, PreviewRequest,
    map_fs_error,
};

const MAX_FTYP_BOX_BYTES: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HeifHeaderInfo {
    pub(crate) width: u32,
    pub(crate) height: u32,
}

fn heif_error(reported_path: &str, detail: impl Into<String>) -> ZeexError {
    ZeexError::InvalidImageData {
        path: reported_path.to_owned(),
        reason: detail.into(),
    }
}

fn heif_memory_error(reported_path: &str, required_bytes: u64, limit_bytes: u64) -> ZeexError {
    ZeexError::ImageMemoryLimitExceeded {
        path: reported_path.to_owned(),
        required_bytes,
        limit_bytes,
    }
}

fn is_avif_brand(brand: [u8; 4]) -> bool {
    matches!(&brand, b"avif" | b"avis")
}

fn is_heif_brand(brand: [u8; 4]) -> bool {
    matches!(
        &brand,
        b"heic"
            | b"heix"
            | b"hevc"
            | b"hevx"
            | b"heim"
            | b"heis"
            | b"hevm"
            | b"hevs"
            | b"mif1"
            | b"msf1"
            | b"mif2"
    )
}

fn is_explicit_hevc_brand(brand: [u8; 4]) -> bool {
    matches!(
        &brand,
        b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"hevm" | b"hevs"
    )
}

pub(crate) fn detect_isobmff_format<R: Read + Seek>(
    reader: &mut R,
    expected: ImageFormat,
    reported_path: &str,
) -> Result<ImageFormat, ZeexError> {
    let _ = reader
        .seek(SeekFrom::Start(0))
        .map_err(|error| map_fs_error(reported_path, &error))?;

    let mut prefix = [0_u8; 16];
    let mut read_total = 0_usize;
    while read_total < prefix.len() {
        let Some(slice) = prefix.get_mut(read_total..) else {
            break;
        };
        match reader.read(slice) {
            Ok(0) => break,
            Ok(n) => read_total += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(map_fs_error(reported_path, &error)),
        }
    }
    if read_total < 12 || prefix.get(4..8) != Some(b"ftyp") {
        return Err(heif_error(
            reported_path,
            "file content does not match ISOBMFF ftyp signature",
        ));
    }

    let box_size_bytes: [u8; 4] = prefix
        .get(0..4)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| heif_error(reported_path, "truncated ISOBMFF box size"))?;
    let raw_box_size = usize::try_from(u32::from_be_bytes(box_size_bytes)).unwrap_or(0);
    if raw_box_size < 16 {
        return Err(heif_error(reported_path, "invalid ISOBMFF ftyp box size"));
    }

    let capped_size = raw_box_size.min(MAX_FTYP_BOX_BYTES);
    let mut box_bytes = vec![0_u8; capped_size];
    let copy_len = read_total.min(capped_size);
    if let (Some(dst), Some(src)) = (box_bytes.get_mut(..copy_len), prefix.get(..copy_len)) {
        dst.copy_from_slice(src);
    }
    let mut filled = copy_len;
    while filled < capped_size {
        let Some(slice) = box_bytes.get_mut(filled..) else {
            break;
        };
        match reader.read(slice) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(map_fs_error(reported_path, &error)),
        }
    }
    let ftyp = box_bytes.get(..filled).unwrap_or(&[]);
    let major: [u8; 4] = ftyp
        .get(8..12)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| heif_error(reported_path, "truncated ISOBMFF major brand"))?;

    let mut brands = vec![major];
    if &major == b"mif3"
        && let Some(minor_brand) = ftyp.get(12..16).and_then(|s| <[u8; 4]>::try_from(s).ok())
    {
        brands.push(minor_brand);
    }
    if let Some(compat) = ftyp.get(16..) {
        for &brand in compat.as_chunks::<4>().0 {
            brands.push(brand);
        }
    }

    let has_avif = brands.iter().copied().any(is_avif_brand);
    let has_heif = brands.iter().copied().any(is_heif_brand);
    let has_explicit_hevc = brands.iter().copied().any(is_explicit_hevc_brand);

    if is_avif_brand(major) {
        return Ok(ImageFormat::Avif);
    }
    if is_explicit_hevc_brand(major) {
        return Ok(ImageFormat::Heif);
    }
    if has_avif && !has_explicit_hevc {
        return Ok(ImageFormat::Avif);
    }
    if has_heif && !has_avif {
        return Ok(ImageFormat::Heif);
    }
    if has_avif && has_explicit_hevc {
        return Ok(if expected == ImageFormat::Heif {
            ImageFormat::Heif
        } else {
            ImageFormat::Avif
        });
    }

    Err(heif_error(
        reported_path,
        "file content does not match a supported AVIF or HEIF container brand",
    ))
}

fn map_heifer_read_error(
    reported_path: &str,
    error: &ReadError,
    max_decode_bytes: usize,
) -> ZeexError {
    match error {
        ReadError::Io(io_err) => {
            if io_err.kind() == std::io::ErrorKind::UnexpectedEof {
                heif_error(reported_path, format!("truncated container: {io_err}"))
            } else {
                map_fs_error(reported_path, io_err)
            }
        }
        ReadError::Heif(heif_err) => map_heifer_error(reported_path, heif_err, max_decode_bytes),
        _ => heif_error(reported_path, format!("corrupt container: {error}")),
    }
}

fn map_heifer_error(
    reported_path: &str,
    error: &HeiferError,
    max_decode_bytes: usize,
) -> ZeexError {
    let text = error.to_string();
    let lower = text.to_ascii_lowercase();
    if lower.contains("limit")
        || lower.contains("too large")
        || lower.contains("max_pixels")
        || lower.contains("memory")
    {
        let limit_u64 = u64::try_from(max_decode_bytes).unwrap_or(u64::MAX);
        return heif_memory_error(reported_path, limit_u64.saturating_add(1), limit_u64);
    }
    heif_error(reported_path, format!("invalid HEIF/AVIF image: {text}"))
}

pub(crate) fn inspect_heif_header<R: Read + Seek>(
    source: R,
    expected: ImageFormat,
    reported_path: &str,
    max_decode_bytes: usize,
) -> Result<HeifHeaderInfo, ZeexError> {
    let info = heifer::read_info_reader(BufReader::new(source))
        .map_err(|error| map_heifer_read_error(reported_path, &error, max_decode_bytes))?;
    if info.width == 0 || info.height == 0 {
        return Err(heif_error(
            reported_path,
            "image dimensions must be non-zero",
        ));
    }

    match (expected, info.kind) {
        (ImageFormat::Avif, FileKind::Avif)
        | (ImageFormat::Heif, FileKind::Heic | FileKind::Heif | FileKind::Sequence) => {}
        (ImageFormat::Avif, _) => {
            return Err(heif_error(
                reported_path,
                "file content is not an AVIF image",
            ));
        }
        (ImageFormat::Heif, _) => {
            return Err(heif_error(
                reported_path,
                "file content is not a HEIF/HEIC image",
            ));
        }
        _ => {}
    }

    Ok(HeifHeaderInfo {
        width: info.width,
        height: info.height,
    })
}

pub(crate) fn decode_heif_preview<R: Read + Seek>(
    source: R,
    reported_path: &str,
    header: HeifHeaderInfo,
    request: PreviewRequest,
    max_rgba_bytes: usize,
    max_decode_bytes: usize,
) -> Result<(u32, u32, Vec<u8>), ZeexError> {
    let (target_w, target_h) =
        compute_preview_dimensions(header.width, header.height, request, max_rgba_bytes)?;

    let max_decode_u64 = u64::try_from(max_decode_bytes).unwrap_or(u64::MAX);
    let max_single_pixels = (max_decode_u64 / 4).clamp(1, MAX_HEIF_SINGLE_DECODE_PIXELS);
    let decode_options = Options::new()
        .with_max_threads(2)
        .with_max_pixels(max_single_pixels)
        .with_max_memory_bytes(max_decode_u64)
        .with_fallback_to_coded_color(true);
    let preview_options = PreviewOptions::new(target_w, target_h)
        .with_decode_options(decode_options)
        .with_max_canvas_pixels(MAX_HEIF_CANVAS_PIXELS)
        .with_to_srgb(true);

    let decoded = heifer::decode_reader_preview_rgba8(BufReader::new(source), &preview_options)
        .map_err(|error| map_heifer_read_error(reported_path, &error, max_decode_bytes))?;

    if decoded.width == 0 || decoded.height == 0 {
        return Err(heif_error(
            reported_path,
            "decoded HEIF/AVIF dimensions must be non-zero",
        ));
    }

    let rgba = if decoded.width == target_w && decoded.height == target_h {
        decoded.data
    } else {
        downsample_rgba_box(
            &decoded.data,
            decoded.width,
            decoded.height,
            target_w,
            target_h,
        )?
    };

    let expected_len = usize::try_from(target_w)
        .ok()
        .and_then(|w| {
            usize::try_from(target_h)
                .ok()
                .and_then(|h| w.checked_mul(h))
        })
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("HEIF/AVIF preview buffer size overflow"),
        })?;
    if rgba.len() != expected_len {
        return Err(heif_error(
            reported_path,
            "decoded HEIF/AVIF RGBA buffer size mismatch",
        ));
    }
    if rgba.len() > max_rgba_bytes {
        return Err(heif_memory_error(
            reported_path,
            u64::try_from(rgba.len()).unwrap_or(u64::MAX),
            u64::try_from(max_rgba_bytes).unwrap_or(u64::MAX),
        ));
    }

    Ok((target_w, target_h, rgba))
}
