use std::io::{self, Read};
use std::time::UNIX_EPOCH;

use cap_std::fs::Metadata as CapMetadata;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::fs::STREAM_COPY_BUFFER_BYTES;

const FNV1A_128_OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
const FNV1A_128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct TextRevision {
    pub content_hash: String,
    #[ts(type = "number")]
    pub size_bytes: u64,
    #[ts(type = "number | null")]
    pub modified_unix_secs: Option<u64>,
    pub modified_subsec_nanos: Option<u32>,
}

impl TextRevision {
    #[must_use]
    pub fn etag(&self) -> String {
        format!("{}:{}", self.content_hash, self.size_bytes)
    }

    pub(crate) fn from_bytes_and_metadata(bytes: &[u8], metadata: &CapMetadata) -> Self {
        let content_hash = hash_bytes_hex(bytes);
        let size_bytes = u64::try_from(bytes.len()).unwrap_or(metadata.len());
        Self::from_hash_and_metadata(content_hash, size_bytes, metadata)
    }

    pub(crate) fn from_hash_and_metadata(
        content_hash: String,
        size_bytes: u64,
        metadata: &CapMetadata,
    ) -> Self {
        let (modified_unix_secs, modified_subsec_nanos) = extract_modified_timestamp(metadata);
        Self {
            content_hash,
            size_bytes,
            modified_unix_secs,
            modified_subsec_nanos,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Fnv1a128Hasher {
    state: u128,
}

impl Fnv1a128Hasher {
    const fn new() -> Self {
        Self {
            state: FNV1A_128_OFFSET_BASIS,
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.state ^= u128::from(byte);
            self.state = self.state.wrapping_mul(FNV1A_128_PRIME);
        }
    }

    fn finish_hex(self) -> String {
        format!("{:032x}", self.state)
    }
}

pub(crate) fn hash_bytes_hex(bytes: &[u8]) -> String {
    let mut hasher = Fnv1a128Hasher::new();
    hasher.update(bytes);
    hasher.finish_hex()
}

pub(crate) fn hash_reader_streaming<R: Read>(reader: &mut R) -> io::Result<(String, u64)> {
    let mut hasher = Fnv1a128Hasher::new();
    let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];
    let mut total_bytes: u64 = 0;

    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok((hasher.finish_hex(), total_bytes)),
            Ok(bytes_read) => {
                let chunk = buffer.get(..bytes_read).ok_or_else(|| {
                    io::Error::other("read returned byte count exceeding buffer length")
                })?;
                hasher.update(chunk);
                let chunk_len = u64::try_from(bytes_read)
                    .map_err(|_| io::Error::other("chunk byte count exceeds u64 range"))?;
                total_bytes = total_bytes
                    .checked_add(chunk_len)
                    .ok_or_else(|| io::Error::other("stream byte count overflow"))?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

pub(crate) fn extract_modified_timestamp(metadata: &CapMetadata) -> (Option<u64>, Option<u32>) {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.into_std().duration_since(UNIX_EPOCH).ok())
        .map_or((None, None), |duration| {
            (Some(duration.as_secs()), Some(duration.subsec_nanos()))
        })
}
