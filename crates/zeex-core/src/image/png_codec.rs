use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use png::{BitDepth, ColorType, Compression, Decoder, Encoder, Limits, Transformations};

use crate::contracts::ZeexError;
use crate::image::exif::{parse_exif_orientation_from_app1, parse_exif_orientation_from_tiff};
use crate::image::transform::{apply_orientation_to_pixels, compute_preview_dimensions};
use crate::image::{ExifOrientation, PreviewRequest, RotationDirection};

pub(crate) const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const MAX_PNG_HEADER_CHUNKS: usize = 4_096;
const MAX_PNG_EXIF_CHUNK_BYTES: usize = 65_536;
const PNG_STREAM_DECODER_LIMIT_BYTES: usize = 16 * 1024 * 1024;

const ADAM7_PASSES: [(u32, u32, u32, u32); 7] = [
    (8, 0, 8, 0),
    (8, 4, 8, 0),
    (4, 0, 8, 4),
    (4, 2, 4, 0),
    (2, 0, 4, 2),
    (2, 1, 2, 0),
    (1, 0, 2, 1),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PngHeaderInfo {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) orientation: ExifOrientation,
    pub(crate) interlaced: bool,
}

fn png_error(reported_path: &str, detail: impl Into<String>) -> ZeexError {
    ZeexError::InvalidPath {
        path: reported_path.to_owned(),
        reason: detail.into(),
    }
}

fn is_valid_png_ihdr_format(bit_depth: u8, color_type: u8) -> bool {
    match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        2 | 4 | 6 => matches!(bit_depth, 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        _ => false,
    }
}

pub(crate) fn inspect_png_header(
    path: &Path,
    reported_path: &str,
) -> Result<PngHeaderInfo, ZeexError> {
    let file = File::open(path).map_err(|error| map_open_error(reported_path, &error))?;
    let mut reader = BufReader::new(file);

    let mut signature = [0_u8; 8];
    reader
        .read_exact(&mut signature)
        .map_err(|_| png_error(reported_path, "truncated PNG signature"))?;
    if signature != PNG_SIGNATURE {
        return Err(png_error(reported_path, "invalid PNG signature"));
    }

    let mut chunk_header = [0_u8; 8];
    reader
        .read_exact(&mut chunk_header)
        .map_err(|_| png_error(reported_path, "missing PNG IHDR chunk"))?;
    let [len0, len1, len2, len3, type0, type1, type2, type3] = chunk_header;
    let ihdr_len = u32::from_be_bytes([len0, len1, len2, len3]);
    let ihdr_type = [type0, type1, type2, type3];
    if &ihdr_type != b"IHDR" || ihdr_len != 13 {
        return Err(png_error(reported_path, "invalid PNG IHDR chunk header"));
    }

    let mut ihdr = [0_u8; 17];
    reader
        .read_exact(&mut ihdr)
        .map_err(|_| png_error(reported_path, "truncated PNG IHDR payload"))?;

    let [
        w0,
        w1,
        w2,
        w3,
        h0,
        h1,
        h2,
        h3,
        bit_depth,
        color_type,
        compression,
        filter,
        interlace,
        ..,
    ] = ihdr;
    let width = u32::from_be_bytes([w0, w1, w2, w3]);
    let height = u32::from_be_bytes([h0, h1, h2, h3]);

    if width == 0 || height == 0 {
        return Err(png_error(reported_path, "PNG dimensions must be non-zero"));
    }
    if !is_valid_png_ihdr_format(bit_depth, color_type)
        || compression != 0
        || filter != 0
        || interlace > 1
    {
        return Err(png_error(
            reported_path,
            "unsupported or corrupt PNG IHDR parameters",
        ));
    }

    let orientation = scan_png_exif_orientation(&mut reader);

    Ok(PngHeaderInfo {
        width,
        height,
        orientation,
        interlaced: interlace == 1,
    })
}

