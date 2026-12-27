use std::io::{Read, Seek, SeekFrom};

use crate::fs::{ImageDimensions, VideoDetails};

const MAX_EBML_ELEMENTS: usize = 1024;
const MAX_EBML_SUB_ELEMENTS: usize = 256;
const DEFAULT_EBML_TIMESTAMP_SCALE_NS: u64 = 1_000_000;

const EBML_HEADER_ID: u32 = 0x1A45_DFA3;
const EBML_SEGMENT_ID: u32 = 0x1853_8067;
const EBML_SEEK_HEAD_ID: u32 = 0x114D_9B74;
const EBML_SEEK_ID: u32 = 0x4DBB;
const EBML_SEEK_TARGET_ID: u32 = 0x53AB;
const EBML_SEEK_POSITION_ID: u32 = 0x53AC;
const EBML_INFO_ID: u32 = 0x1549_A966;
const EBML_TIMESTAMP_SCALE_ID: u32 = 0x002A_D7B1;
const EBML_DURATION_ID: u32 = 0x4489;
const EBML_TRACKS_ID: u32 = 0x1654_AE6B;
const EBML_TRACK_ENTRY_ID: u32 = 0xAE;
const EBML_TRACK_TYPE_ID: u32 = 0x83;
const EBML_VIDEO_ID: u32 = 0xE0;
const EBML_PIXEL_WIDTH_ID: u32 = 0xB0;
const EBML_PIXEL_HEIGHT_ID: u32 = 0xBA;
const EBML_DISPLAY_WIDTH_ID: u32 = 0x54B0;
const EBML_DISPLAY_HEIGHT_ID: u32 = 0x54BA;
const EBML_DISPLAY_UNIT_ID: u32 = 0x54B2;
const EBML_PROJECTION_ID: u32 = 0x7670;
const EBML_PROJECTION_POSE_ROLL_ID: u32 = 0x7675;
const EBML_CLUSTER_ID: u32 = 0x1F43_B675;

#[derive(Debug, Clone, Copy)]
struct EbmlElement {
    id: u32,
    data_start: u64,
    data_end: Option<u64>,
}

fn read_ebml_id<R: Read>(reader: &mut R) -> Option<(u32, u64)> {
    let mut first = [0_u8; 1];
    reader.read_exact(&mut first).ok()?;
    let lead = first[0];
    if lead == 0 {
        return None;
    }
    let len = usize::try_from(lead.leading_zeros()).ok()? + 1;
    if len > 4 {
        return None;
    }
    let mut id = u32::from(lead);
    for _ in 1..len {
        let mut next = [0_u8; 1];
        reader.read_exact(&mut next).ok()?;
        id = (id << 8) | u32::from(next[0]);
    }
    Some((id, u64::try_from(len).ok()?))
}

fn read_ebml_size<R: Read>(reader: &mut R) -> Option<(Option<u64>, u64)> {
    let mut first = [0_u8; 1];
    reader.read_exact(&mut first).ok()?;
    let lead = first[0];
    if lead == 0 {
        return None;
    }
    let zeros = lead.leading_zeros();
    let len = usize::try_from(zeros).ok()? + 1;
    if len > 8 {
        return None;
    }
    let mask = if zeros == 7 {
        0
    } else {
        (1_u8 << (7 - zeros)) - 1
    };
    let mut value = u64::from(lead & mask);
    let mut all_ones = (lead & mask) == mask;
    for _ in 1..len {
        let mut next = [0_u8; 1];
        reader.read_exact(&mut next).ok()?;
        if next[0] != 0xFF {
            all_ones = false;
        }
        value = (value << 8) | u64::from(next[0]);
    }
    let size = if all_ones { None } else { Some(value) };
    Some((size, u64::try_from(len).ok()?))
}

