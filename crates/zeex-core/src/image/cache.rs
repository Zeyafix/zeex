use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::fs::VolumeId;
use crate::image::{DEFAULT_PREVIEW_CACHE_MAX_BYTES, ImagePreview};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PreviewCacheKey {
    pub volume_id: VolumeId,
    pub relative_path: String,
    pub max_width: u32,
    pub max_height: u32,
    pub revision: u64,
}

impl PreviewCacheKey {
    #[must_use]
    pub fn new(
        relative_path: impl Into<String>,
        max_width: u32,
        max_height: u32,
        revision: u64,
    ) -> Self {
        Self::for_volume(
            VolumeId::primary(),
            relative_path,
            max_width,
            max_height,
            revision,
        )
    }

    #[must_use]
    pub fn for_volume(
        volume_id: VolumeId,
        relative_path: impl Into<String>,
        max_width: u32,
        max_height: u32,
        revision: u64,
    ) -> Self {
        Self {
            volume_id,
            relative_path: relative_path.into(),
            max_width,
            max_height,
            revision,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewCacheStats {
    pub entries: usize,
    pub used_bytes: usize,
    pub max_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

#[derive(Debug)]
struct CachedPreviewEntry {
    preview: ImagePreview,
    byte_size: usize,
    last_used_tick: u64,
}

#[derive(Debug)]
pub struct ImagePreviewCache {
    max_bytes: usize,
    used_bytes: usize,
    next_tick: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    entries: HashMap<PreviewCacheKey, CachedPreviewEntry>,
    usage_by_tick: BTreeMap<u64, PreviewCacheKey>,
}

impl Default for ImagePreviewCache {
    fn default() -> Self {
        Self::with_default_budget()
    }
}

impl ImagePreviewCache {
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            used_bytes: 0,
            next_tick: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            entries: HashMap::new(),
            usage_by_tick: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn with_default_budget() -> Self {
        Self::new(DEFAULT_PREVIEW_CACHE_MAX_BYTES)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    #[must_use]
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    #[must_use]
    pub fn stats(&self) -> PreviewCacheStats {
        PreviewCacheStats {
            entries: self.entries.len(),
            used_bytes: self.used_bytes,
            max_bytes: self.max_bytes,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
        }
    }

    #[must_use]
    pub fn contains_key(&self, key: &PreviewCacheKey) -> bool {
        self.entries.contains_key(key)
    }

    pub fn get(&mut self, key: &PreviewCacheKey) -> Option<ImagePreview> {
        let Some(entry) = self.entries.get_mut(key) else {
            self.misses = self.misses.saturating_add(1);
            return None;
        };

        self.usage_by_tick.remove(&entry.last_used_tick);
        self.next_tick = self.next_tick.saturating_add(1);
        entry.last_used_tick = self.next_tick;
        self.usage_by_tick.insert(self.next_tick, key.clone());
        self.hits = self.hits.saturating_add(1);
        Some(entry.preview.clone())
    }

    pub fn insert(&mut self, key: PreviewCacheKey, preview: ImagePreview) -> bool {
        let byte_size = preview.rgba_bytes.len();
        if byte_size > self.max_bytes {
            return false;
        }

        if let Some(previous) = self.entries.remove(&key) {
            self.usage_by_tick.remove(&previous.last_used_tick);
            self.used_bytes = self.used_bytes.saturating_sub(previous.byte_size);
        }

        while self.used_bytes.saturating_add(byte_size) > self.max_bytes {
            let Some((_, oldest_key)) = self.usage_by_tick.pop_first() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest_key) {
                self.used_bytes = self.used_bytes.saturating_sub(evicted.byte_size);
                self.evictions = self.evictions.saturating_add(1);
            }
        }

        self.next_tick = self.next_tick.saturating_add(1);
        let tick = self.next_tick;
        self.usage_by_tick.insert(tick, key.clone());
        self.entries.insert(
            key,
            CachedPreviewEntry {
                preview,
                byte_size,
                last_used_tick: tick,
            },
        );
        self.used_bytes = self.used_bytes.saturating_add(byte_size);
        true
    }

    pub fn invalidate_path(&mut self, relative_path: &str) -> usize {
        self.invalidate_path_in_volume(&VolumeId::primary(), relative_path)
    }

    pub fn invalidate_path_in_volume(
        &mut self,
        volume_id: &VolumeId,
        relative_path: &str,
    ) -> usize {
        let matching_keys: Vec<PreviewCacheKey> = self
            .entries
            .keys()
            .filter(|key| key.volume_id == *volume_id && key.relative_path == relative_path)
            .cloned()
            .collect();

        let removed_count = matching_keys.len();
        for key in matching_keys {
            if let Some(removed) = self.entries.remove(&key) {
                self.usage_by_tick.remove(&removed.last_used_tick);
                self.used_bytes = self.used_bytes.saturating_sub(removed.byte_size);
            }
        }
        removed_count
    }

    pub fn invalidate_path_or_prefix(&mut self, relative_path: &str) -> usize {
        self.invalidate_path_or_prefix_in_volume(&VolumeId::primary(), relative_path)
    }

    pub fn invalidate_path_or_prefix_in_volume(
        &mut self,
        volume_id: &VolumeId,
        relative_path: &str,
    ) -> usize {
        if relative_path.is_empty() {
            return self.invalidate_volume(volume_id);
        }
        let prefix = format!("{relative_path}/");
        let matching_keys: Vec<PreviewCacheKey> = self
            .entries
            .keys()
            .filter(|key| {
                key.volume_id == *volume_id
                    && (key.relative_path == relative_path
                        || key.relative_path.starts_with(&prefix))
            })
            .cloned()
            .collect();

        let removed_count = matching_keys.len();
        for key in matching_keys {
            if let Some(removed) = self.entries.remove(&key) {
                self.usage_by_tick.remove(&removed.last_used_tick);
                self.used_bytes = self.used_bytes.saturating_sub(removed.byte_size);
            }
        }
        removed_count
    }

    pub fn invalidate_volume(&mut self, volume_id: &VolumeId) -> usize {
        let matching_keys: Vec<PreviewCacheKey> = self
            .entries
            .keys()
            .filter(|key| key.volume_id == *volume_id)
            .cloned()
            .collect();

        let removed_count = matching_keys.len();
        for key in matching_keys {
            if let Some(removed) = self.entries.remove(&key) {
                self.usage_by_tick.remove(&removed.last_used_tick);
                self.used_bytes = self.used_bytes.saturating_sub(removed.byte_size);
            }
        }
        removed_count
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.usage_by_tick.clear();
        self.used_bytes = 0;
    }
}
