use std::io::{Read, Seek, SeekFrom};

use crate::fs::{ImageDimensions, VideoDetails};

const MAX_BOX_STEPS: usize = 512;
const MAX_SMALL_PAYLOAD_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy)]
struct BoxHeader {
    fourcc: [u8; 4],
    payload_start: u64,
    box_end: u64,
}

fn read_box_header<R: Read + Seek>(reader: &mut R, pos: u64, parent_end: u64) -> Option<BoxHeader> {
    if pos.checked_add(8)? > parent_end {
        return None;
    }
    reader.seek(SeekFrom::Start(pos)).ok()?;
    let mut header = [0_u8; 8];
    reader.read_exact(&mut header).ok()?;
    let size32 = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    let fourcc = [header[4], header[5], header[6], header[7]];
    let (payload_start, box_end) = match size32 {
        0 => (pos.checked_add(8)?, parent_end),
        1 => {
            if pos.checked_add(16)? > parent_end {
                return None;
            }
            let mut ext = [0_u8; 8];
            reader.read_exact(&mut ext).ok()?;
            let size64 = u64::from_be_bytes(ext);
            if size64 < 16 {
                return None;
            }
            (
                pos.checked_add(16)?,
                pos.checked_add(size64)?.min(parent_end),
            )
        }
        n if n >= 8 => (
            pos.checked_add(8)?,
            pos.checked_add(u64::from(n))?.min(parent_end),
        ),
        _ => return None,
    };
    if box_end < payload_start {
        return None;
    }
    Some(BoxHeader {
        fourcc,
        payload_start,
        box_end,
    })
}

fn is_valid_isobmff_top_box(fourcc: [u8; 4]) -> bool {
    matches!(
        &fourcc,
        b"ftyp"
            | b"moov"
            | b"mdat"
            | b"free"
            | b"skip"
            | b"wide"
            | b"pnot"
            | b"pdin"
            | b"meta"
            | b"uuid"
            | b"styp"
            | b"moof"
    )
}

fn read_bounded_payload<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    max_len: usize,
) -> Option<Vec<u8>> {
    let len = usize::try_from(end.checked_sub(start)?).ok()?;
    if len > max_len {
        return None;
    }
    reader.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = vec![0_u8; len];
    reader.read_exact(&mut buf).ok()?;
    Some(buf)
}

