use std::io::{Read, Seek, SeekFrom};

use super::{compute_bitrate_kbps, read_u32_be, sanitize_bitrate_kbps, skip_id3v2_tag};

const MAX_SCAN_BYTES: usize = 64 * 1024;

const BITRATE_MPEG1_L1: [u32; 15] = [
    0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
];
const BITRATE_MPEG1_L2: [u32; 15] = [
    0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
];
const BITRATE_MPEG1_L3: [u32; 15] = [
    0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
];
const BITRATE_MPEG2_L1: [u32; 15] = [
    0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
];
const BITRATE_MPEG2_L23: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

const SAMPLE_RATE_MPEG1: [u32; 3] = [44_100, 48_000, 32_000];
const SAMPLE_RATE_MPEG2: [u32; 3] = [22_050, 24_000, 16_000];
const SAMPLE_RATE_MPEG25: [u32; 3] = [11_025, 12_000, 8_000];

#[derive(Debug, Clone, Copy)]
struct MpegFrameHeader {
    version_bits: u8,
    layer_bits: u8,
    bitrate_kbps: u32,
    sample_rate: u32,
    samples_per_frame: u32,
    frame_len: usize,
    mono: bool,
}

fn parse_frame_header(bytes: [u8; 4]) -> Option<MpegFrameHeader> {
    if bytes[0] != 0xFF || (bytes[1] & 0xE0) != 0xE0 {
        return None;
    }
    let version_bits = (bytes[1] >> 3) & 0x03;
    let layer_bits = (bytes[1] >> 1) & 0x03;
    if version_bits == 1 || layer_bits == 0 {
        return None;
    }
    let bitrate_idx = usize::from((bytes[2] >> 4) & 0x0F);
    let sample_idx = usize::from((bytes[2] >> 2) & 0x03);
    if bitrate_idx == 0 {
        return None;
    }
    let padding = u32::from((bytes[2] >> 1) & 0x01);
    let mono = ((bytes[3] >> 6) & 0x03) == 3;
    let bitrate_kbps = match (version_bits, layer_bits) {
        (3, 3) => *BITRATE_MPEG1_L1.get(bitrate_idx)?,
        (3, 2) => *BITRATE_MPEG1_L2.get(bitrate_idx)?,
        (3, 1) => *BITRATE_MPEG1_L3.get(bitrate_idx)?,
        (0 | 2, 3) => *BITRATE_MPEG2_L1.get(bitrate_idx)?,
        (0 | 2, 1 | 2) => *BITRATE_MPEG2_L23.get(bitrate_idx)?,
        _ => return None,
    };
    let sample_rate = match version_bits {
        3 => *SAMPLE_RATE_MPEG1.get(sample_idx)?,
        2 => *SAMPLE_RATE_MPEG2.get(sample_idx)?,
        0 => *SAMPLE_RATE_MPEG25.get(sample_idx)?,
        _ => return None,
    };
    let samples_per_frame = match (version_bits, layer_bits) {
        (_, 3) => 384,
        (_, 2) | (3, 1) => 1_152,
        (0 | 2, 1) => 576,
        _ => return None,
    };
    let frame_len_u64 = if layer_bits == 3 {
        let base = u64::from(bitrate_kbps).saturating_mul(12_000) / u64::from(sample_rate);
        base.saturating_add(u64::from(padding)).saturating_mul(4)
    } else {
        let coeff = if samples_per_frame == 576 {
            72_000
        } else {
            144_000
        };
        (u64::from(bitrate_kbps).saturating_mul(coeff) / u64::from(sample_rate))
            .saturating_add(u64::from(padding))
    };
    let frame_len = usize::try_from(frame_len_u64).ok()?;
    if frame_len < 4 {
        return None;
    }
    Some(MpegFrameHeader {
        version_bits,
        layer_bits,
        bitrate_kbps,
        sample_rate,
        samples_per_frame,
        frame_len,
        mono,
    })
}

