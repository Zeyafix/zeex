use std::cmp::Ordering;
use std::collections::VecDeque;
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant, SystemTime};

use cap_std::fs::Dir;

use super::error::map_io_error;
#[cfg(not(any(target_os = "android", target_os = "linux")))]
use super::metadata::visible_name;
use super::metadata::{build_entry_metadata_from_cap, child_path};
use crate::{
    DirectoryPage, DirectoryRange, SessionId, StorageEntryKind, StorageRoot, TabId, VolumeId,
    ZeexError,
};

pub const MAX_DIRECTORY_INDEX_BYTES: usize = 32 * 1024 * 1024;
const MAX_INDEXES: usize = 8;
const DIR_FLAG: u32 = 1 << 31;
const LEN_MASK: u32 = !DIR_FLAG;
const NO_FOLDED: u32 = u32::MAX;
#[cfg(any(target_os = "android", target_os = "linux"))]
const RAW_DIR_BUFFER_BYTES: usize = 16 * 1024;
#[cfg(any(target_os = "android", target_os = "linux"))]
const MAX_RAW_DIR_BUFFER_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy)]
struct IndexedName {
    start: u32,
    len_and_flags: u32,
}

impl IndexedName {
    fn new(start: u32, len: u32, directory: bool) -> Result<Self, ZeexError> {
        if len > LEN_MASK {
            return Err(index_budget_exceeded());
        }
        let len_and_flags = if directory { len | DIR_FLAG } else { len };
        Ok(Self {
            start,
            len_and_flags,
        })
    }

    const fn is_dir(self) -> bool {
        (self.len_and_flags & DIR_FLAG) != 0
    }

    fn as_str(self, arena: &str) -> &str {
        let start = self.start as usize;
        let end = start.saturating_add((self.len_and_flags & LEN_MASK) as usize);
        arena.get(start..end).unwrap_or("")
    }
}

#[derive(Clone, Copy)]
struct AsciiSortRow {
    prefix: u64,
    entry: IndexedName,
}

#[derive(Clone, Copy)]
struct UnicodeSortRow {
    prefix: u64,
    entry: IndexedName,
    folded_start: u32,
    folded_len: u32,
}

#[derive(Debug)]
struct Location {
    session: SessionId,
    tab: TabId,
    volume_id: VolumeId,
    path: String,
}

#[derive(Debug)]
struct Index {
    location: Arc<Location>,
    modified: SystemTime,
    revision: String,
    arena: String,
    names: Vec<IndexedName>,
    bytes: usize,
}

struct IndexBuilder {
    location_bytes: usize,
    arena: String,
    names: Vec<IndexedName>,
    has_non_ascii: bool,
}

impl IndexBuilder {
    fn new(location_bytes: usize) -> Self {
        Self {
            location_bytes,
            arena: String::new(),
            names: Vec::new(),
            has_non_ascii: false,
        }
    }

    fn push(&mut self, name: &str, directory: bool) -> Result<(), ZeexError> {
        reserve_string(&mut self.arena, name.len());
        let start = u32::try_from(self.arena.len()).map_err(|_| index_budget_exceeded())?;
        let len = u32::try_from(name.len()).map_err(|_| index_budget_exceeded())?;
        self.arena.push_str(name);
        if !name.is_ascii() {
            self.has_non_ascii = true;
        }
        let entry = IndexedName::new(start, len, directory)?;

        if self.names.len() == self.names.capacity() {
            self.names.reserve_exact(self.names.len().clamp(64, 8192));
        }
        self.names.push(entry);

        let sort_row_size = if self.has_non_ascii {
            size_of::<UnicodeSortRow>()
        } else {
            size_of::<AsciiSortRow>()
        };
        let estimated_peak = self
            .location_bytes
            .saturating_add(self.arena.capacity())
            .saturating_add(
                self.names
                    .capacity()
                    .saturating_mul(size_of::<IndexedName>()),
            )
            .saturating_add(self.names.len().saturating_mul(sort_row_size));
        if estimated_peak > MAX_DIRECTORY_INDEX_BYTES {
            return Err(index_budget_exceeded());
        }
        Ok(())
    }