pub(super) fn parse_isobmff<R: Read + Seek>(reader: &mut R, file_len: u64) -> Option<VideoDetails> {
    let mut pos = 0_u64;
    let mut steps = 0_usize;
    while pos < file_len && steps < MAX_BOX_STEPS {
        steps += 1;
        let header = read_box_header(reader, pos, file_len)?;
        if steps == 1 && !is_valid_isobmff_top_box(header.fourcc) {
            return None;
        }
        if &header.fourcc == b"moov" {
            return parse_moov(reader, header.payload_start, header.box_end);
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }
    None
}

fn parse_moov<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Option<VideoDetails> {
    let mut pos = start;
    let mut steps = 0_usize;
    let mut mvhd_duration_ms: Option<u64> = None;
    let mut video_dims: Option<ImageDimensions> = None;
    let mut video_track_duration_ms: Option<u64> = None;

    while pos < end && steps < MAX_BOX_STEPS {
        steps += 1;
        let Some(header) = read_box_header(reader, pos, end) else {
            break;
        };
        match &header.fourcc {
            b"mvhd" if mvhd_duration_ms.is_none() => {
                if let Some(payload) = read_bounded_payload(
                    reader,
                    header.payload_start,
                    header.box_end,
                    MAX_SMALL_PAYLOAD_BYTES,
                ) {
                    mvhd_duration_ms = parse_mvhd_duration_ms(&payload);
                }
            }
            b"trak" if video_dims.is_none() || video_track_duration_ms.is_none() => {
                if let Some((dims, track_dur)) =
                    parse_trak(reader, header.payload_start, header.box_end)
                {
                    if video_dims.is_none() {
                        video_dims = dims;
                    }
                    if video_track_duration_ms.is_none() {
                        video_track_duration_ms = track_dur;
                    }
                }
            }
            _ => {}
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }

    let duration_ms = mvhd_duration_ms.or(video_track_duration_ms);
    if video_dims.is_none() && duration_ms.is_none() {
        return None;
    }
    Some(VideoDetails {
        dimensions: video_dims,
        duration_ms,
    })
}

fn parse_mvhd_duration_ms(payload: &[u8]) -> Option<u64> {
    let version = *payload.first()?;
    let (timescale, duration): (u32, u64) = match version {
        0 => {
            let ts = u32::from_be_bytes(payload.get(12..16)?.try_into().ok()?);
            let dur = u32::from_be_bytes(payload.get(16..20)?.try_into().ok()?);
            if dur == u32::MAX {
                return None;
            }
            (ts, u64::from(dur))
        }
        1 => {
            let ts = u32::from_be_bytes(payload.get(20..24)?.try_into().ok()?);
            let dur = u64::from_be_bytes(payload.get(24..32)?.try_into().ok()?);
            if dur == u64::MAX {
                return None;
            }
            (ts, dur)
        }
        _ => return None,
    };
    if timescale == 0 {
        return None;
    }
    let ms = u128::from(duration)
        .saturating_mul(1_000)
        .saturating_add(u128::from(timescale) / 2)
        / u128::from(timescale);
    u64::try_from(ms).ok()
}

struct TkhdInfo {
    width: u32,
    height: u32,
    swapped: bool,
}

fn parse_tkhd(payload: &[u8]) -> Option<TkhdInfo> {
    let version = *payload.first()?;
    let matrix_offset = match version {
        0 => 40_usize,
        1 => 52_usize,
        _ => return None,
    };
    let width_offset = matrix_offset + 36;
    let height_offset = width_offset + 4;
    let matrix_bytes = payload.get(matrix_offset..width_offset)?;
    let a = i32::from_be_bytes(matrix_bytes.get(0..4)?.try_into().ok()?);
    let b = i32::from_be_bytes(matrix_bytes.get(4..8)?.try_into().ok()?);
    let c = i32::from_be_bytes(matrix_bytes.get(12..16)?.try_into().ok()?);
    let d = i32::from_be_bytes(matrix_bytes.get(16..20)?.try_into().ok()?);
    let swapped = b.unsigned_abs() > a.unsigned_abs() && c.unsigned_abs() > d.unsigned_abs();
    let raw_w = u32::from_be_bytes(payload.get(width_offset..height_offset)?.try_into().ok()?);
    let raw_h = u32::from_be_bytes(
        payload
            .get(height_offset..height_offset + 4)?
            .try_into()
            .ok()?,
    );
    let width = u32::try_from((u64::from(raw_w).saturating_add(0x8000)) >> 16).ok()?;
    let height = u32::try_from((u64::from(raw_h).saturating_add(0x8000)) >> 16).ok()?;
    Some(TkhdInfo {
        width,
        height,
        swapped,
    })
}

struct MdiaInfo {
    is_video: bool,
    duration_ms: Option<u64>,
    stsd_dimensions: Option<(u32, u32)>,
}

fn parse_trak<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
) -> Option<(Option<ImageDimensions>, Option<u64>)> {
    let mut pos = start;
    let mut steps = 0_usize;
    let mut tkhd: Option<TkhdInfo> = None;
    let mut mdia: Option<MdiaInfo> = None;

    while pos < end && steps < MAX_BOX_STEPS {
        steps += 1;
        let Some(header) = read_box_header(reader, pos, end) else {
            break;
        };
        match &header.fourcc {
            b"tkhd" => {
                if let Some(payload) = read_bounded_payload(
                    reader,
                    header.payload_start,
                    header.box_end,
                    MAX_SMALL_PAYLOAD_BYTES,
                ) {
                    tkhd = parse_tkhd(&payload);
                }
            }
            b"mdia" => {
                mdia = Some(parse_mdia(reader, header.payload_start, header.box_end));
            }
            _ => {}
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }

    let mdia = mdia?;
    if !mdia.is_video {
        return None;
    }
    let swapped = tkhd.as_ref().is_some_and(|t| t.swapped);
    let raw_dims = tkhd
        .filter(|t| t.width > 0 && t.height > 0)
        .map(|t| (t.width, t.height))
        .or(mdia.stsd_dimensions);
    let dimensions = raw_dims.map(|(w, h)| {
        if swapped {
            ImageDimensions {
                width: h,
                height: w,
            }
        } else {
            ImageDimensions {
                width: w,
                height: h,
            }
        }
    });
    Some((dimensions, mdia.duration_ms))
}

fn parse_mdia<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> MdiaInfo {
    let mut pos = start;
    let mut steps = 0_usize;
    let mut is_video = false;
    let mut duration_ms: Option<u64> = None;
    let mut stsd_dimensions: Option<(u32, u32)> = None;

    while pos < end && steps < MAX_BOX_STEPS {
        steps += 1;
        let Some(header) = read_box_header(reader, pos, end) else {
            break;
        };
        match &header.fourcc {
            b"hdlr" => {
                if let Some(payload) = read_bounded_payload(
                    reader,
                    header.payload_start,
                    header.box_end,
                    MAX_SMALL_PAYLOAD_BYTES,
                ) && payload.get(8..12) == Some(b"vide".as_slice())
                {
                    is_video = true;
                }
            }
            b"mdhd" => {
                if let Some(payload) = read_bounded_payload(
                    reader,
                    header.payload_start,
                    header.box_end,
                    MAX_SMALL_PAYLOAD_BYTES,
                ) {
                    duration_ms = parse_mvhd_duration_ms(&payload);
                }
            }
            b"minf" => {
                stsd_dimensions = parse_minf_stsd(reader, header.payload_start, header.box_end);
            }
            _ => {}
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }

    MdiaInfo {
        is_video,
        duration_ms,
        stsd_dimensions,
    }
}

fn parse_minf_stsd<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Option<(u32, u32)> {
    let mut pos = start;
    let mut steps = 0_usize;
    while pos < end && steps < MAX_BOX_STEPS {
        steps += 1;
        let header = read_box_header(reader, pos, end)?;
        if &header.fourcc == b"stbl" {
            return parse_stbl_stsd(reader, header.payload_start, header.box_end);
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }
    None
}

fn parse_stbl_stsd<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Option<(u32, u32)> {
    let mut pos = start;
    let mut steps = 0_usize;
    while pos < end && steps < MAX_BOX_STEPS {
        steps += 1;
        let header = read_box_header(reader, pos, end)?;
        if &header.fourcc == b"stsd" {
            let payload = read_bounded_payload(
                reader,
                header.payload_start,
                header.box_end,
                MAX_SMALL_PAYLOAD_BYTES,
            )?;
            let count = u32::from_be_bytes(payload.get(4..8)?.try_into().ok()?);
            if count == 0 {
                return None;
            }
            let width = u16::from_be_bytes(payload.get(40..42)?.try_into().ok()?);
            let height = u16::from_be_bytes(payload.get(42..44)?.try_into().ok()?);
            return (width > 0 && height > 0).then_some((u32::from(width), u32::from(height)));
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }
    None
}