fn check_second_frame<R: Read + Seek>(
    reader: &mut R,
    second_offset: u64,
    file_len: u64,
    first: MpegFrameHeader,
) -> bool {
    let Some(end) = second_offset.checked_add(4) else {
        return false;
    };
    if end > file_len {
        return true;
    }
    if reader.seek(SeekFrom::Start(second_offset)).is_err() {
        return false;
    }
    let mut hdr = [0_u8; 4];
    if reader.read_exact(&mut hdr).is_err() {
        return false;
    }
    parse_frame_header(hdr).is_some_and(|next| {
        next.version_bits == first.version_bits
            && next.layer_bits == first.layer_bits
            && next.sample_rate == first.sample_rate
    })
}

fn parse_vbr_bitrate_kbps(frame: &[u8], header: MpegFrameHeader, audio_len: u64) -> Option<u32> {
    let side_info_len = match (header.version_bits, header.mono) {
        (3, true) => 17,
        (3, false) => 32,
        (_, true) => 9,
        (_, false) => 17,
    };
    let xing_offset = 4_usize.checked_add(side_info_len)?;
    if let Some(tag) = frame.get(xing_offset..xing_offset.checked_add(4)?)
        && tag == b"Xing"
        && let Some(flags) = read_u32_be(frame, xing_offset.checked_add(4)?)
    {
        let mut cursor = xing_offset.checked_add(8)?;
        let frames = if flags & 0x01 != 0 {
            let value = read_u32_be(frame, cursor)?;
            cursor = cursor.checked_add(4)?;
            Some(value)
        } else {
            None
        };
        let bytes = if flags & 0x02 != 0 {
            Some(u64::from(read_u32_be(frame, cursor)?))
        } else {
            None
        };
        if let Some(frame_count) = frames.filter(|&count| count > 0) {
            let total_bytes = bytes.filter(|&b| b > 0).unwrap_or(audio_len);
            let total_samples =
                u64::from(frame_count).checked_mul(u64::from(header.samples_per_frame))?;
            return compute_bitrate_kbps(total_bytes, u64::from(header.sample_rate), total_samples);
        }
    }
    let vbri_offset = 36_usize;
    if frame.get(vbri_offset..vbri_offset + 4) == Some(b"VBRI")
        && let Some(bytes) = read_u32_be(frame, vbri_offset + 10)
        && let Some(frames) = read_u32_be(frame, vbri_offset + 14)
        && frames > 0
    {
        let total_bytes = if bytes > 0 {
            u64::from(bytes)
        } else {
            audio_len
        };
        let total_samples = u64::from(frames).checked_mul(u64::from(header.samples_per_frame))?;
        return compute_bitrate_kbps(total_bytes, u64::from(header.sample_rate), total_samples);
    }
    None
}

pub(super) fn parse_mp3_bitrate_kbps<R: Read + Seek>(reader: &mut R, file_len: u64) -> Option<u32> {
    let start = skip_id3v2_tag(reader, file_len)?;
    if start >= file_len {
        return None;
    }
    let scan_len =
        usize::try_from(file_len.saturating_sub(start).min(MAX_SCAN_BYTES as u64)).ok()?;
    if scan_len < 4 {
        return None;
    }
    reader.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = vec![0_u8; scan_len];
    reader.read_exact(&mut buf).ok()?;

    for idx in 0..=scan_len.saturating_sub(4) {
        let hdr_bytes: [u8; 4] = buf.get(idx..idx + 4)?.try_into().ok()?;
        let Some(header) = parse_frame_header(hdr_bytes) else {
            continue;
        };
        let frame_start = start.checked_add(u64::try_from(idx).ok()?)?;
        let next_offset = frame_start.checked_add(u64::try_from(header.frame_len).ok()?)?;
        if !check_second_frame(reader, next_offset, file_len, header) {
            continue;
        }
        let audio_len = file_len.saturating_sub(frame_start);
        if let Some(frame_end) = idx.checked_add(header.frame_len)
            && let Some(frame_slice) = buf.get(idx..frame_end)
            && let Some(vbr) = parse_vbr_bitrate_kbps(frame_slice, header, audio_len)
        {
            return Some(vbr);
        }
        return sanitize_bitrate_kbps(header.bitrate_kbps);
    }
    None
}
