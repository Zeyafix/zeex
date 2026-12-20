use std::fs::File;
use std::io::{self, Cursor, Read, Take};

use bytes::BufMut;
use crc32fast::Hasher;
use zeex_core::ZeexError;
use zeex_core::fs::{FolderEntry, FolderPlan, MAX_FOLDER_PLAN_BYTES};

const ZIP32_LIMIT: u64 = u32::MAX as u64;
const ZIP64_END_BYTES: u64 = 76;
const END_BYTES: u64 = 22;
const MAX_RECORDS: usize = MAX_FOLDER_PLAN_BYTES / size_of::<FolderEntry>();
pub(super) const MAX_ARCHIVE_BYTES: usize =
    MAX_FOLDER_PLAN_BYTES + MAX_RECORDS * size_of::<Record>();

struct Record {
    offset: u64,
    crc: u32,
}

struct Directory {
    start: u64,
    size: u64,
    count: u64,
}

fn legacy(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn checked_sum(a: u64, b: u64) -> Result<u64, ZeexError> {
    a.checked_add(b)
        .ok_or_else(|| ZeexError::ResourceLimitExceeded {
            resource: "zip_size".into(),
            limit_bytes: u64::MAX,
            reason: "archive size exceeds ZIP64".into(),
        })
}

struct Header<'a> {
    entry: &'a FolderEntry,
    name_len: u16,
    size: u64,
}

impl<'a> Header<'a> {
    fn new(entry: &'a FolderEntry) -> Self {
        Self {
            entry,
            name_len: u16::try_from(entry.path.len() + usize::from(entry.file_size.is_none()))
                .unwrap_or(u16::MAX),
            size: entry.file_size.unwrap_or(0),
        }
    }

    fn extra_size(&self, offset: u64) -> u16 {
        let fields =
            16 * u16::from(self.size >= ZIP32_LIMIT) + 8 * u16::from(offset >= ZIP32_LIMIT);
        if fields == 0 { 0 } else { 4 + fields }
    }

    fn descriptor_size(&self) -> u64 {
        match self.entry.file_size {
            None => 0,
            Some(size) if size >= ZIP32_LIMIT => 24,
            Some(_) => 16,
        }
    }

    fn encode(&self, out: &mut Vec<u8>, central: Option<&Record>) {
        let offset = central.map_or(0, |r| r.offset);
        let extra = self.extra_size(offset);
        let version = if extra > 0 { 45 } else { 20 };
        let directory = self.entry.file_size.is_none();
        if central.is_some() {
            out.put_u32_le(0x0201_4b50);
            out.put_u16_le(version);
        } else {
            out.put_u32_le(0x0403_4b50);
        }
        out.put_u16_le(version);
        out.put_u16_le(if directory { 0x0800 } else { 0x0808 });
        out.put_u16_le(0);
        out.put_u16_le(0);
        out.put_u16_le(33);
        out.put_u32_le(central.map_or(0, |r| r.crc));
        out.put_u32_le(legacy(self.size));
        out.put_u32_le(legacy(self.size));
        out.put_u16_le(self.name_len);
        out.put_u16_le(extra);
        if central.is_some() {
            out.put_u16_le(0);
            out.put_u16_le(0);
            out.put_u16_le(0);
            out.put_u32_le(if directory { 0x10 } else { 0 });
            out.put_u32_le(legacy(offset));
        }
        out.extend_from_slice(self.entry.path.as_bytes());
        if directory {
            out.push(b'/');
        }
        if extra != 0 {
            out.put_u16_le(1);
            out.put_u16_le(extra - 4);
            if self.size >= ZIP32_LIMIT {
                out.put_u64_le(self.size);
                out.put_u64_le(self.size);
            }
            if offset >= ZIP32_LIMIT {
                out.put_u64_le(offset);
            }
        }
    }

    fn descriptor(&self, out: &mut Vec<u8>, crc: u32) {
        out.put_u32_le(0x0807_4b50);
        out.put_u32_le(crc);
        if self.size >= ZIP32_LIMIT {
            out.put_u64_le(self.size);
            out.put_u64_le(self.size);
        } else {
            out.put_u32_le(legacy(self.size));
            out.put_u32_le(legacy(self.size));
        }
    }
}

impl Directory {
    fn zip64(&self) -> bool {
        self.count >= u64::from(u16::MAX) || self.start >= ZIP32_LIMIT || self.size >= ZIP32_LIMIT
    }

    fn end_size(&self) -> u64 {
        END_BYTES + if self.zip64() { ZIP64_END_BYTES } else { 0 }
    }

    fn finish(&self, out: &mut Vec<u8>) {
        if self.zip64() {
            out.put_u32_le(0x0606_4b50);
            out.put_u64_le(44);
            out.put_u16_le(45);
            out.put_u16_le(45);
            out.put_u32_le(0);
            out.put_u32_le(0);
            out.put_u64_le(self.count);
            out.put_u64_le(self.count);
            out.put_u64_le(self.size);
            out.put_u64_le(self.start);
            out.put_u32_le(0x0706_4b50);
            out.put_u32_le(0);
            out.put_u64_le(self.start + self.size);
            out.put_u32_le(1);
        }
        let count = u16::try_from(self.count).unwrap_or(u16::MAX);
        out.put_u32_le(0x0605_4b50);
        out.put_u32_le(0);
        out.put_u16_le(count);
        out.put_u16_le(count);
        out.put_u32_le(legacy(self.size));
        out.put_u32_le(legacy(self.start));
        out.put_u16_le(0);
    }
}

