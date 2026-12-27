use std::io::{Read, Seek, SeekFrom};

use super::{bps_to_kbps, compute_bitrate_kbps, read_u32_be, read_u64_be, skip_id3v2_tag};

const MAX_BOX_STEPS: usize = 512;
const MAX_STSD_BYTES: usize = 64 * 1024;
const MAX_ADTS_SCAN_BYTES: usize = 32 * 1024;
const MAX_ADTS_SAMPLE_FRAMES: usize = 16;

const ADTS_SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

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
    (box_end >= payload_start).then_some(BoxHeader {
        fourcc,
        payload_start,
        box_end,
    })
}

fn read_descriptor_len(data: &[u8], pos: &mut usize) -> Option<usize> {
    let mut len = 0_usize;
    for _ in 0..4 {
        let byte = *data.get(*pos)?;
        *pos += 1;
        len = (len << 7) | usize::from(byte & 0x7F);
        if byte & 0x80 == 0 {
            return Some(len);
        }
    }
    Some(len)
}

fn parse_esds_bitrate_kbps(payload: &[u8]) -> Option<u32> {
    if payload.len() < 12 {
        return None;
    }
    let mut pos = 4_usize;
    while pos < payload.len() {
        let tag = *payload.get(pos)?;
        pos += 1;
        let len = read_descriptor_len(payload, &mut pos)?;
        let desc_end = pos.checked_add(len)?.min(payload.len());
        if tag == 0x03 {
            if pos.checked_add(3)? > desc_end {
                return None;
            }
            let flags = *payload.get(pos + 2)?;
            pos += 3;
            if flags & 0x80 != 0 {
                pos = pos.checked_add(2)?;
            }
            if flags & 0x40 != 0 {
                let url_len = usize::from(*payload.get(pos)?);
                pos = pos.checked_add(1)?.checked_add(url_len)?;
            }
            if flags & 0x20 != 0 {
                pos = pos.checked_add(2)?;
            }
            continue;
        }
        if tag == 0x04 {
            let max_bps = u64::from(read_u32_be(payload, pos.checked_add(5)?)?);
            let avg_bps = u64::from(read_u32_be(payload, pos.checked_add(9)?)?);
            if avg_bps > 0 {
                return bps_to_kbps(avg_bps);
            }
            if max_bps > 0 {
                return bps_to_kbps(max_bps);
            }
            return None;
        }
        pos = desc_end;
    }
    None
}

fn parse_stsd_audio_bitrate_kbps(data: &[u8]) -> Option<u32> {
    if data.len() < 16 {
        return None;
    }
    let entry_count = read_u32_be(data, 4)?.min(8);
    let mut pos = 8_usize;
    for _ in 0..entry_count {
        let size = usize::try_from(read_u32_be(data, pos)?).ok()?;
        let fourcc = data.get(pos.checked_add(4)?..pos.checked_add(8)?)?;
        if size < 36 || pos.checked_add(size)? > data.len() {
            break;
        }
        let entry_end = pos + size;
        if fourcc == b"mp4a" || fourcc == b"alac" || fourcc == b"Opus" || fourcc == b"fLaC" {
            let mut sub = pos + 36;
            while sub.checked_add(8).is_some_and(|e| e <= entry_end) {
                let sub_size = usize::try_from(read_u32_be(data, sub)?).ok()?;
                let sub_fourcc = data.get(sub.checked_add(4)?..sub.checked_add(8)?)?;
                if sub_size < 8 || sub.checked_add(sub_size)? > entry_end {
                    break;
                }
                let sub_payload = data.get(sub.checked_add(8)?..sub.checked_add(sub_size)?)?;
                if sub_fourcc == b"esds"
                    && let Some(kbps) = parse_esds_bitrate_kbps(sub_payload)
                {
                    return Some(kbps);
                }
                if sub_fourcc == b"btrt"
                    && let Some(max_bps) = read_u32_be(sub_payload, 4)
                    && let Some(avg_bps) = read_u32_be(sub_payload, 8)
                {
                    let chosen = if avg_bps > 0 { avg_bps } else { max_bps };
                    if let Some(kbps) = bps_to_kbps(u64::from(chosen)) {
                        return Some(kbps);
                    }
                }
                sub += sub_size;
            }
        }
        pos = entry_end;
    }
    None
}

fn parse_mdhd_duration_ms<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Option<u64> {
    let len = usize::try_from(end.checked_sub(start)?).ok()?;
    if !(24..=64).contains(&len) {
        return None;
    }
    reader.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = vec![0_u8; len];
    reader.read_exact(&mut buf).ok()?;
    let version = *buf.first()?;
    let (timescale, duration) = if version == 1 && buf.len() >= 32 {
        (u64::from(read_u32_be(&buf, 20)?), read_u64_be(&buf, 24)?)
    } else if version == 0 && buf.len() >= 20 {
        (
            u64::from(read_u32_be(&buf, 12)?),
            u64::from(read_u32_be(&buf, 16)?),
        )
    } else {
        return None;
    };
    if timescale == 0 || duration == 0 {
        return None;
    }
    let ms = u128::from(duration).checked_mul(1_000)? / u128::from(timescale);
    u64::try_from(ms).ok().filter(|&v| v > 0)
}