    fn finish(
        mut self,
        location: Arc<Location>,
        modified: SystemTime,
        timings: &mut DirectoryReadTimings,
    ) -> Result<Index, ZeexError> {
        let sorting = Instant::now();
        if self.has_non_ascii {
            let base_bytes = self
                .location_bytes
                .saturating_add(self.arena.capacity())
                .saturating_add(
                    self.names
                        .capacity()
                        .saturating_mul(size_of::<IndexedName>()),
                );
            sort_unicode_entries(&self.arena, &mut self.names, base_bytes)?;
        } else {
            sort_ascii_entries(&self.arena, &mut self.names);
        }
        timings.sort = sorting.elapsed();

        let bytes = self
            .location_bytes
            .saturating_add(self.arena.capacity())
            .saturating_add(
                self.names
                    .capacity()
                    .saturating_mul(size_of::<IndexedName>()),
            );
        let Location {
            session,
            tab,
            volume_id,
            path,
        } = location.as_ref();
        Ok(Index {
            modified,
            revision: format!(
                "{:016x}",
                RandomState::new().hash_one((
                    session,
                    tab,
                    volume_id.as_str(),
                    path.as_str(),
                    modified
                ))
            ),
            location,
            arena: self.arena,
            names: self.names,
            bytes,
        })
    }
}

fn index_budget_exceeded() -> ZeexError {
    ZeexError::ResourceLimitExceeded {
        resource: "directory_index".into(),
        limit_bytes: MAX_DIRECTORY_INDEX_BYTES as u64,
        reason: "directory names exceed the index budget".into(),
    }
}

fn reserve_string(buffer: &mut String, additional: usize) {
    if buffer.len().saturating_add(additional) > buffer.capacity() {
        let grow = buffer.capacity().clamp(4096, 262_144).max(additional);
        buffer.reserve_exact(grow);
    }
}

fn reserve_bytes(buffer: &mut Vec<u8>, additional: usize) {
    if buffer.len().saturating_add(additional) > buffer.capacity() {
        let grow = buffer.capacity().clamp(4096, 262_144).max(additional);
        buffer.reserve_exact(grow);
    }
}

fn prefix_u64(bytes: &[u8]) -> u64 {
    if let Some(chunk) = bytes.first_chunk::<8>() {
        return u64::from_be_bytes(*chunk);
    }
    let mut padded = [0_u8; 8];
    for (slot, byte) in padded.iter_mut().zip(bytes) {
        *slot = *byte;
    }
    u64::from_be_bytes(padded)
}

fn ascii_lower_prefix_u64(bytes: &[u8]) -> u64 {
    let mut padded = [0_u8; 8];
    for (slot, byte) in padded.iter_mut().zip(bytes) {
        *slot = byte.to_ascii_lowercase();
    }
    u64::from_be_bytes(padded)
}

fn cmp_ascii_ci_then_exact(left: &str, right: &str) -> Ordering {
    left.bytes()
        .map(|b| b.to_ascii_lowercase())
        .cmp(right.bytes().map(|b| b.to_ascii_lowercase()))
        .then_with(|| left.cmp(right))
}

fn sort_ascii_entries(arena: &str, names: &mut Vec<IndexedName>) {
    let mut rows = Vec::with_capacity(names.len());
    for &entry in names.iter() {
        let prefix = ascii_lower_prefix_u64(entry.as_str(arena).as_bytes());
        rows.push(AsciiSortRow { prefix, entry });
    }
    rows.sort_unstable_by(|left, right| {
        right
            .entry
            .is_dir()
            .cmp(&left.entry.is_dir())
            .then_with(|| left.prefix.cmp(&right.prefix))
            .then_with(|| {
                cmp_ascii_ci_then_exact(left.entry.as_str(arena), right.entry.as_str(arena))
            })
    });
    names.clear();
    names.extend(rows.into_iter().map(|row| row.entry));
}