fn read_ebml_element<R: Read + Seek>(reader: &mut R, pos: u64, limit: u64) -> Option<EbmlElement> {
    if pos >= limit {
        return None;
    }
    reader.seek(SeekFrom::Start(pos)).ok()?;
    let (id, id_len) = read_ebml_id(reader)?;
    let (size, size_len) = read_ebml_size(reader)?;
    let data_start = pos.checked_add(id_len)?.checked_add(size_len)?;
    if data_start > limit {
        return None;
    }
    let data_end = size.map(|len| data_start.saturating_add(len).min(limit));
    Some(EbmlElement {
        id,
        data_start,
        data_end,
    })
}

fn read_ebml_uint<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Option<u64> {
    let len = usize::try_from(end.checked_sub(start)?).ok()?;
    if len == 0 || len > 8 {
        return None;
    }
    reader.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = [0_u8; 8];
    let slice = buf.get_mut(8 - len..8)?;
    reader.read_exact(slice).ok()?;
    Some(u64::from_be_bytes(buf))
}

fn read_ebml_float<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Option<f64> {
    let len = usize::try_from(end.checked_sub(start)?).ok()?;
    reader.seek(SeekFrom::Start(start)).ok()?;
    match len {
        4 => {
            let mut buf = [0_u8; 4];
            reader.read_exact(&mut buf).ok()?;
            let v = f64::from(f32::from_be_bytes(buf));
            v.is_finite().then_some(v)
        }
        8 => {
            let mut buf = [0_u8; 8];
            reader.read_exact(&mut buf).ok()?;
            let v = f64::from_be_bytes(buf);
            v.is_finite().then_some(v)
        }
        _ => None,
    }
}

pub(super) fn parse_ebml<R: Read + Seek>(reader: &mut R, file_len: u64) -> Option<VideoDetails> {
    let ebml_header = read_ebml_element(reader, 0, file_len)?;
    if ebml_header.id != EBML_HEADER_ID {
        return None;
    }
    let seg_pos = ebml_header.data_end?;
    let segment = read_ebml_element(reader, seg_pos, file_len)?;
    if segment.id != EBML_SEGMENT_ID {
        return None;
    }
    let seg_start = segment.data_start;
    let seg_end = segment.data_end.unwrap_or(file_len);

    let mut pos = seg_start;
    let mut steps = 0_usize;
    let mut duration_ms: Option<u64> = None;
    let mut dimensions: Option<ImageDimensions> = None;
    let mut seek_info_pos: Option<u64> = None;
    let mut seek_tracks_pos: Option<u64> = None;

    while pos < seg_end && steps < MAX_EBML_ELEMENTS {
        steps += 1;
        let Some(elem) = read_ebml_element(reader, pos, seg_end) else {
            break;
        };
        let elem_end = elem.data_end.unwrap_or(seg_end);
        match elem.id {
            EBML_SEEK_HEAD_ID => {
                parse_ebml_seek_head(
                    reader,
                    elem.data_start,
                    elem_end,
                    seg_start,
                    &mut seek_info_pos,
                    &mut seek_tracks_pos,
                );
            }
            EBML_INFO_ID if duration_ms.is_none() => {
                duration_ms = parse_ebml_info(reader, elem.data_start, elem_end);
            }
            EBML_TRACKS_ID if dimensions.is_none() => {
                dimensions = parse_ebml_tracks(reader, elem.data_start, elem_end);
            }
            EBML_CLUSTER_ID => break,
            _ => {}
        }
        if duration_ms.is_some() && dimensions.is_some() {
            break;
        }
        if elem.data_end.is_none() || elem_end <= pos {
            break;
        }
        pos = elem_end;
    }

    if duration_ms.is_none()
        && let Some(info_pos) = seek_info_pos
        && let Some(elem) = read_ebml_element(reader, info_pos, seg_end)
        && elem.id == EBML_INFO_ID
    {
        duration_ms = parse_ebml_info(reader, elem.data_start, elem.data_end.unwrap_or(seg_end));
    }
    if dimensions.is_none()
        && let Some(tracks_pos) = seek_tracks_pos
        && let Some(elem) = read_ebml_element(reader, tracks_pos, seg_end)
        && elem.id == EBML_TRACKS_ID
    {
        dimensions = parse_ebml_tracks(reader, elem.data_start, elem.data_end.unwrap_or(seg_end));
    }

    if dimensions.is_none() && duration_ms.is_none() {
        return None;
    }
    Some(VideoDetails {
        dimensions,
        duration_ms,
    })
}