fn scan_png_exif_orientation<R: Read + Seek>(reader: &mut R) -> ExifOrientation {
    let mut orientation = ExifOrientation::Normal;

    for _ in 0..MAX_PNG_HEADER_CHUNKS {
        let mut next_header = [0_u8; 8];
        if reader.read_exact(&mut next_header).is_err() {
            break;
        }
        let [cl0, cl1, cl2, cl3, ct0, ct1, ct2, ct3] = next_header;
        let chunk_len = u32::from_be_bytes([cl0, cl1, cl2, cl3]);
        let chunk_type = [ct0, ct1, ct2, ct3];

        if &chunk_type == b"IEND" {
            break;
        }

        if &chunk_type == b"eXIf" {
            let chunk_size = usize::try_from(chunk_len).unwrap_or(usize::MAX);
            if chunk_size <= MAX_PNG_EXIF_CHUNK_BYTES {
                let mut payload = vec![0_u8; chunk_size];
                if reader.read_exact(&mut payload).is_ok() {
                    if let Some(parsed) = parse_exif_orientation_from_tiff(&payload)
                        .or_else(|| parse_exif_orientation_from_app1(&payload))
                    {
                        orientation = parsed;
                    }
                    let mut crc = [0_u8; 4];
                    if reader.read_exact(&mut crc).is_err() {
                        break;
                    }
                    continue;
                }
                break;
            }
        }

        let skip = i64::from(chunk_len) + 4;
        if reader.seek(SeekFrom::Current(skip)).is_err() {
            break;
        }
    }

    orientation
}

pub(crate) fn decode_png_preview(
    path: &Path,
    reported_path: &str,
    header: &PngHeaderInfo,
    request: PreviewRequest,
    max_rgba_bytes: usize,
) -> Result<(u32, u32, Vec<u8>), ZeexError> {
    let (display_w, display_h) = header
        .orientation
        .oriented_dimensions(header.width, header.height);
    let (target_w, target_h) =
        compute_preview_dimensions(display_w, display_h, request, max_rgba_bytes)?;
    let (pre_w, pre_h) = if header.orientation.swaps_dimensions() {
        (target_h, target_w)
    } else {
        (target_w, target_h)
    };

    let file = File::open(path).map_err(|error| map_open_error(reported_path, &error))?;
    let mut decoder = Decoder::new_with_limits(
        BufReader::new(file),
        Limits {
            bytes: PNG_STREAM_DECODER_LIMIT_BYTES,
        },
    );
    decoder.set_transformations(Transformations::normalize_to_color8());

    let mut reader = decoder
        .read_info()
        .map_err(|error| png_error(reported_path, format!("corrupt PNG image: {error}")))?;

    let (color_type, bit_depth) = reader.output_color_type();
    if bit_depth != BitDepth::Eight {
        return Err(png_error(
            reported_path,
            "unexpected PNG bit depth after normalization",
        ));
    }

    let info = reader.info();
    let src_w = info.width;
    let src_h = info.height;
    let interlaced = info.interlaced;
    if src_w == 0 || src_h == 0 {
        return Err(png_error(reported_path, "PNG dimensions must be non-zero"));
    }

    let max_line_size = reader
        .output_line_size(src_w)
        .ok_or_else(|| png_error(reported_path, "PNG scanline exceeds memory bounds"))?;
    let mut row_buffer = vec![0_u8; max_line_size];

    let pre_rgba = if interlaced {
        decode_interlaced_png_preview(
            &mut reader,
            &mut row_buffer,
            color_type,
            src_w,
            src_h,
            pre_w,
            pre_h,
            reported_path,
        )?
    } else {
        decode_sequential_png_preview(
            &mut reader,
            &mut row_buffer,
            color_type,
            src_w,
            src_h,
            pre_w,
            pre_h,
            reported_path,
        )?
    };

    apply_orientation_to_pixels(&pre_rgba, pre_w, pre_h, 4, header.orientation)
}

