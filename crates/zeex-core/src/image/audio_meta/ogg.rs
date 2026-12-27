use std::io::{Read, Seek, SeekFrom};

use super::{
    bps_to_kbps, compute_bitrate_kbps, read_i32_le, read_u16_le, read_u32_le, read_u64_le,
};

const MAX_OGG_TAIL_BYTES: usize = 64 * 1024;
const OPUS_SAMPLE_RATE: u64 = 48_000;

fn read_first_ogg_page_payload<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
) -> Option<(u32, Vec<u8>)> {
    if file_len < 27 {
        return None;
    }
    reader.seek(SeekFrom::Start(0)).ok()?;
    let mut hdr = [0_u8; 27];
    reader.read_exact(&mut hdr).ok()?;
    if hdr.get(0..4) != Some(b"OggS") {
        return None;
    }
    let serial = read_u32_le(&hdr, 14)?;
    let segments = usize::from(hdr[26]);
    let seg_end = 27_u64.checked_add(u64::try_from(segments).ok()?)?;
    if seg_end > file_len {
        return None;
    }
    let mut table = vec![0_u8; segments];
    reader.read_exact(&mut table).ok()?;
    let payload_len: usize = table.iter().map(|&b| usize::from(b)).sum();
    if payload_len == 0 || payload_len > MAX_OGG_TAIL_BYTES {
        return None;
    }
    if seg_end.checked_add(u64::try_from(payload_len).ok()?)? > file_len {
        return None;
    }
    let mut payload = vec![0_u8; payload_len];
    reader.read_exact(&mut payload).ok()?;
    Some((serial, payload))
}

fn find_last_ogg_granule<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    serial: u32,
) -> Option<u64> {
    let read_len = usize::try_from(file_len.min(MAX_OGG_TAIL_BYTES as u64)).ok()?;
    if read_len < 27 {
        return None;
    }
    let start = file_len.saturating_sub(u64::try_from(read_len).ok()?);
    reader.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = vec![0_u8; read_len];
    reader.read_exact(&mut tail).ok()?;

    let mut idx = read_len.saturating_sub(27);
    loop {
        if tail.get(idx..idx + 4) == Some(b"OggS")
            && read_u32_le(&tail, idx + 14) == Some(serial)
            && let Some(granule) = read_u64_le(&tail, idx + 6)
            && granule != u64::MAX
            && granule > 0
        {
            return Some(granule);
        }
        if idx == 0 {
            break;
        }
        idx -= 1;
    }
    None
}

pub(super) fn parse_ogg_bitrate_kbps<R: Read + Seek>(reader: &mut R, file_len: u64) -> Option<u32> {
    let (serial, payload) = read_first_ogg_page_payload(reader, file_len)?;
    if payload.len() >= 29 && payload.get(0..7) == Some(b"\x01vorbis") {
        let sample_rate = u64::from(read_u32_le(&payload, 12)?);
        let bitrate_max = read_i32_le(&payload, 16)?;
        let bitrate_nom = read_i32_le(&payload, 20)?;
        let bitrate_min = read_i32_le(&payload, 24)?;
        if bitrate_nom > 0
            && let Ok(bps) = u64::try_from(bitrate_nom)
            && let Some(kbps) = bps_to_kbps(bps)
        {
            return Some(kbps);
        }
        if bitrate_min > 0 && bitrate_max > 0 {
            let avg = i64::midpoint(i64::from(bitrate_min), i64::from(bitrate_max));
            if let Ok(bps) = u64::try_from(avg)
                && let Some(kbps) = bps_to_kbps(bps)
            {
                return Some(kbps);
            }
        }
        let granule = find_last_ogg_granule(reader, file_len, serial)?;
        return compute_bitrate_kbps(file_len, sample_rate, granule);
    }
    if payload.len() >= 19 && payload.get(0..8) == Some(b"OpusHead") {
        let pre_skip = u64::from(read_u16_le(&payload, 10)?);
        let granule = find_last_ogg_granule(reader, file_len, serial)?;
        let total_samples = granule.checked_sub(pre_skip)?;
        return compute_bitrate_kbps(file_len, OPUS_SAMPLE_RATE, total_samples);
    }
    None
}