fn parse_ebml_seek_head<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    seg_start: u64,
    info_pos: &mut Option<u64>,
    tracks_pos: &mut Option<u64>,
) {
    let mut pos = start;
    let mut steps = 0_usize;
    while pos < end && steps < MAX_EBML_SUB_ELEMENTS {
        steps += 1;
        let Some(elem) = read_ebml_element(reader, pos, end) else {
            break;
        };
        let Some(elem_end) = elem.data_end else {
            break;
        };
        if elem.id == EBML_SEEK_ID {
            let mut sub_pos = elem.data_start;
            let mut target_id: Option<u32> = None;
            let mut rel_pos: Option<u64> = None;
            let mut sub_steps = 0_usize;
            while sub_pos < elem_end && sub_steps < 16 {
                sub_steps += 1;
                let Some(sub) = read_ebml_element(reader, sub_pos, elem_end) else {
                    break;
                };
                let Some(sub_end) = sub.data_end else {
                    break;
                };
                if sub.id == EBML_SEEK_TARGET_ID {
                    target_id = read_ebml_uint(reader, sub.data_start, sub_end)
                        .and_then(|v| u32::try_from(v).ok());
                } else if sub.id == EBML_SEEK_POSITION_ID {
                    rel_pos = read_ebml_uint(reader, sub.data_start, sub_end);
                }
                if sub_end <= sub_pos {
                    break;
                }
                sub_pos = sub_end;
            }
            if let (Some(tid), Some(offset)) = (target_id, rel_pos)
                && let Some(abs) = seg_start.checked_add(offset)
            {
                if tid == EBML_INFO_ID && info_pos.is_none() {
                    *info_pos = Some(abs);
                } else if tid == EBML_TRACKS_ID && tracks_pos.is_none() {
                    *tracks_pos = Some(abs);
                }
            }
        }
        if elem_end <= pos {
            break;
        }
        pos = elem_end;
    }
}

fn parse_ebml_info<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Option<u64> {
    let mut pos = start;
    let mut steps = 0_usize;
    let mut timestamp_scale = DEFAULT_EBML_TIMESTAMP_SCALE_NS;
    let mut raw_duration: Option<f64> = None;

    while pos < end && steps < MAX_EBML_SUB_ELEMENTS {
        steps += 1;
        let Some(elem) = read_ebml_element(reader, pos, end) else {
            break;
        };
        let Some(elem_end) = elem.data_end else {
            break;
        };
        match elem.id {
            EBML_TIMESTAMP_SCALE_ID => {
                if let Some(scale) = read_ebml_uint(reader, elem.data_start, elem_end)
                    && scale > 0
                {
                    timestamp_scale = scale;
                }
            }
            EBML_DURATION_ID => {
                raw_duration = read_ebml_float(reader, elem.data_start, elem_end);
            }
            _ => {}
        }
        if elem_end <= pos {
            break;
        }
        pos = elem_end;
    }

    let duration = raw_duration?;
    if !duration.is_finite() || duration < 0.0 {
        return None;
    }
    let scale_f64 = f64::from(u32::try_from(timestamp_scale.min(u64::from(u32::MAX))).ok()?);
    let ms = (duration * scale_f64 / 1_000_000.0).round();
    if !ms.is_finite() || ms < 0.0 || ms > 1e15 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some(ms as u64)
}

fn parse_ebml_tracks<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
) -> Option<ImageDimensions> {
    let mut pos = start;
    let mut steps = 0_usize;
    while pos < end && steps < MAX_EBML_SUB_ELEMENTS {
        steps += 1;
        let Some(elem) = read_ebml_element(reader, pos, end) else {
            break;
        };
        let Some(elem_end) = elem.data_end else {
            break;
        };
        if elem.id == EBML_TRACK_ENTRY_ID
            && let Some(dims) = parse_ebml_track_entry(reader, elem.data_start, elem_end)
        {
            return Some(dims);
        }
        if elem_end <= pos {
            break;
        }
        pos = elem_end;
    }
    None
}

