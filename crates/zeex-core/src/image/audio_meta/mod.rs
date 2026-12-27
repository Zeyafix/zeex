mod flac_wav;
mod m4a_aac;
mod mp3;
mod ogg;

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::fs::AudioDetails;

const MAX_ID3V2_SKIP_BYTES: u64 = 16 * 1024 * 1024;
const MAX_REASONABLE_BITRATE_KBPS: u32 = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudioFormat {
    Mp3,
    Flac,
    Ogg,
    Opus,
    Wav,
    M4a,
    Aac,
}

impl AudioFormat {
    #[must_use]
    pub fn from_extension(ext: &str) -> Option<Self> {
        if ext.eq_ignore_ascii_case("mp3") {
            Some(Self::Mp3)
        } else if ext.eq_ignore_ascii_case("flac") {
            Some(Self::Flac)
        } else if ext.eq_ignore_ascii_case("ogg") || ext.eq_ignore_ascii_case("oga") {
            Some(Self::Ogg)
        } else if ext.eq_ignore_ascii_case("opus") {
            Some(Self::Opus)
        } else if ext.eq_ignore_ascii_case("wav") || ext.eq_ignore_ascii_case("wave") {
            Some(Self::Wav)
        } else if ext.eq_ignore_ascii_case("m4a")
            || ext.eq_ignore_ascii_case("m4b")
            || ext.eq_ignore_ascii_case("mp4a")
        {
            Some(Self::M4a)
        } else if ext.eq_ignore_ascii_case("aac") {
            Some(Self::Aac)
        } else {
            None
        }
    }

    #[must_use]
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        Self::from_extension(ext)
    }
}

pub(crate) fn read_u16_le(slice: &[u8], offset: usize) -> Option<u16> {
    let bytes: [u8; 2] = slice.get(offset..offset.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

pub(crate) fn read_u32_be(slice: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = slice.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

pub(crate) fn read_u32_le(slice: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = slice.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

pub(crate) fn read_i32_le(slice: &[u8], offset: usize) -> Option<i32> {
    let bytes: [u8; 4] = slice.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(i32::from_le_bytes(bytes))
}

pub(crate) fn read_u64_be(slice: &[u8], offset: usize) -> Option<u64> {
    let bytes: [u8; 8] = slice.get(offset..offset.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_be_bytes(bytes))
}

pub(crate) fn read_u64_le(slice: &[u8], offset: usize) -> Option<u64> {
    let bytes: [u8; 8] = slice.get(offset..offset.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

pub(crate) fn sanitize_bitrate_kbps(kbps: u32) -> Option<u32> {
    (kbps > 0 && kbps <= MAX_REASONABLE_BITRATE_KBPS).then_some(kbps)
}

pub(crate) fn bps_to_kbps(bps: u64) -> Option<u32> {
    if bps == 0 {
        return None;
    }
    let rounded = bps.saturating_add(500) / 1_000;
    let kbps = u32::try_from(rounded.max(1)).ok()?;
    sanitize_bitrate_kbps(kbps)
}

pub(crate) fn compute_bitrate_kbps(
    audio_bytes: u64,
    sample_rate: u64,
    total_samples: u64,
) -> Option<u32> {
    if audio_bytes == 0 || sample_rate == 0 || total_samples == 0 {
        return None;
    }
    let bits_times_rate = u128::from(audio_bytes)
        .checked_mul(8)?
        .checked_mul(u128::from(sample_rate))?;
    let denom = u128::from(total_samples).checked_mul(1_000)?;
    let kbps_u128 = bits_times_rate.checked_add(denom / 2)? / denom;
    let kbps = u32::try_from(kbps_u128.max(1)).ok()?;
    sanitize_bitrate_kbps(kbps)
}

pub(crate) fn skip_id3v2_tag<R: Read + Seek>(reader: &mut R, file_len: u64) -> Option<u64> {
    let mut offset = 0_u64;
    for _ in 0..4 {
        if offset.checked_add(10)? > file_len {
            break;
        }
        reader.seek(SeekFrom::Start(offset)).ok()?;
        let mut hdr = [0_u8; 10];
        reader.read_exact(&mut hdr).ok()?;
        if hdr.get(0..3) != Some(b"ID3") || hdr[3] == 0xFF || hdr[4] == 0xFF {
            break;
        }
        if (hdr[6] | hdr[7] | hdr[8] | hdr[9]) & 0x80 != 0 {
            break;
        }
        let tag_size = (u64::from(hdr[6]) << 21)
            | (u64::from(hdr[7]) << 14)
            | (u64::from(hdr[8]) << 7)
            | u64::from(hdr[9]);
        let footer = if hdr[5] & 0x10 != 0 { 10_u64 } else { 0_u64 };
        let next = offset
            .checked_add(10)?
            .checked_add(tag_size)?
            .checked_add(footer)?;
        if next > file_len || next > MAX_ID3V2_SKIP_BYTES {
            return None;
        }
        offset = next;
    }
    Some(offset)
}

pub(crate) fn inspect_audio_metadata_header_only<R: Read + Seek>(
    reader: &mut R,
    format: AudioFormat,
) -> Option<AudioDetails> {
    let file_len = reader.seek(SeekFrom::End(0)).ok()?;
    if file_len < 12 {
        return None;
    }
    reader.seek(SeekFrom::Start(0)).ok()?;
    let bitrate_kbps = match format {
        AudioFormat::Mp3 => mp3::parse_mp3_bitrate_kbps(reader, file_len),
        AudioFormat::Flac => flac_wav::parse_flac_bitrate_kbps(reader, file_len),
        AudioFormat::Wav => flac_wav::parse_wav_bitrate_kbps(reader, file_len),
        AudioFormat::Ogg | AudioFormat::Opus => ogg::parse_ogg_bitrate_kbps(reader, file_len),
        AudioFormat::M4a => m4a_aac::parse_m4a_bitrate_kbps(reader, file_len),
        AudioFormat::Aac => m4a_aac::parse_adts_aac_bitrate_kbps(reader, file_len),
    }?;
    Some(AudioDetails {
        bitrate_kbps: Some(bitrate_kbps),
    })
}