fn fold_unicode_key(name: &str, folded: &mut Vec<u8>) -> Result<(u64, u32, u32), ZeexError> {
    let bytes = name.as_bytes();
    let mut has_upper = false;
    let mut is_ascii = true;
    for &byte in bytes {
        if !byte.is_ascii() {
            is_ascii = false;
            break;
        }
        if byte.is_ascii_uppercase() {
            has_upper = true;
        }
    }
    if is_ascii && !has_upper {
        return Ok((prefix_u64(bytes), NO_FOLDED, 0));
    }

    let start_usize = folded.len();
    let start = u32::try_from(start_usize).map_err(|_| index_budget_exceeded())?;
    if is_ascii {
        reserve_bytes(folded, bytes.len());
        folded.extend(bytes.iter().map(u8::to_ascii_lowercase));
    } else {
        reserve_bytes(folded, bytes.len());
        let mut utf8 = [0_u8; 4];
        for ch in name.chars() {
            if ch.is_ascii() {
                reserve_bytes(folded, 1);
                folded.push((ch as u8).to_ascii_lowercase());
            } else {
                for lower in ch.to_lowercase() {
                    let encoded = lower.encode_utf8(&mut utf8).as_bytes();
                    reserve_bytes(folded, encoded.len());
                    folded.extend_from_slice(encoded);
                }
            }
        }
    }
    let slice = folded.get(start_usize..).unwrap_or(&[]);
    let len = u32::try_from(slice.len()).map_err(|_| index_budget_exceeded())?;
    Ok((prefix_u64(slice), start, len))
}

fn folded_bytes<'a>(row: &UnicodeSortRow, arena: &'a str, folded: &'a [u8]) -> &'a [u8] {
    if row.folded_start == NO_FOLDED {
        row.entry.as_str(arena).as_bytes()
    } else {
        let start = row.folded_start as usize;
        let end = start.saturating_add(row.folded_len as usize);
        folded.get(start..end).unwrap_or(&[])
    }
}

fn sort_unicode_entries(
    arena: &str,
    names: &mut Vec<IndexedName>,
    base_bytes: usize,
) -> Result<(), ZeexError> {
    let rows_bytes = names.len().saturating_mul(size_of::<UnicodeSortRow>());
    if base_bytes.saturating_add(rows_bytes) > MAX_DIRECTORY_INDEX_BYTES {
        return Err(index_budget_exceeded());
    }
    let mut rows = Vec::with_capacity(names.len());
    let mut folded = Vec::new();
    for &entry in names.iter() {
        let (prefix, folded_start, folded_len) =
            fold_unicode_key(entry.as_str(arena), &mut folded)?;
        if base_bytes
            .saturating_add(rows_bytes)
            .saturating_add(folded.capacity())
            > MAX_DIRECTORY_INDEX_BYTES
        {
            return Err(index_budget_exceeded());
        }
        rows.push(UnicodeSortRow {
            prefix,
            entry,
            folded_start,
            folded_len,
        });
    }
    rows.sort_unstable_by(|left, right| {
        right
            .entry
            .is_dir()
            .cmp(&left.entry.is_dir())
            .then_with(|| left.prefix.cmp(&right.prefix))
            .then_with(|| {
                folded_bytes(left, arena, &folded).cmp(folded_bytes(right, arena, &folded))
            })
            .then_with(|| left.entry.as_str(arena).cmp(right.entry.as_str(arena)))
    });
    names.clear();
    names.extend(rows.into_iter().map(|row| row.entry));
    Ok(())
}

fn modified(dir: &Dir, path: &str) -> Result<SystemTime, ZeexError> {
    dir.dir_metadata()
        .and_then(|m| m.modified())
        .map(cap_std::time::SystemTime::into_std)
        .map_err(|e| map_io_error(path, &e))
}