pub(super) struct StoredZip {
    plan: FolderPlan,
    records: Vec<Record>,
    directory: Directory,
    pending: Cursor<Vec<u8>>,
    file: Option<(Take<File>, Hasher)>,
    local: usize,
    central: usize,
    finished: bool,
    pub(super) length: u64,
}

impl StoredZip {
    pub(super) fn new(plan: FolderPlan) -> Result<Self, ZeexError> {
        let mut records = Vec::with_capacity(plan.entries().len());
        let mut start = 0;
        let mut size = 0;
        for entry in plan.entries() {
            let h = Header::new(entry);
            records.push(Record {
                offset: start,
                crc: 0,
            });
            size = checked_sum(size, 46 + u64::from(h.name_len + h.extra_size(start)))?;
            let overhead = 30 + u64::from(h.name_len + h.extra_size(0)) + h.descriptor_size();
            start = checked_sum(checked_sum(start, overhead)?, h.size)?;
        }
        let directory = Directory {
            start,
            size,
            count: records.len() as u64,
        };
        let length = checked_sum(checked_sum(start, size)?, directory.end_size())?;
        Ok(Self {
            plan,
            records,
            directory,
            length,
            pending: Cursor::default(),
            file: None,
            local: 0,
            central: 0,
            finished: false,
        })
    }

    pub(super) fn memory_bytes(&self) -> usize {
        self.plan.memory_bytes() + self.records.capacity() * size_of::<Record>()
    }

    fn advance(&mut self) -> io::Result<()> {
        self.pending.set_position(0);
        let out = self.pending.get_mut();
        out.clear();
        if let Some(entry) = self.plan.entries().get(self.local) {
            let header = Header::new(entry);
            if let Some((_, hash)) = self.file.take() {
                let record = self
                    .records
                    .get_mut(self.local)
                    .ok_or(io::ErrorKind::InvalidData)?;
                record.crc = hash.finalize();
                header.descriptor(out, record.crc);
                self.local += 1;
            } else {
                header.encode(out, None);
                if let Some(size) = entry.file_size {
                    let source = self.plan.open_file(entry).map_err(io::Error::other)?;
                    self.file = Some((source.take(size), Hasher::new()));
                } else {
                    self.local += 1;
                }
            }
        } else if let Some(entry) = self.plan.entries().get(self.central) {
            Header::new(entry).encode(out, self.records.get(self.central));
            self.central += 1;
        } else {
            self.directory.finish(out);
            self.finished = true;
        }
        Ok(())
    }
}

impl Read for StoredZip {
    fn read(&mut self, mut buffer: &mut [u8]) -> io::Result<usize> {
        let initial = buffer.len();
        let mut steps = 0;
        while !buffer.is_empty() {
            let mut n = self.pending.read(buffer)?;
            if n == 0 {
                if self.finished || steps == 64 {
                    break;
                }
                if let Some((file, hash)) = &mut self.file
                    && file.limit() > 0
                {
                    n = file.read(buffer)?;
                    if n == 0 {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    hash.update(buffer.split_at(n).0);
                } else {
                    self.advance()?;
                    steps += 1;
                    continue;
                }
            }
            buffer = buffer.split_at_mut(n).1;
        }
        Ok(initial - buffer.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip64_extends_only_saturated_fields_at_the_exact_boundary() {
        for size in [ZIP32_LIMIT - 1, ZIP32_LIMIT, ZIP32_LIMIT + 1] {
            let entry = FolderEntry {
                path: "x".into(),
                file_size: Some(size),
            };
            let header = Header::new(&entry);
            let mut bytes = Vec::new();
            header.encode(&mut bytes, None);
            assert_eq!(bytes.len(), if size < ZIP32_LIMIT { 31 } else { 51 });
            if size >= ZIP32_LIMIT {
                assert_eq!(bytes.get(31..35), Some([1, 0, 16, 0].as_slice()));
                assert_eq!(bytes.get(35..43), Some(size.to_le_bytes().as_slice()));
                assert_eq!(bytes.get(43..51), Some(size.to_le_bytes().as_slice()));
            }
            bytes.clear();
            header.descriptor(&mut bytes, 0x1234_5678);
            assert_eq!(bytes.len(), if size < ZIP32_LIMIT { 16 } else { 24 });
            bytes.clear();
            let record = Record {
                offset: ZIP32_LIMIT + 42,
                crc: 0,
            };
            header.encode(&mut bytes, Some(&record));
            assert_eq!(bytes.len(), if size < ZIP32_LIMIT { 59 } else { 75 });
            assert_eq!(bytes.get(42..46), Some(u32::MAX.to_le_bytes().as_slice()));
            assert!(bytes.ends_with(&record.offset.to_le_bytes()));
        }
        assert!(checked_sum(u64::MAX, 1).is_err());
    }
}
