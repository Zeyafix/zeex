use std::io::{Read, Seek, SeekFrom};

use crate::fs::{ImageDimensions, VideoDetails};

const MAX_RIFF_CHUNKS: usize = 256;

pub(super) fn parse_avi<R: Read + Seek>(reader: &mut R, file_len: u64) -> Option<VideoDetails> {
    let mut header = [0_u8; 12];
    reader.seek(SeekFrom::Start(0)).ok()?;
    reader.read_exact(&mut header).ok()?;
    if &header[0..4] != b"RIFF" || &header[8..12] != b"AVI " {
        return None;
    }
    let riff_size = u64::from(u32::from_le_bytes([
        header[4], header[5], header[6], header[7],
    ]));
    let riff_end = riff_size.saturating_add(8).min(file_len);
    let mut pos = 12_u64;
    let mut steps = 0_usize;

    while pos.saturating_add(8) <= riff_end && steps < MAX_RIFF_CHUNKS {
        steps += 1;
        reader.seek(SeekFrom::Start(pos)).ok()?;
        let mut chunk = [0_u8; 8];
        reader.read_exact(&mut chunk).ok()?;
        let id = [chunk[0], chunk[1], chunk[2], chunk[3]];
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        let data_start = pos.checked_add(8)?;
        let data_end = data_start.saturating_add(size).min(riff_end);
        let next_pos = data_start.saturating_add(size.saturating_add(size & 1));
        if &id == b"LIST" && size >= 4 {
            let mut list_type = [0_u8; 4];
            reader.read_exact(&mut list_type).ok()?;
            if &list_type == b"hdrl" {
                return parse_avi_hdrl(reader, data_start.saturating_add(4), data_end);
            }
        }
        if next_pos <= pos {
            break;
        }
        pos = next_pos;
    }
    None
}

fn parse_avi_hdrl<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Option<VideoDetails> {
    let mut pos = start;
    let mut steps = 0_usize;
    let mut dimensions: Option<ImageDimensions> = None;
    let mut avih_duration_ms: Option<u64> = None;
    let mut strh_duration_ms: Option<u64> = None;

    while pos.saturating_add(8) <= end && steps < MAX_RIFF_CHUNKS {
        steps += 1;
        reader.seek(SeekFrom::Start(pos)).ok()?;
        let mut chunk = [0_u8; 8];
        reader.read_exact(&mut chunk).ok()?;
        let id = [chunk[0], chunk[1], chunk[2], chunk[3]];
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        let data_start = pos.checked_add(8)?;
        let data_end = data_start.saturating_add(size).min(end);
        let next_pos = data_start.saturating_add(size.saturating_add(size & 1));
        if &id == b"avih" && size >= 40 {
            let mut buf = [0_u8; 40];
            reader.read_exact(&mut buf).ok()?;
            let usec_per_frame = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
            let total_frames = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);
            let width = u32::from_le_bytes([buf[32], buf[33], buf[34], buf[35]]);
            let height = u32::from_le_bytes([buf[36], buf[37], buf[38], buf[39]]);
            if width > 0 && height > 0 {
                dimensions = Some(ImageDimensions { width, height });
            }
            if usec_per_frame > 0 && total_frames > 0 {
                let ms = u128::from(total_frames)
                    .saturating_mul(u128::from(usec_per_frame))
                    .saturating_add(500)
                    / 1_000;
                avih_duration_ms = u64::try_from(ms).ok();
            }
        } else if &id == b"LIST" && size >= 4 {
            let mut list_type = [0_u8; 4];
            reader.read_exact(&mut list_type).ok()?;
            if &list_type == b"strl" && strh_duration_ms.is_none() {
                strh_duration_ms =
                    parse_avi_strl_video_duration(reader, data_start.saturating_add(4), data_end);
            }
        }
        if next_pos <= pos {
            break;
        }
        pos = next_pos;
    }

    let duration_ms = strh_duration_ms.or(avih_duration_ms);
    if dimensions.is_none() && duration_ms.is_none() {
        return None;
    }
    Some(VideoDetails {
        dimensions,
        duration_ms,
    })
}

fn parse_avi_strl_video_duration<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
) -> Option<u64> {
    let mut pos = start;
    let mut steps = 0_usize;
    while pos.saturating_add(8) <= end && steps < MAX_RIFF_CHUNKS {
        steps += 1;
        reader.seek(SeekFrom::Start(pos)).ok()?;
        let mut chunk = [0_u8; 8];
        reader.read_exact(&mut chunk).ok()?;
        let id = [chunk[0], chunk[1], chunk[2], chunk[3]];
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        let data_start = pos.checked_add(8)?;
        let next_pos = data_start.saturating_add(size.saturating_add(size & 1));
        if &id == b"strh" && size >= 36 {
            let mut buf = [0_u8; 36];
            reader.read_exact(&mut buf).ok()?;
            if &buf[0..4] != b"vids" {
                return None;
            }
            let scale = u32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]);
            let rate = u32::from_le_bytes([buf[24], buf[25], buf[26], buf[27]]);
            let length = u32::from_le_bytes([buf[32], buf[33], buf[34], buf[35]]);
            if scale > 0 && rate > 0 && length > 0 {
                let ms = u128::from(length)
                    .saturating_mul(u128::from(scale))
                    .saturating_mul(1_000)
                    .saturating_add(u128::from(rate) / 2)
                    / u128::from(rate);
                return u64::try_from(ms).ok();
            }
            return None;
        }
        if next_pos <= pos {
            break;
        }
        pos = next_pos;
    }
    None
}
