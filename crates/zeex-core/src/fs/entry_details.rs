use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::UNIX_EPOCH;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contracts::{CoreEvent, SessionId, TabId, ZeexError};
use crate::fs::{StorageRoot, VolumeId};
use crate::image::{ImageEngineConfig, ImageFormat, inspect_image_dimensions_header_only};

pub const MAX_INSPECT_ENTRIES_BATCH: usize = 64;
pub const DEFAULT_IMAGE_DIMENSIONS_CACHE_CAPACITY: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageDimensions {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryEntryDetails {
    pub relative_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_dimensions: Option<ImageDimensions>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct EntryFingerprint {
    pub(crate) size_bytes: u64,
    pub(crate) modified_unix_secs: Option<u64>,
    pub(crate) modified_subsec_nanos: Option<u32>,
}

impl EntryFingerprint {
    pub(crate) fn from_cap_metadata(meta: &cap_std::fs::Metadata) -> Self {
        let (modified_unix_secs, modified_subsec_nanos) = meta
            .modified()
            .ok()
            .and_then(|time| time.into_std().duration_since(UNIX_EPOCH).ok())
            .map_or((None, None), |d| {
                (Some(d.as_secs()), Some(d.subsec_nanos()))
            });
        Self {
            size_bytes: meta.len(),
            modified_unix_secs,
            modified_subsec_nanos,
        }
    }
}

#[derive(Debug, Clone)]
struct CachedDimensionEntry {
    fingerprint: EntryFingerprint,
    dimensions: Option<ImageDimensions>,
    last_used_tick: u64,
}

#[derive(Debug)]
pub struct ImageDimensionsCache {
    max_entries: usize,
    next_tick: u64,
    entries: HashMap<(VolumeId, String), CachedDimensionEntry>,
    usage_by_tick: BTreeMap<u64, (VolumeId, String)>,
}

impl Default for ImageDimensionsCache {
    fn default() -> Self {
        Self::new(DEFAULT_IMAGE_DIMENSIONS_CACHE_CAPACITY)
    }
}

impl ImageDimensionsCache {
    #[must_use]
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            next_tick: 0,
            entries: HashMap::new(),
            usage_by_tick: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn peek_for_paths(
        &self,
        volume_id: &VolumeId,
        paths: &[String],
    ) -> HashMap<String, (EntryFingerprint, Option<ImageDimensions>)> {
        let mut out = HashMap::new();
        for path in paths {
            if let Some(entry) = self.entries.get(&(volume_id.clone(), path.clone())) {
                out.insert(path.clone(), (entry.fingerprint, entry.dimensions));
            }
        }
        out
    }

    pub(crate) fn touch_or_insert(
        &mut self,
        volume_id: &VolumeId,
        relative_path: String,
        fingerprint: EntryFingerprint,
        dimensions: Option<ImageDimensions>,
    ) {
        let key = (volume_id.clone(), relative_path);
        if let Some(prev) = self.entries.remove(&key) {
            self.usage_by_tick.remove(&prev.last_used_tick);
        }
        while self.entries.len() >= self.max_entries {
            let Some((_, oldest_key)) = self.usage_by_tick.pop_first() else {
                break;
            };
            self.entries.remove(&oldest_key);
        }
        self.next_tick = self.next_tick.saturating_add(1);
        let tick = self.next_tick;
        self.usage_by_tick.insert(tick, key.clone());
        self.entries.insert(
            key,
            CachedDimensionEntry {
                fingerprint,
                dimensions,
                last_used_tick: tick,
            },
        );
    }

    pub fn invalidate_path_or_prefix(&mut self, volume_id: &VolumeId, relative_path: &str) {
        if relative_path.is_empty() {
            self.invalidate_volume(volume_id);
            return;
        }
        let prefix = format!("{relative_path}/");
        let keys: Vec<(VolumeId, String)> = self
            .entries
            .keys()
            .filter(|(vol, path)| {
                vol == volume_id && (path.as_str() == relative_path || path.starts_with(&prefix))
            })
            .cloned()
            .collect();
        for key in keys {
            if let Some(removed) = self.entries.remove(&key) {
                self.usage_by_tick.remove(&removed.last_used_tick);
            }
        }
    }

    pub fn invalidate_volume(&mut self, volume_id: &VolumeId) {
        let keys: Vec<(VolumeId, String)> = self
            .entries
            .keys()
            .filter(|(vol, _)| vol == volume_id)
            .cloned()
            .collect();
        for key in keys {
            if let Some(removed) = self.entries.remove(&key) {
                self.usage_by_tick.remove(&removed.last_used_tick);
            }
        }
    }
}

#[derive(Debug)]
pub struct EntryInspectionJob {
    session_id: SessionId,
    tab_id: TabId,
    volume_id: VolumeId,
    root: StorageRoot,
    image_config: ImageEngineConfig,
    paths: Vec<String>,
    cached: HashMap<String, (EntryFingerprint, Option<ImageDimensions>)>,
}

#[derive(Debug)]
pub struct EntryInspectionResult {
    pub(crate) session_id: SessionId,
    pub(crate) tab_id: TabId,
    pub(crate) volume_id: VolumeId,
    pub(crate) entries: Vec<DirectoryEntryDetails>,
    pub(crate) updates: Vec<(String, EntryFingerprint, Option<ImageDimensions>)>,
}

impl EntryInspectionJob {
    pub(crate) fn new(
        session_id: SessionId,
        tab_id: TabId,
        volume_id: VolumeId,
        root: StorageRoot,
        image_config: ImageEngineConfig,
        paths: Vec<String>,
        cached: HashMap<String, (EntryFingerprint, Option<ImageDimensions>)>,
    ) -> Self {
        Self {
            session_id,
            tab_id,
            volume_id,
            root,
            image_config,
            paths,
            cached,
        }
    }

    pub fn run(self, cancelled: impl Fn() -> bool) -> Result<EntryInspectionResult, ZeexError> {
        let Self {
            session_id,
            tab_id,
            volume_id,
            root,
            image_config,
            paths,
            cached,
        } = self;
        let mut entries = Vec::with_capacity(paths.len());
        let mut updates = Vec::new();
        for relative_path in paths {
            if cancelled() {
                return Err(ZeexError::StaleDirectory {
                    path: relative_path,
                });
            }
            let image_dimensions =
                probe_one_entry(&root, image_config, &cached, &relative_path, &mut updates);
            entries.push(DirectoryEntryDetails {
                relative_path,
                image_dimensions,
            });
        }
        Ok(EntryInspectionResult {
            session_id,
            tab_id,
            volume_id,
            entries,
            updates,
        })
    }
}

fn probe_one_entry(
    root: &StorageRoot,
    image_config: ImageEngineConfig,
    cached: &HashMap<String, (EntryFingerprint, Option<ImageDimensions>)>,
    relative_path: &str,
    updates: &mut Vec<(String, EntryFingerprint, Option<ImageDimensions>)>,
) -> Option<ImageDimensions> {
    ImageFormat::from_path(Path::new(relative_path))?;
    let Ok((mut file, file_meta)) = root.open_regular_file_with_metadata(relative_path) else {
        return None;
    };
    let fingerprint = EntryFingerprint::from_cap_metadata(&file_meta);
    if let Some((cached_fp, cached_dims)) = cached.get(relative_path)
        && *cached_fp == fingerprint
    {
        updates.push((relative_path.to_owned(), fingerprint, *cached_dims));
        return *cached_dims;
    }
    let dims = inspect_image_dimensions_header_only(image_config, &mut file, relative_path)
        .map(|(width, height)| ImageDimensions { width, height });
    updates.push((relative_path.to_owned(), fingerprint, dims));
    dims
}

impl EntryInspectionResult {
    pub(crate) fn into_event(self, cache: &mut ImageDimensionsCache) -> CoreEvent {
        for (path, fingerprint, dimensions) in self.updates {
            cache.touch_or_insert(&self.volume_id, path, fingerprint, dimensions);
        }
        CoreEvent::DirectoryEntriesInspected {
            session_id: self.session_id,
            tab_id: self.tab_id,
            entries: self.entries,
        }
    }
}