fn stale(path: &str) -> ZeexError {
    ZeexError::StaleDirectory {
        path: path.to_owned(),
    }
}

fn invalid(range: &DirectoryRange) -> ZeexError {
    ZeexError::InvalidDirectoryRange {
        offset: range.offset,
        limit: range.limit,
    }
}

#[cfg(any(target_os = "android", target_os = "linux"))]
fn scan_entries(
    dir: &Dir,
    path: &str,
    check: &impl Fn() -> Result<(), ZeexError>,
    builder: &mut IndexBuilder,
) -> Result<(), ZeexError> {
    use rustix::fs::{FileType, Mode, OFlags, RawDir, openat};
    use rustix::io::Errno;

    let scan_fd = openat(
        dir,
        c".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| map_io_error(path, &error.into()))?;

    let mut buffer = Vec::<u8>::with_capacity(RAW_DIR_BUFFER_BYTES);
    loop {
        let mut grow_buffer = false;
        {
            let mut raw = RawDir::new(&scan_fd, buffer.spare_capacity_mut());
            while let Some(item) = raw.next() {
                let entry = match item {
                    Ok(entry) => entry,
                    Err(Errno::INTR) => continue,
                    Err(Errno::INVAL) => {
                        grow_buffer = true;
                        break;
                    }
                    Err(error) => return Err(map_io_error(path, &error.into())),
                };
                let bytes = entry.file_name().to_bytes();
                if bytes == b"." || bytes == b".." {
                    continue;
                }
                check()?;
                let name = std::str::from_utf8(bytes).map_err(|_| ZeexError::InvalidPath {
                    path: path.to_owned(),
                    reason: String::from("directory contains an entry with a non-UTF-8 name"),
                })?;
                let directory = match entry.file_type() {
                    FileType::Directory => true,
                    FileType::Unknown => match dir.symlink_metadata(name) {
                        Ok(metadata) => metadata.is_dir(),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            return Err(stale(path));
                        }
                        Err(error) => return Err(map_io_error(path, &error)),
                    },
                    _ => false,
                };
                builder.push(name, directory)?;
            }
        }
        if !grow_buffer {
            return Ok(());
        }
        let next_capacity = buffer.capacity().saturating_mul(2);
        if next_capacity > MAX_RAW_DIR_BUFFER_BYTES {
            return Err(ZeexError::InvalidPath {
                path: path.to_owned(),
                reason: String::from("directory entry exceeds maximum readable buffer size"),
            });
        }
        buffer.reserve_exact(next_capacity.saturating_sub(buffer.capacity()));
    }
}

#[cfg(not(any(target_os = "android", target_os = "linux")))]
fn scan_entries(
    dir: &Dir,
    path: &str,
    check: &impl Fn() -> Result<(), ZeexError>,
    builder: &mut IndexBuilder,
) -> Result<(), ZeexError> {
    for item in dir.entries().map_err(|e| map_io_error(path, &e))? {
        check()?;
        let entry = item.map_err(|e| map_io_error(path, &e))?;
        let Some(name) = visible_name(entry.file_name(), path)? else {
            continue;
        };
        let directory = entry
            .file_type()
            .map_err(|e| map_io_error(path, &e))?
            .is_dir();
        #[cfg(windows)]
        let directory = directory
            && !super::confined::is_symlink_or_reparse_point(
                &dir.symlink_metadata(&name)
                    .map_err(|e| map_io_error(path, &e))?,
            );
        builder.push(&name, directory)?;
    }
    Ok(())
}