fn scan_audio_container<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    depth: u8,
) -> (Option<u32>, Option<u64>) {
    if depth > 6 {
        return (None, None);
    }
    let mut pos = start;
    let mut steps = 0_usize;
    let mut found_kbps = None;
    let mut found_duration_ms = None;

    while pos < end && steps < MAX_BOX_STEPS {
        steps += 1;
        let Some(header) = read_box_header(reader, pos, end) else {
            break;
        };
        match &header.fourcc {
            b"trak" | b"mdia" | b"minf" | b"stbl" => {
                let (k, d) =
                    scan_audio_container(reader, header.payload_start, header.box_end, depth + 1);
                if found_kbps.is_none() {
                    found_kbps = k;
                }
                if found_duration_ms.is_none() {
                    found_duration_ms = d;
                }
                if found_kbps.is_some() {
                    return (found_kbps, found_duration_ms);
                }
            }
            b"stsd" => {
                let len = header.box_end.saturating_sub(header.payload_start);
                if let Ok(n) = usize::try_from(len)
                    && n <= MAX_STSD_BYTES
                    && reader.seek(SeekFrom::Start(header.payload_start)).is_ok()
                {
                    let mut buf = vec![0_u8; n];
                    if reader.read_exact(&mut buf).is_ok() {
                        found_kbps = parse_stsd_audio_bitrate_kbps(&buf);
                        if found_kbps.is_some() {
                            return (found_kbps, found_duration_ms);
                        }
                    }
                }
            }
            b"mdhd" | b"mvhd" if found_duration_ms.is_none() => {
                found_duration_ms =
                    parse_mdhd_duration_ms(reader, header.payload_start, header.box_end);
            }
            _ => {}
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }
    (found_kbps, found_duration_ms)
}

pub(super) fn parse_m4a_bitrate_kbps<R: Read + Seek>(reader: &mut R, file_len: u64) -> Option<u32> {
    let mut pos = 0_u64;
    let mut steps = 0_usize;
    let mut moov_duration_ms = None;
    let mut mdat_bytes = 0_u64;

    while pos < file_len && steps < MAX_BOX_STEPS {
        steps += 1;
        let header = read_box_header(reader, pos, file_len)?;
        if &header.fourcc == b"moov" {
            let (k, d) = scan_audio_container(reader, header.payload_start, header.box_end, 0);
            moov_duration_ms = d;
            if k.is_some() {
                return k;
            }
        } else if &header.fourcc == b"mdat" {
            mdat_bytes =
                mdat_bytes.saturating_add(header.box_end.saturating_sub(header.payload_start));
        }
        if header.box_end <= pos {
            break;
        }
        pos = header.box_end;
    }

    if let Some(duration_ms) = moov_duration_ms {
        let payload = if mdat_bytes > 0 { mdat_bytes } else { file_len };
        let bps = u128::from(payload)
            .checked_mul(8_000)?
            .checked_div(u128::from(duration_ms))?;
        return bps_to_kbps(u64::try_from(bps).ok()?);
    }
    None
}

pub(super) fn parse_adts_aac_bitrate_kbps<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
) -> Option<u32> {
    let start = skip_id3v2_tag(reader, file_len)?;
    if start >= file_len {
        return None;
    }
    let scan_len = usize::try_from(
        file_len
            .saturating_sub(start)
            .min(MAX_ADTS_SCAN_BYTES as u64),
    )
    .ok()?;
    if scan_len < 7 {
        return None;
    }
    reader.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = vec![0_u8; scan_len];
    reader.read_exact(&mut buf).ok()?;

    let mut pos = 0_usize;
    while let Some(&[b0, b1]) = buf.get(pos..pos + 2) {
        if b0 == 0xFF && (b1 & 0xF6) == 0xF0 {
            break;
        }
        pos += 1;
    }
    let mut total_bytes = 0_u64;
    let mut total_samples = 0_u64;
    let mut sample_rate = 0_u64;
    let mut frames = 0_usize;

    while let Some(hdr) = buf.get(pos..pos + 7)
        && frames < MAX_ADTS_SAMPLE_FRAMES
    {
        let h: [u8; 7] = hdr.try_into().ok()?;
        if h[0] != 0xFF || (h[1] & 0xF6) != 0xF0 {
            break;
        }
        let sr_idx = usize::from((h[2] >> 2) & 0x0F);
        let Some(&sr) = ADTS_SAMPLE_RATES.get(sr_idx) else {
            break;
        };
        let frame_len = (usize::from(h[3] & 0x03) << 11)
            | (usize::from(h[4]) << 3)
            | usize::from((h[5] >> 5) & 0x07);
        let blocks = u64::from(h[6] & 0x03).saturating_add(1);
        if frame_len < 7 || pos.checked_add(frame_len).is_none_or(|end| end > scan_len) {
            break;
        }
        if sample_rate == 0 {
            sample_rate = u64::from(sr);
        } else if sample_rate != u64::from(sr) {
            break;
        }
        total_bytes = total_bytes.saturating_add(u64::try_from(frame_len).ok()?);
        total_samples = total_samples.saturating_add(blocks.saturating_mul(1_024));
        frames += 1;
        pos += frame_len;
    }
    if frames == 0 {
        return None;
    }
    compute_bitrate_kbps(total_bytes, sample_rate, total_samples)
}