#[allow(clippy::too_many_arguments)]
fn decode_sequential_png_preview<R: std::io::BufRead + Seek>(
    reader: &mut png::Reader<R>,
    row_buffer: &mut [u8],
    color_type: ColorType,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    reported_path: &str,
) -> Result<Vec<u8>, ZeexError> {
    let out_cols = usize::try_from(dst_w).map_err(|_| ZeexError::Internal {
        detail: String::from("preview width exceeds addressable memory"),
    })?;
    let out_rows = usize::try_from(dst_h).map_err(|_| ZeexError::Internal {
        detail: String::from("preview height exceeds addressable memory"),
    })?;
    let out_len = out_cols
        .checked_mul(out_rows)
        .and_then(|count| count.checked_mul(4))
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("preview buffer size overflow"),
        })?;
    let mut output = vec![0_u8; out_len];

    let mut accum = vec![[0_u64; 4]; out_cols];
    let mut counts = vec![0_u64; out_cols];
    let mut active_dst_row: usize = 0;

    let src_cols_u64 = u64::from(src_w);
    let src_rows_u64 = u64::from(src_h);
    let dst_cols_u64 = u64::from(dst_w);
    let dst_rows_u64 = u64::from(dst_h);
    let src_cols = usize::try_from(src_w).map_err(|_| ZeexError::Internal {
        detail: String::from("PNG width exceeds addressable memory"),
    })?;
    let sample_stride = color_type.samples();

    for src_row in 0..src_h {
        let row_opt = reader.read_row(row_buffer).map_err(|error| {
            png_error(reported_path, format!("corrupt PNG image data: {error}"))
        })?;
        if row_opt.is_none() {
            return Err(png_error(reported_path, "truncated PNG scanlines"));
        }

        let target_dst_row = usize::try_from((u64::from(src_row) * dst_rows_u64) / src_rows_u64)
            .unwrap_or(0)
            .min(out_rows - 1);

        if target_dst_row != active_dst_row {
            flush_row_accumulator(
                &mut output,
                active_dst_row,
                out_cols,
                &mut accum,
                &mut counts,
            );
            active_dst_row = target_dst_row;
        }

        for src_col in 0..src_cols {
            let col_index = u64::try_from(src_col).unwrap_or(0);
            let dst_col = usize::try_from((col_index * dst_cols_u64) / src_cols_u64)
                .unwrap_or(0)
                .min(out_cols - 1);
            let rgba = read_pixel_as_rgba(row_buffer, src_col, sample_stride, color_type)?;
            if let Some(bucket) = accum.get_mut(dst_col) {
                for (channel_sum, channel_val) in bucket.iter_mut().zip(rgba) {
                    *channel_sum += u64::from(channel_val);
                }
            }
            if let Some(count) = counts.get_mut(dst_col) {
                *count += 1;
            }
        }
    }

    flush_row_accumulator(
        &mut output,
        active_dst_row,
        out_cols,
        &mut accum,
        &mut counts,
    );
    Ok(output)
}

