use std::collections::{BTreeMap, HashMap};
use std::io::{Seek, SeekFrom};
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contracts::{CoreEvent, SessionId, TabId, ZeexError};
use crate::fs::{StorageRoot, VolumeId};
use crate::image::detect::{detect_supported_format, map_fs_error};
use crate::image::{ImageEngine, PreviewRequest};

pub const DEFAULT_THUMBNAIL_MAX_DIMENSION: u32 = 96;
pub const MIN_THUMBNAIL_DIMENSION: u32 = 32;
pub const MAX_THUMBNAIL_DIMENSION: u32 = 192;
pub const MAX_THUMBNAIL_RGBA_BYTES: usize =
    MAX_THUMBNAIL_DIMENSION as usize * MAX_THUMBNAIL_DIMENSION as usize * 4;
pub const DEFAULT_THUMBNAIL_CACHE_MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThumbnailMediaKind {
    Image,
    Video,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EntryThumbnail {
    pub relative_path: String,
    pub media_kind: ThumbnailMediaKind,
    pub width: u32,
    pub height: u32,
    pub revision: u64,
    #[serde(with = "super::base64_serde")]
    #[schemars(with = "String")]
    pub rgba_bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThumbnailCacheKey {
    pub volume_id: VolumeId,
    pub relative_path: String,
    pub max_size: u32,
    pub revision: u64,
}

impl ThumbnailCacheKey {
    #[must_use]
    pub fn for_volume(
        volume_id: VolumeId,
        relative_path: impl Into<String>,
        max_size: u32,
        revision: u64,
    ) -> Self {
        Self {
            volume_id,
            relative_path: relative_path.into(),
            max_size,
            revision,
        }
    }
}

#[derive(Debug)]
struct StoredThumbnail {
    value: EntryThumbnail,
    byte_size: usize,
    last_used_tick: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ThumbnailCacheStats {
    pub entries: usize,
    pub used_bytes: usize,
    pub max_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

#[derive(Debug)]
pub struct ThumbnailCache {
    max_bytes: usize,
    used_bytes: usize,
    next_tick: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    entries: HashMap<ThumbnailCacheKey, StoredThumbnail>,
    usage_by_tick: BTreeMap<u64, ThumbnailCacheKey>,
}

impl Default for ThumbnailCache {
    fn default() -> Self {
        Self::new(DEFAULT_THUMBNAIL_CACHE_MAX_BYTES)
    }
}

impl ThumbnailCache {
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
    pub fn stats(&self) -> ThumbnailCacheStats {
        ThumbnailCacheStats {
            entries: self.entries.len(),
            used_bytes: self.used_bytes,
            max_bytes: self.max_bytes,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
        }
    }

    pub fn get(&mut self, key: &ThumbnailCacheKey) -> Option<EntryThumbnail> {
        let Some(entry) = self.entries.get_mut(key) else {
            self.misses = self.misses.saturating_add(1);
            return None;
        };
        self.usage_by_tick.remove(&entry.last_used_tick);
        self.next_tick = self.next_tick.saturating_add(1);
        entry.last_used_tick = self.next_tick;
        self.usage_by_tick.insert(self.next_tick, key.clone());
        self.hits = self.hits.saturating_add(1);
        Some(entry.value.clone())
    }

    pub fn insert(&mut self, key: ThumbnailCacheKey, value: EntryThumbnail) -> bool {
        let byte_size = value.rgba_bytes.len();
        if byte_size > self.max_bytes {
            return false;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.usage_by_tick.remove(&prev.last_used_tick);
            self.used_bytes = self.used_bytes.saturating_sub(prev.byte_size);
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
            StoredThumbnail {
                value,
                byte_size,
                last_used_tick: tick,
            },
        );
        self.used_bytes = self.used_bytes.saturating_add(byte_size);
        true
    }

    pub fn invalidate_path_in_volume(
        &mut self,
        volume_id: &VolumeId,
        relative_path: &str,
    ) -> usize {
        let keys: Vec<ThumbnailCacheKey> = self
            .entries
            .keys()
            .filter(|key| key.volume_id == *volume_id && key.relative_path == relative_path)
            .cloned()
            .collect();
        self.remove_keys(&keys)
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
        let keys: Vec<ThumbnailCacheKey> = self
            .entries
            .keys()
            .filter(|key| {
                key.volume_id == *volume_id
                    && (key.relative_path == relative_path
                        || key.relative_path.starts_with(&prefix))
            })
            .cloned()
            .collect();
        self.remove_keys(&keys)
    }

    pub fn invalidate_volume(&mut self, volume_id: &VolumeId) -> usize {
        let keys: Vec<ThumbnailCacheKey> = self
            .entries
            .keys()
            .filter(|key| key.volume_id == *volume_id)
            .cloned()
            .collect();
        self.remove_keys(&keys)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.usage_by_tick.clear();
        self.used_bytes = 0;
    }

    fn remove_keys(&mut self, keys: &[ThumbnailCacheKey]) -> usize {
        let mut removed_count = 0;
        for key in keys {
            if let Some(removed) = self.entries.remove(key) {
                self.usage_by_tick.remove(&removed.last_used_tick);
                self.used_bytes = self.used_bytes.saturating_sub(removed.byte_size);
                removed_count += 1;
            }
        }
        removed_count
    }
}

#[derive(Debug)]
pub struct EntryThumbnailJob {
    session_id: SessionId,
    tab_id: TabId,
    volume_id: VolumeId,
    root: StorageRoot,
    image_engine: Arc<ImageEngine>,
    path: String,
    max_size: u32,
}

impl EntryThumbnailJob {
    pub(crate) fn new(
        session_id: SessionId,
        tab_id: TabId,
        volume_id: VolumeId,
        root: StorageRoot,
        image_engine: Arc<ImageEngine>,
        path: String,
        max_size: u32,
    ) -> Self {
        Self {
            session_id,
            tab_id,
            volume_id,
            root,
            image_engine,
            path,
            max_size,
        }
    }

    pub fn run(self, cancelled: impl Fn() -> bool) -> Result<CoreEvent, ZeexError> {
        if cancelled() {
            return Err(ZeexError::StaleDirectory { path: self.path });
        }
        let (thumbnail, cache_hit) = self.image_engine.load_thumbnail_in_volume(
            &self.volume_id,
            &self.root,
            &self.path,
            self.max_size,
        )?;
        if cancelled() {
            return Err(ZeexError::StaleDirectory { path: self.path });
        }
        Ok(CoreEvent::EntryThumbnailLoaded {
            session_id: self.session_id,
            tab_id: self.tab_id,
            thumbnail,
            cache_hit,
        })
    }
}

impl ImageEngine {
    pub fn thumbnail_cache_stats(&self) -> Result<ThumbnailCacheStats, ZeexError> {
        let guard = self.lock_state()?;
        Ok(guard.thumbnails.stats())
    }

    pub fn load_thumbnail(
        &self,
        root: &StorageRoot,
        relative_path: &str,
        max_size: u32,
    ) -> Result<(EntryThumbnail, bool), ZeexError> {
        self.load_thumbnail_in_volume(&VolumeId::primary(), root, relative_path, max_size)
    }

    pub fn load_thumbnail_in_volume(
        &self,
        volume_id: &VolumeId,
        root: &StorageRoot,
        relative_path: &str,
        max_size: u32,
    ) -> Result<(EntryThumbnail, bool), ZeexError> {
        let validated = root.resolve_non_root(relative_path)?;
        let canonical_relative = validated.relative_path();
        let (mut file, file_meta) = root.open_regular_file_with_metadata(canonical_relative)?;
        let format = detect_supported_format(&mut file, canonical_relative)?;
        let clamped_size = max_size.clamp(MIN_THUMBNAIL_DIMENSION, MAX_THUMBNAIL_DIMENSION);
        let generation = self.path_generation(volume_id, canonical_relative)?;
        let revision = super::compute_file_revision(&file_meta, generation);
        let cache_key = ThumbnailCacheKey::for_volume(
            volume_id.clone(),
            canonical_relative,
            clamped_size,
            revision,
        );

        {
            let mut guard = self.lock_state()?;
            if let Some(cached) = guard.thumbnails.get(&cache_key) {
                return Ok((cached, true));
            }
        }

        let _ = file
            .seek(SeekFrom::Start(0))
            .map_err(|error| map_fs_error(canonical_relative, &error))?;

        let preview = self.decode_preview_uncached(
            &mut file,
            format,
            canonical_relative,
            PreviewRequest {
                max_width: clamped_size,
                max_height: clamped_size,
            },
            revision,
        )?;
        if preview.rgba_bytes.len() > MAX_THUMBNAIL_RGBA_BYTES {
            return Err(ZeexError::ResourceLimitExceeded {
                resource: String::from("entry_thumbnail"),
                limit_bytes: MAX_THUMBNAIL_RGBA_BYTES as u64,
                reason: String::from("decoded thumbnail exceeds RGBA byte budget"),
            });
        }
        let thumbnail = EntryThumbnail {
            relative_path: canonical_relative.to_owned(),
            media_kind: ThumbnailMediaKind::Image,
            width: preview.width,
            height: preview.height,
            revision,
            rgba_bytes: preview.rgba_bytes,
        };

        {
            let mut guard = self.lock_state()?;
            let current_generation = guard
                .generations
                .get(&(volume_id.clone(), canonical_relative.to_owned()))
                .copied()
                .unwrap_or(0);
            if current_generation == generation {
                let _ = guard.thumbnails.insert(cache_key, thumbnail.clone());
            }
        }

        Ok((thumbnail, false))
    }
}