impl Index {
    fn build(
        dir: &Dir,
        location: Arc<Location>,
        check: &impl Fn() -> Result<(), ZeexError>,
        timings: &mut DirectoryReadTimings,
    ) -> Result<Self, ZeexError> {
        let started = Instant::now();
        let Location {
            session,
            tab,
            volume_id,
            path,
        } = location.as_ref();
        let path = path.as_str();
        let modified = modified(dir, path)?;
        let location_bytes =
            path.len() + session.as_str().len() + tab.as_str().len() + volume_id.as_str().len();
        let mut builder = IndexBuilder::new(location_bytes);
        scan_entries(dir, path, check, &mut builder)?;
        check()?;
        timings.enumeration = started.elapsed();
        builder.finish(location, modified, timings)
    }

    fn page(
        &self,
        dir: &Dir,
        range: &DirectoryRange,
        check: &impl Fn() -> Result<(), ZeexError>,
    ) -> Result<DirectoryPage, ZeexError> {
        let total = u32::try_from(self.names.len()).map_err(|_| invalid(range))?;
        let end = range.offset.saturating_add(range.limit).min(total);
        let names = self
            .names
            .get(range.offset as usize..end as usize)
            .ok_or_else(|| invalid(range))?;
        let mut entries = Vec::with_capacity(names.len());
        for item in names {
            check()?;
            let name = item.as_str(&self.arena);
            let path = child_path(&self.location.path, name);
            let metadata = dir.symlink_metadata(name).map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    stale(&self.location.path)
                } else {
                    map_io_error(&path, &e)
                }
            })?;
            let row = build_entry_metadata_from_cap(name.to_owned(), path, &metadata);
            if (row.kind == StorageEntryKind::Directory) != item.is_dir() {
                return Err(stale(&self.location.path));
            }
            entries.push(row);
        }
        if modified(dir, &self.location.path)? != self.modified {
            return Err(stale(&self.location.path));
        }
        Ok(DirectoryPage {
            offset: range.offset,
            total,
            revision: self.revision.clone(),
            next_offset: (end < total).then_some(end),
            entries,
        })
    }
}

#[derive(Debug)]
struct Slot {
    location: Arc<Location>,
    current: Arc<()>,
    index: Option<Arc<Index>>,
}

#[derive(Debug)]
pub struct DirectoryRead {
    root: StorageRoot,
    location: Arc<Location>,
    range: DirectoryRange,
    current: Weak<()>,
    index: Option<Weak<Index>>,
}

#[derive(Debug)]
pub struct DirectoryReadResult {
    current: Weak<()>,
    index: Arc<Index>,
    page: DirectoryPage,
    timings: DirectoryReadTimings,
}

impl DirectoryRead {
    pub fn run(self, cancelled: impl Fn() -> bool) -> Result<DirectoryReadResult, ZeexError> {
        let path = &self.location.path;
        let check = || {
            if self.current.strong_count() == 0 || cancelled() {
                Err(stale(path))
            } else {
                Ok(())
            }
        };
        check()?;
        let dir = self
            .root
            .open_confined_dir_for_relative(path, "expected a directory")?;
        let mut timings = DirectoryReadTimings::default();
        let index = match self.index {
            Some(index) => index.upgrade().ok_or_else(|| stale(path))?,
            None => Arc::new(Index::build(
                &dir,
                self.location.clone(),
                &check,
                &mut timings,
            )?),
        };
        check()?;
        let reading = Instant::now();
        let page = index.page(&dir, &self.range, &check)?;
        timings.metadata = reading.elapsed();
        check()?;
        Ok(DirectoryReadResult {
            timings,
            current: self.current,
            index,
            page,
        })
    }
}