fn parse_ebml_track_entry<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
) -> Option<ImageDimensions> {
    let mut pos = start;
    let mut steps = 0_usize;
    let mut is_video = false;
    let mut video_dims: Option<ImageDimensions> = None;

    while pos < end && steps < MAX_EBML_SUB_ELEMENTS {
        steps += 1;
        let Some(elem) = read_ebml_element(reader, pos, end) else {
            break;
        };
        let Some(elem_end) = elem.data_end else {
            break;
        };
        match elem.id {
            EBML_TRACK_TYPE_ID => {
                is_video = read_ebml_uint(reader, elem.data_start, elem_end) == Some(1);
            }
            EBML_VIDEO_ID => {
                video_dims = parse_ebml_video(reader, elem.data_start, elem_end);
            }
            _ => {}
        }
        if elem_end <= pos {
            break;
        }
        pos = elem_end;
    }

    if is_video { video_dims } else { None }
}

fn parse_ebml_video<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
) -> Option<ImageDimensions> {
    let mut pos = start;
    let mut steps = 0_usize;
    let mut pixel_w: Option<u32> = None;
    let mut pixel_h: Option<u32> = None;
    let mut display_w: Option<u32> = None;
    let mut display_h: Option<u32> = None;
    let mut display_unit: u64 = 0;
    let mut roll_swapped = false;

    while pos < end && steps < MAX_EBML_SUB_ELEMENTS {
        steps += 1;
        let Some(elem) = read_ebml_element(reader, pos, end) else {
            break;
        };
        let Some(elem_end) = elem.data_end else {
            break;
        };
        match elem.id {
            EBML_PIXEL_WIDTH_ID => {
                pixel_w = read_ebml_uint(reader, elem.data_start, elem_end)
                    .and_then(|v| u32::try_from(v).ok());
            }
            EBML_PIXEL_HEIGHT_ID => {
                pixel_h = read_ebml_uint(reader, elem.data_start, elem_end)
                    .and_then(|v| u32::try_from(v).ok());
            }
            EBML_DISPLAY_WIDTH_ID => {
                display_w = read_ebml_uint(reader, elem.data_start, elem_end)
                    .and_then(|v| u32::try_from(v).ok());
            }
            EBML_DISPLAY_HEIGHT_ID => {
                display_h = read_ebml_uint(reader, elem.data_start, elem_end)
                    .and_then(|v| u32::try_from(v).ok());
            }
            EBML_DISPLAY_UNIT_ID => {
                if let Some(unit) = read_ebml_uint(reader, elem.data_start, elem_end) {
                    display_unit = unit;
                }
            }
            EBML_PROJECTION_ID => {
                roll_swapped = parse_ebml_projection_swapped(reader, elem.data_start, elem_end);
            }
            _ => {}
        }
        if elem_end <= pos {
            break;
        }
        pos = elem_end;
    }

    let (w, h) = match (pixel_w, pixel_h) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
        _ if display_unit == 0 => match (display_w, display_h) {
            (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
            _ => return None,
        },
        _ => return None,
    };
    if roll_swapped {
        Some(ImageDimensions {
            width: h,
            height: w,
        })
    } else {
        Some(ImageDimensions {
            width: w,
            height: h,
        })
    }
}

fn parse_ebml_projection_swapped<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> bool {
    let mut pos = start;
    let mut steps = 0_usize;
    while pos < end && steps < 32 {
        steps += 1;
        let Some(elem) = read_ebml_element(reader, pos, end) else {
            break;
        };
        let Some(elem_end) = elem.data_end else {
            break;
        };
        if elem.id == EBML_PROJECTION_POSE_ROLL_ID
            && let Some(roll) = read_ebml_float(reader, elem.data_start, elem_end)
        {
            let norm = roll.abs().rem_euclid(180.0);
            return (norm - 90.0).abs() < 45.0;
        }
        if elem_end <= pos {
            break;
        }
        pos = elem_end;
    }
    false
}