fn flush_row_accumulator(
    output: &mut [u8],
    dst_row: usize,
    dst_w: usize,
    accum: &mut [[u64; 4]],
    counts: &mut [u64],
) {
    let row_base = dst_row * dst_w * 4;
    for (dst_col, (bucket, count_ref)) in accum.iter_mut().zip(counts.iter_mut()).enumerate() {
        let count = *count_ref;
        if count > 0 {
            let half = count / 2;
            let [sum_r, sum_g, sum_b, sum_a] = *bucket;
            let avg = [
                u8::try_from((sum_r + half) / count).unwrap_or(0),
                u8::try_from((sum_g + half) / count).unwrap_or(0),
                u8::try_from((sum_b + half) / count).unwrap_or(0),
                u8::try_from((sum_a + half) / count).unwrap_or(255),
            ];
            let offset = row_base + dst_col * 4;
            if let Some(target) = output.get_mut(offset..offset + 4) {
                target.copy_from_slice(&avg);
            }
        }
        *bucket = [0; 4];
        *count_ref = 0;
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_interlaced_png_preview<R: std::io::BufRead + Seek>(
    reader: &mut png::Reader<R>,
    row_buffer: &mut [u8],
    color_type: ColorType,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    reported_path: &str,
) -> Result<Vec<u8>, ZeexError> {
    let out_cols = usize::try_from(dst_w).map_err(|_| ZeexError::Internal {
        detail: String::from("preview width exceeds addressable memory"),
    })?;
    let out_rows = usize::try_from(dst_h).map_err(|_| ZeexError::Internal {
        detail: String::from("preview height exceeds addressable memory"),
    })?;
    let out_len = out_cols
        .checked_mul(out_rows)
        .and_then(|count| count.checked_mul(4))
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("preview buffer size overflow"),
        })?;
    let mut output = vec![0_u8; out_len];

    let src_cols_u64 = u64::from(src_w);
    let src_rows_u64 = u64::from(src_h);
    let dst_cols_u64 = u64::from(dst_w);
    let dst_rows_u64 = u64::from(dst_h);

    let mut target_src_x = Vec::with_capacity(out_cols);
    for dst_col in 0..dst_w {
        let mapped =
            u32::try_from((u64::from(dst_col) * src_cols_u64 + src_cols_u64 / 2) / dst_cols_u64)
                .unwrap_or(src_w - 1)
                .min(src_w - 1);
        target_src_x.push(mapped);
    }

    let mut target_src_y = Vec::with_capacity(out_rows);
    for dst_row in 0..dst_h {
        let mapped =
            u32::try_from((u64::from(dst_row) * src_rows_u64 + src_rows_u64 / 2) / dst_rows_u64)
                .unwrap_or(src_h - 1)
                .min(src_h - 1);
        target_src_y.push(mapped);
    }

    let sample_stride = color_type.samples();

    for (x_step, x_offset, y_step, y_offset) in ADAM7_PASSES {
        let pass_cols = src_w.saturating_sub(x_offset).div_ceil(x_step);
        let pass_lines = src_h.saturating_sub(y_offset).div_ceil(y_step);
        if pass_cols == 0 || pass_lines == 0 {
            continue;
        }

        for line in 0..pass_lines {
            let row_opt = reader.read_row(row_buffer).map_err(|error| {
                png_error(
                    reported_path,
                    format!("corrupt interlaced PNG data: {error}"),
                )
            })?;
            if row_opt.is_none() {
                return Err(png_error(reported_path, "truncated interlaced PNG data"));
            }

            let src_y = y_offset.saturating_add(line.saturating_mul(y_step));
            for (dst_row, &want_y) in target_src_y.iter().enumerate() {
                if want_y != src_y {
                    continue;
                }
                for (dst_col, &want_x) in target_src_x.iter().enumerate() {
                    if want_x < x_offset || (want_x - x_offset) % x_step != 0 {
                        continue;
                    }
                    let pass_col = usize::try_from((want_x - x_offset) / x_step).unwrap_or(0);
                    let rgba = read_pixel_as_rgba(row_buffer, pass_col, sample_stride, color_type)?;
                    let offset = (dst_row * out_cols + dst_col) * 4;
                    if let Some(target) = output.get_mut(offset..offset + 4) {
                        target.copy_from_slice(&rgba);
                    }
                }
            }
        }
    }

    Ok(output)
}

fn read_pixel_as_rgba(
    row: &[u8],
    pixel_index: usize,
    sample_stride: usize,
    color_type: ColorType,
) -> Result<[u8; 4], ZeexError> {
    let base = pixel_index
        .checked_mul(sample_stride)
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("PNG scanline pixel index overflow"),
        })?;
    match color_type {
        ColorType::Grayscale => {
            let &gray = row.get(base).ok_or_else(|| ZeexError::Internal {
                detail: String::from("PNG grayscale scanline pixel out of bounds"),
            })?;
            Ok([gray, gray, gray, 255])
        }
        ColorType::GrayscaleAlpha => {
            let &[gray, alpha] = row.get(base..base + 2).ok_or_else(|| ZeexError::Internal {
                detail: String::from("PNG grayscale-alpha scanline pixel out of bounds"),
            })?
            else {
                return Err(ZeexError::Internal {
                    detail: String::from("unexpected grayscale-alpha slice length"),
                });
            };
            Ok([gray, gray, gray, alpha])
        }
        ColorType::Rgb => {
            let &[red, green, blue] =
                row.get(base..base + 3).ok_or_else(|| ZeexError::Internal {
                    detail: String::from("PNG RGB scanline pixel out of bounds"),
                })?
            else {
                return Err(ZeexError::Internal {
                    detail: String::from("unexpected RGB slice length"),
                });
            };
            Ok([red, green, blue, 255])
        }
        ColorType::Rgba => {
            let &[red, green, blue, alpha] =
                row.get(base..base + 4).ok_or_else(|| ZeexError::Internal {
                    detail: String::from("PNG RGBA scanline pixel out of bounds"),
                })?
            else {
                return Err(ZeexError::Internal {
                    detail: String::from("unexpected RGBA slice length"),
                });
            };
            Ok([red, green, blue, alpha])
        }
        ColorType::Indexed => Err(ZeexError::Internal {
            detail: String::from("indexed PNG must be expanded before RGBA conversion"),
        }),
    }
}