#[derive(Debug, Default)]
pub(crate) struct DirectoryCache {
    slots: VecDeque<Slot>,
    pub(crate) stats: DirectoryListingStats,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct DirectoryListingStats {
    pub indexes_built: u64,
    pub names_indexed: u64,
    pub rows_materialized: u64,
    pub last_read: DirectoryReadTimings,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct DirectoryReadTimings {
    pub enumeration: Duration,
    pub sort: Duration,
    pub metadata: Duration,
}

impl DirectoryCache {
    pub(crate) fn forget(&mut self, session: &SessionId, tab: Option<&TabId>) {
        self.slots.retain(|slot| {
            slot.location.session != *session || tab.is_some_and(|id| slot.location.tab != *id)
        });
    }

    pub(crate) fn forget_volume(&mut self, volume_id: &VolumeId) {
        self.slots
            .retain(|slot| slot.location.volume_id != *volume_id);
    }

    pub(crate) fn invalidate(
        &mut self,
        volume_id: &VolumeId,
        paths: &[String],
        parents: &[String],
    ) {
        self.slots.retain(|slot| {
            if slot.location.volume_id != *volume_id {
                return true;
            }
            let path = &slot.location.path;
            !parents.contains(path)
                && !paths.iter().any(|p| {
                    path == p
                        || path
                            .strip_prefix(p)
                            .is_some_and(|suffix| suffix.starts_with('/'))
                })
        });
    }

    pub(crate) fn begin(
        &mut self,
        root: &StorageRoot,
        volume_id: VolumeId,
        session: SessionId,
        tab: TabId,
        path: String,
        range: DirectoryRange,
    ) -> Result<DirectoryRead, ZeexError> {
        if !range.is_valid() {
            return Err(invalid(&range));
        }
        let slot = if let Some(revision) = &range.revision {
            let position = self
                .slots
                .iter()
                .position(|slot| {
                    slot.location.session == session
                        && slot.location.tab == tab
                        && slot.location.volume_id == volume_id
                        && slot.location.path == path
                        && slot.index.as_ref().is_some_and(|i| i.revision == *revision)
                })
                .ok_or_else(|| stale(&path))?;
            let mut slot = self.slots.remove(position).ok_or_else(|| stale(&path))?;
            slot.current = Arc::new(());
            slot
        } else {
            self.forget(&session, Some(&tab));
            if self.slots.len() >= MAX_INDEXES {
                self.slots.pop_front();
            }
            Slot {
                location: Arc::new(Location {
                    session,
                    tab,
                    volume_id,
                    path,
                }),
                current: Arc::new(()),
                index: None,
            }
        };
        let read = DirectoryRead {
            root: root.clone(),
            location: slot.location.clone(),
            range,
            current: Arc::downgrade(&slot.current),
            index: slot.index.as_ref().map(Arc::downgrade),
        };
        self.slots.push_back(slot);
        Ok(read)
    }

    pub(crate) fn finish(
        &mut self,
        result: DirectoryReadResult,
    ) -> Result<crate::CoreEvent, ZeexError> {
        let DirectoryReadResult {
            timings,
            current,
            index,
            page,
        } = result;
        let location = &index.location;
        let mut slot = self
            .slots
            .iter()
            .position(|slot| current.ptr_eq(&Arc::downgrade(&slot.current)))
            .and_then(|pos| self.slots.remove(pos))
            .ok_or_else(|| stale(&location.path))?;
        if slot.index.is_none() {
            self.stats.indexes_built = self.stats.indexes_built.saturating_add(1);
            self.stats.names_indexed = self
                .stats
                .names_indexed
                .saturating_add(index.names.len() as u64);
            while !self.slots.is_empty()
                && self
                    .slots
                    .iter()
                    .filter_map(|slot| slot.index.as_ref())
                    .map(|i| i.bytes)
                    .sum::<usize>()
                    + index.bytes
                    > MAX_DIRECTORY_INDEX_BYTES
            {
                self.slots.pop_front();
            }
            slot.index = Some(index.clone());
        }
        self.stats.last_read = timings;
        self.stats.rows_materialized = self
            .stats
            .rows_materialized
            .saturating_add(page.entries.len() as u64);
        self.slots.push_back(slot);
        Ok(crate::CoreEvent::DirectoryRangeListed {
            session_id: location.session.clone(),
            tab_id: location.tab.clone(),
            path: location.path.clone(),
            page,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{DirectoryReadTimings, IndexBuilder, Location};
    use crate::fs::metadata::cmp_case_insensitive_then_exact;
    use crate::{SessionId, TabId, VolumeId};
    use std::sync::Arc;
    use std::time::UNIX_EPOCH;

    fn assert_matches_reference(candidates: &[(String, bool)]) {
        let mut expected = candidates.to_vec();
        expected.sort_by(|left, right| {
            right
                .1
                .cmp(&left.1)
                .then_with(|| cmp_case_insensitive_then_exact(&left.0, &right.0))
        });

        let mut builder = IndexBuilder::new(0);
        for (name, dir) in candidates.iter().rev() {
            assert!(builder.push(name, *dir).is_ok());
        }
        let Ok(session) = SessionId::new("test") else {
            return;
        };
        let Ok(tab) = TabId::new("tab-1") else {
            return;
        };
        let mut timings = DirectoryReadTimings::default();
        let Ok(index) = builder.finish(
            Arc::new(Location {
                session,
                tab,
                volume_id: VolumeId::primary(),
                path: String::new(),
            }),
            UNIX_EPOCH,
            &mut timings,
        ) else {
            return;
        };
        let actual: Vec<(String, bool)> = index
            .names
            .iter()
            .map(|item| (item.as_str(&index.arena).to_owned(), item.is_dir()))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn arena_index_order_matches_reference_for_ascii_unicode_long_prefixes_and_folders() {
        let mut candidates: Vec<(String, bool)> = Vec::new();
        for byte in 0_u8..=127 {
            let name = format!("prefix{}1", char::from(byte));
            candidates.push((name, byte % 7 == 0));
        }
        let extra = [
            ("", false),
            ("a", false),
            ("A", false),
            ("a", true),
            ("A", true),
            ("aa", false),
            ("aA", false),
            ("Z.txt", false),
            ("z.TXT", false),
            ("Файл", false),
            ("файл", false),
            ("Файл", true),
            ("файл", true),
            ("東京", false),
            ("İ", false),
            ("i\u{307}", false),
            ("K", false),
            ("\u{212a}", false),
            ("straße", false),
            ("STRASSE", false),
            ("ΟΣ", false),
            ("οσ", false),
            ("shared-prefix-0123456789-A.txt", false),
            ("shared-prefix-0123456789-a.txt", false),
            ("shared-prefix-0123456789-b.txt", false),
            ("Документ_общий_префикс_0001.txt", false),
            ("документ_общий_префикс_0001.txt", false),
            ("Документ_общий_префикс_0002.txt", false),
            ("Документ_общий_префикс_0001_dir", true),
        ];
        for (name, dir) in extra {
            candidates.push((name.to_owned(), dir));
        }

        assert_matches_reference(&candidates);
        let ascii_only: Vec<(String, bool)> = candidates
            .into_iter()
            .filter(|(name, _)| name.is_ascii())
            .collect();
        assert_matches_reference(&ascii_only);
    }

    #[test]
    fn index_builder_enforces_memory_budget_for_ascii_and_unicode_entries() {
        let mut ascii_builder = IndexBuilder::new(0);
        let ascii_name = "a".repeat(240);
        let mut ascii_exceeded = false;
        for _ in 0..200_000 {
            if matches!(
                ascii_builder.push(&ascii_name, false),
                Err(crate::ZeexError::ResourceLimitExceeded { .. })
            ) {
                ascii_exceeded = true;
                break;
            }
        }
        assert!(ascii_exceeded);

        let mut unicode_builder = IndexBuilder::new(0);
        let unicode_name = "Документ_".repeat(16);
        let mut unicode_exceeded = false;
        for _ in 0..200_000 {
            if matches!(
                unicode_builder.push(&unicode_name, false),
                Err(crate::ZeexError::ResourceLimitExceeded { .. })
            ) {
                unicode_exceeded = true;
                break;
            }
        }
        assert!(unicode_exceeded);
    }
}
