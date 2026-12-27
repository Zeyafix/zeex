use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::contracts::ZeexError;
use crate::image::gif_codec::is_gif_signature;
use crate::image::heif_codec::detect_isobmff_format;
use crate::image::jpeg_codec::JPEG_SOI_SIGNATURE;
use crate::image::png_codec::PNG_SIGNATURE;
use crate::image::svg_codec::{is_svg_signature, validate_svg_prefix};
use crate::image::types::ImageFormat;
use crate::image::webp_codec::is_webp_signature;

pub(super) fn detect_supported_format<R: Read + Seek>(
    reader: &mut R,
    reported_path: &str,
) -> Result<ImageFormat, ZeexError> {
    let expected_format = ImageFormat::from_path(Path::new(reported_path)).ok_or_else(|| {
        ZeexError::UnsupportedImageFormat {
            path: reported_path.to_owned(),
            reason: String::from(
                "unsupported image format: supported formats are .png, .jpeg/.jpg, .webp, .avif, .heif/.heic, .gif, and .svg",
            ),
        }
    })?;

    let _ = reader
        .seek(SeekFrom::Start(0))
        .map_err(|error| map_fs_error(reported_path, &error))?;

    let mut header_bytes = [0_u8; 64];
    let bytes_read = read_up_to(reader, &mut header_bytes)
        .map_err(|error| map_fs_error(reported_path, &error))?;
    let magic = header_bytes
        .get(..bytes_read)
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("header byte count exceeded buffer length"),
        })?;

    if magic.get(..PNG_SIGNATURE.len()) == Some(&PNG_SIGNATURE) {
        return Ok(ImageFormat::Png);
    }
    if magic.get(..2) == Some(&JPEG_SOI_SIGNATURE) {
        return Ok(ImageFormat::Jpeg);
    }
    if is_webp_signature(magic) {
        return Ok(ImageFormat::Webp);
    }
    if is_gif_signature(magic) {
        return Ok(ImageFormat::Gif);
    }
    if magic.get(4..8) == Some(b"ftyp") {
        return detect_isobmff_format(reader, expected_format, reported_path);
    }
    if is_svg_signature(magic) {
        return Ok(ImageFormat::Svg);
    }
    if expected_format == ImageFormat::Svg {
        validate_svg_prefix(magic, reported_path)?;
        return Ok(ImageFormat::Svg);
    }

    Err(ZeexError::InvalidImageData {
        path: reported_path.to_owned(),
        reason: String::from("file content does not match any supported image signature"),
    })
}

fn read_up_to<R: Read>(reader: &mut R, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0_usize;
    while total < buffer.len() {
        let Some(slice) = buffer.get_mut(total..) else {
            break;
        };
        match reader.read(slice) {
            Ok(0) => break,
            Ok(count) => total += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(total)
}

pub(super) fn map_fs_error(reported_path: &str, error: &std::io::Error) -> ZeexError {
    match error.kind() {
        std::io::ErrorKind::NotFound => ZeexError::NotFound {
            path: reported_path.to_owned(),
        },
        std::io::ErrorKind::PermissionDenied => ZeexError::PermissionDenied {
            path: reported_path.to_owned(),
        },
        std::io::ErrorKind::InvalidInput
        | std::io::ErrorKind::NotADirectory
        | std::io::ErrorKind::IsADirectory => ZeexError::InvalidPath {
            path: reported_path.to_owned(),
            reason: error.to_string(),
        },
        _ => ZeexError::Internal {
            detail: format!("{reported_path}: {error}"),
        },
    }
}
