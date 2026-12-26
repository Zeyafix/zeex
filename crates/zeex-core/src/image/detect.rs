use std::io::Read;
use std::io::Seek;
use std::path::Path;

use crate::contracts::ZeexError;
use crate::image::gif_codec::is_gif_signature;
use crate::image::heif_codec::validate_isobmff_brand;
use crate::image::jpeg_codec::JPEG_SOI_SIGNATURE;
use crate::image::png_codec::PNG_SIGNATURE;
use crate::image::svg_codec::validate_svg_prefix;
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

    if matches!(expected_format, ImageFormat::Avif | ImageFormat::Heif) {
        validate_isobmff_brand(reader, expected_format, reported_path)?;
        return Ok(expected_format);
    }

    let mut header_bytes = [0_u8; 64];
    let bytes_read = read_up_to(reader, &mut header_bytes)
        .map_err(|error| map_fs_error(reported_path, &error))?;
    let magic = header_bytes
        .get(..bytes_read)
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("header byte count exceeded buffer length"),
        })?;

    match expected_format {
        ImageFormat::Png => {
            if magic.get(..PNG_SIGNATURE.len()) != Some(&PNG_SIGNATURE) {
                return Err(ZeexError::InvalidImageData {
                    path: reported_path.to_owned(),
                    reason: String::from("file content does not match PNG signature"),
                });
            }
            Ok(ImageFormat::Png)
        }
        ImageFormat::Jpeg => {
            if magic.get(..2) != Some(&JPEG_SOI_SIGNATURE) {
                return Err(ZeexError::InvalidImageData {
                    path: reported_path.to_owned(),
                    reason: String::from("file content does not match JPEG signature"),
                });
            }
            Ok(ImageFormat::Jpeg)
        }
        ImageFormat::Webp => {
            if !is_webp_signature(magic) {
                return Err(ZeexError::InvalidImageData {
                    path: reported_path.to_owned(),
                    reason: String::from("file content does not match WebP RIFF signature"),
                });
            }
            Ok(ImageFormat::Webp)
        }
        ImageFormat::Gif => {
            if !is_gif_signature(magic) {
                return Err(ZeexError::InvalidImageData {
                    path: reported_path.to_owned(),
                    reason: String::from("file content does not match GIF signature"),
                });
            }
            Ok(ImageFormat::Gif)
        }
        ImageFormat::Svg => {
            validate_svg_prefix(magic, reported_path)?;
            Ok(ImageFormat::Svg)
        }
        ImageFormat::Avif | ImageFormat::Heif => Ok(expected_format),
    }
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
