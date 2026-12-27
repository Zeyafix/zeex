use std::io::{Read, Seek, SeekFrom};

use super::{bps_to_kbps, compute_bitrate_kbps, read_u16_le, read_u32_le, skip_id3v2_tag};

const MAX_FLAC_BLOCKS: usize = 64;
const MAX_WAV_CHUNKS: usize = 128;

pub(super) fn parse_flac_bitrate_kbps<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
) -> Option<u32> {
    let start = skip_id3v2_tag(reader, file_len)?;
    if start.checked_add(4)? > file_len {
        return None;
    }
    reader.seek(SeekFrom::Start(start)).ok()?;
    let mut magic = [0_u8; 4];
    reader.read_exact(&mut magic).ok()?;
    if &magic != b"fLaC" {
        return None;
    }

    let mut pos = start.checked_add(4)?;
    let mut sample_rate = 0_u64;
    let mut total_samples = 0_u64;
    let mut audio_start = None;

    for _ in 0..MAX_FLAC_BLOCKS {
        if pos.checked_add(4)? > file_len {
            break;
        }
        reader.seek(SeekFrom::Start(pos)).ok()?;
        let mut hdr = [0_u8; 4];
        reader.read_exact(&mut hdr).ok()?;
        let is_last = (hdr[0] & 0x80) != 0;
        let block_type = hdr[0] & 0x7F;
        let block_len = (u64::from(hdr[1]) << 16) | (u64::from(hdr[2]) << 8) | u64::from(hdr[3]);
        let data_start = pos.checked_add(4)?;
        let next_pos = data_start.checked_add(block_len)?;
        if next_pos > file_len {
            return None;
        }
        if block_type == 0 && block_len >= 34 {
            let mut info = [0_u8; 34];
            reader.read_exact(&mut info).ok()?;
            sample_rate = (u64::from(info[10]) << 12)
                | (u64::from(info[11]) << 4)
                | (u64::from(info[12]) >> 4);
            total_samples = (u64::from(info[13] & 0x0F) << 32)
                | (u64::from(info[14]) << 24)
                | (u64::from(info[15]) << 16)
                | (u64::from(info[16]) << 8)
                | u64::from(info[17]);
        }
        pos = next_pos;
        if is_last {
            audio_start = Some(pos);
            break;
        }
    }

    let audio_bytes = file_len.saturating_sub(audio_start.unwrap_or(pos));
    compute_bitrate_kbps(audio_bytes, sample_rate, total_samples)
}

pub(super) fn parse_wav_bitrate_kbps<R: Read + Seek>(reader: &mut R, file_len: u64) -> Option<u32> {
    if file_len < 12 {
        return None;
    }
    reader.seek(SeekFrom::Start(0)).ok()?;
    let mut riff = [0_u8; 12];
    reader.read_exact(&mut riff).ok()?;
    let head = riff.get(0..4);
    if (head != Some(b"RIFF") && head != Some(b"RF64")) || riff.get(8..12) != Some(b"WAVE") {
        return None;
    }

    let mut pos = 12_u64;
    for _ in 0..MAX_WAV_CHUNKS {
        if pos.checked_add(8)? > file_len {
            break;
        }
        reader.seek(SeekFrom::Start(pos)).ok()?;
        let mut hdr = [0_u8; 8];
        reader.read_exact(&mut hdr).ok()?;
        let chunk_size = u64::from(read_u32_le(&hdr, 4)?);
        let data_start = pos.checked_add(8)?;
        if hdr.get(0..4) == Some(b"fmt ")
            && chunk_size >= 16
            && data_start.checked_add(16)? <= file_len
        {
            let mut fmt = [0_u8; 16];
            reader.read_exact(&mut fmt).ok()?;
            let channels = u64::from(read_u16_le(&fmt, 2)?);
            let sample_rate = u64::from(read_u32_le(&fmt, 4)?);
            let avg_bytes_per_sec = u64::from(read_u32_le(&fmt, 8)?);
            let bits_per_sample = u64::from(read_u16_le(&fmt, 14)?);
            if avg_bytes_per_sec > 0 {
                return bps_to_kbps(avg_bytes_per_sec.saturating_mul(8));
            }
            let computed = sample_rate
                .saturating_mul(channels)
                .saturating_mul(bits_per_sample);
            return bps_to_kbps(computed);
        }
        let padded = chunk_size.saturating_add(chunk_size & 1);
        let next = data_start.checked_add(padded)?;
        if next <= pos || next > file_len {
            break;
        }
        pos = next;
    }
    None
}