pub(crate) fn rotate_png_bytes(
    path: &Path,
    reported_path: &str,
    header: &PngHeaderInfo,
    direction: RotationDirection,
    max_png_rotation_rgba_bytes: usize,
) -> Result<(u32, u32, Vec<u8>), ZeexError> {
    let limit_u64 = u64::try_from(max_png_rotation_rgba_bytes).unwrap_or(u64::MAX);
    let rgba_equivalent_bytes = u64::from(header.width)
        .checked_mul(u64::from(header.height))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| {
            png_error(
                reported_path,
                "PNG dimensions exceed rotation memory budget",
            )
        })?;
    if rgba_equivalent_bytes > limit_u64 {
        return Err(png_error(
            reported_path,
            format!(
                "PNG image exceeds rotation memory budget ({rgba_equivalent_bytes} bytes > {limit_u64} bytes)"
            ),
        ));
    }

    let file = File::open(path).map_err(|error| map_open_error(reported_path, &error))?;
    let mut decoder = Decoder::new_with_limits(
        BufReader::new(file),
        Limits {
            bytes: max_png_rotation_rgba_bytes.min(PNG_STREAM_DECODER_LIMIT_BYTES),
        },
    );
    decoder.set_transformations(Transformations::EXPAND);

    let mut reader = decoder
        .read_info()
        .map_err(|error| png_error(reported_path, format!("corrupt PNG image: {error}")))?;

    let buffer_size = reader.output_buffer_size().ok_or_else(|| {
        png_error(
            reported_path,
            "PNG decoded size exceeds rotation memory budget",
        )
    })?;
    if buffer_size > max_png_rotation_rgba_bytes {
        return Err(png_error(
            reported_path,
            format!(
                "PNG decoded buffer exceeds rotation memory budget ({buffer_size} bytes > {max_png_rotation_rgba_bytes} bytes)"
            ),
        ));
    }

    let mut pixel_buffer = vec![0_u8; buffer_size];
    let output_info = reader
        .next_frame(&mut pixel_buffer)
        .map_err(|error| png_error(reported_path, format!("corrupt PNG image data: {error}")))?;
    let actual_bytes = pixel_buffer
        .get(..output_info.buffer_size())
        .ok_or_else(|| ZeexError::Internal {
            detail: String::from("PNG output buffer length exceeds allocated slice"),
        })?;

    let bytes_per_sample = match output_info.bit_depth {
        BitDepth::Eight => 1_usize,
        BitDepth::Sixteen => 2_usize,
        _ => {
            return Err(png_error(
                reported_path,
                "unexpected PNG bit depth after expansion",
            ));
        }
    };
    let bytes_per_pixel = output_info.color_type.samples() * bytes_per_sample;
    let total_transform = header.orientation.compose_rotation(direction);
    let (out_width, out_height, rotated_pixels) = apply_orientation_to_pixels(
        actual_bytes,
        output_info.width,
        output_info.height,
        bytes_per_pixel,
        total_transform,
    )?;

    let mut png_bytes = Vec::new();
    {
        let mut encoder = Encoder::new(&mut png_bytes, out_width, out_height);
        encoder.set_color(output_info.color_type);
        encoder.set_depth(output_info.bit_depth);
        encoder.set_compression(Compression::Balanced);
        let mut writer = encoder
            .write_header()
            .map_err(|error| ZeexError::Internal {
                detail: format!("failed to write PNG header: {error}"),
            })?;
        writer
            .write_image_data(&rotated_pixels)
            .map_err(|error| ZeexError::Internal {
                detail: format!("failed to encode rotated PNG: {error}"),
            })?;
    }

    Ok((out_width, out_height, png_bytes))
}

fn map_open_error(reported_path: &str, error: &std::io::Error) -> ZeexError {
    match error.kind() {
        std::io::ErrorKind::NotFound => ZeexError::NotFound {
            path: reported_path.to_owned(),
        },
        std::io::ErrorKind::PermissionDenied => ZeexError::PermissionDenied {
            path: reported_path.to_owned(),
        },
        _ => ZeexError::Internal {
            detail: format!("{reported_path}: {error}"),
        },
    }
}
