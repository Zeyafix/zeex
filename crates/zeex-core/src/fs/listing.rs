use std::collections::VecDeque;
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant, SystemTime};

use cap_std::fs::Dir;

use super::error::map_io_error;
use super::metadata::{
    build_entry_metadata_from_cap, child_path, cmp_case_insensitive_then_exact, visible_name,
};
use crate::{
    DirectoryPage, DirectoryRange, MAX_DIRECTORY_ROWS, SessionId, StorageEntryKind, StorageRoot,
    TabId, ZeexError,
};

pub const MAX_DIRECTORY_INDEX_BYTES: usize = 32 * 1024 * 1024;
const MAX_INDEXES: usize = 8;

#[derive(Debug)]
struct Name {
    name: Box<str>,
    directory: bool,
}

#[derive(Debug)]
struct Location {
    session: SessionId,
    tab: TabId,
    path: String,
}

#[derive(Debug)]
struct Index {
    location: Arc<Location>,
    modified: SystemTime,
    revision: String,
    names: Vec<Name>,
    bytes: usize,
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

impl Index {
    fn build(
        dir: &Dir,
        location: Arc<Location>,
        check: &impl Fn() -> Result<(), ZeexError>,
        timings: &mut DirectoryReadTimings,
    ) -> Result<Self, ZeexError> {
        let started = Instant::now();
        let Location { session, tab, path } = location.as_ref();
        let path = path.as_str();
        let modified = modified(dir, path)?;
        let mut names = Vec::new();
        let mut strings = path.len() + session.as_str().len() + tab.as_str().len();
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
            strings += name.len();
            if names.len() == names.capacity() {
                names.reserve_exact(names.len().clamp(64, 8192));
            }
            if strings + names.capacity() * size_of::<Name>() > MAX_DIRECTORY_INDEX_BYTES {
                return Err(ZeexError::ResourceLimitExceeded {
                    resource: "directory_index".into(),
                    limit_bytes: MAX_DIRECTORY_INDEX_BYTES as u64,
                    reason: "directory names exceed the index budget".into(),
                });
            }
            names.push(Name {
                name: name.into_boxed_str(),
                directory,
            });
        }
        check()?;
        timings.enumeration = started.elapsed();
        let sorting = Instant::now();
        names.sort_unstable_by(|a, b| {
            b.directory
                .cmp(&a.directory)
                .then_with(|| cmp_case_insensitive_then_exact(&a.name, &b.name))
        });
        timings.sort = sorting.elapsed();
        let bytes = strings + names.capacity() * size_of::<Name>();
        Ok(Self {
            modified,
            revision: format!(
                "{:016x}",
                RandomState::new().hash_one((session, tab, path, modified))
            ),
            location,
            names,
            bytes,
        })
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
            let path = child_path(&self.location.path, &item.name);
            let metadata = dir.symlink_metadata(item.name.as_ref()).map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    stale(&self.location.path)
                } else {
                    map_io_error(&path, &e)
                }
            })?;
            let row = build_entry_metadata_from_cap(item.name.to_string(), path, &metadata);
            if (row.kind == StorageEntryKind::Directory) != item.directory {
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

    pub(crate) fn invalidate(&mut self, paths: &[String], parents: &[String]) {
        self.slots.retain(|slot| {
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
        session: SessionId,
        tab: TabId,
        path: String,
        range: DirectoryRange,
    ) -> Result<DirectoryRead, ZeexError> {
        if !(1..=MAX_DIRECTORY_ROWS).contains(&range.limit)
            || (range.revision.is_none() && range.offset != 0)
        {
            return Err(invalid(&range));
        }
        let slot = if let Some(revision) = &range.revision {
            let position = self
                .slots
                .iter()
                .position(|slot| {
                    slot.location.session == session
                        && slot.location.tab == tab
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
                location: Arc::new(Location { session, tab, path }),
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
