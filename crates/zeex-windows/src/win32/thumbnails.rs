use std::collections::{BTreeMap, HashMap, HashSet};

use zeex_ui::{Row, is_thumbnailable_name, requested_thumbnail_pixels};

use super::{App, Input, invalidate};

pub(super) const DEFAULT_WINDOWS_THUMB_CACHE_BYTES: usize = 8 * 1024 * 1024;
const MAX_THUMBNAIL_BATCH: usize = 8;
const THUMBNAIL_LOOKAHEAD_ROWS: u32 = 4;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct WinThumbKey {
    pub(super) path: String,
    pub(super) size_bytes: u64,
    pub(super) modified_unix_secs: Option<u64>,
    pub(super) max_size: u32,
}

impl WinThumbKey {
    pub(super) fn for_row(row: &Row, max_size: u32) -> Self {
        Self {
            path: row.path.clone(),
            size_bytes: row.size_bytes,
            modified_unix_secs: row.modified_unix_secs,
            max_size,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct WinThumbnail {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) is_video: bool,
    pub(super) bgra_bytes: Vec<u8>,
}

struct StoredWinThumb {
    value: WinThumbnail,
    byte_size: usize,
    tick: u64,
}

pub(super) struct WinThumbnailStore {
    max_bytes: usize,
    used_bytes: usize,
    next_tick: u64,
    generation: u64,
    entries: HashMap<WinThumbKey, StoredWinThumb>,
    usage_by_tick: BTreeMap<u64, WinThumbKey>,
    in_flight: HashSet<String>,
    failed: HashSet<WinThumbKey>,
}

impl Default for WinThumbnailStore {
    fn default() -> Self {
        Self::new(DEFAULT_WINDOWS_THUMB_CACHE_BYTES)
    }
}

impl WinThumbnailStore {
    pub(super) fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            used_bytes: 0,
            next_tick: 0,
            generation: 0,
            entries: HashMap::new(),
            usage_by_tick: BTreeMap::new(),
            in_flight: HashSet::new(),
            failed: HashSet::new(),
        }
    }

    pub(super) fn get(&self, key: &WinThumbKey) -> Option<&WinThumbnail> {
        self.entries.get(key).map(|stored| &stored.value)
    }

    pub(super) fn reset_for_revision(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.in_flight.clear();
        self.failed.clear();
    }

    pub(super) fn clear_all(&mut self) {
        self.entries.clear();
        self.usage_by_tick.clear();
        self.in_flight.clear();
        self.failed.clear();
        self.used_bytes = 0;
        self.generation = self.generation.saturating_add(1);
    }

    fn should_request(&self, key: &WinThumbKey) -> bool {
        !self.entries.contains_key(key)
            && !self.in_flight.contains(&key.path)
            && !self.failed.contains(key)
    }

    fn insert_rgba(
        &mut self,
        key: WinThumbKey,
        width: u32,
        height: u32,
        is_video: bool,
        rgba: &[u8],
    ) {
        self.in_flight.remove(&key.path);
        self.failed.remove(&key);
        let expected = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .and_then(|px| px.checked_mul(4));
        if expected.is_none_or(|len| len == 0 || rgba.len() < len) {
            return;
        }
        let mut bgra = Vec::with_capacity(rgba.len());
        for &[r, g, b, a] in rgba.as_chunks::<4>().0 {
            let alpha = u16::from(a);
            let pr = u8::try_from((u16::from(r) * alpha + 127) / 255).unwrap_or(0);
            let pg = u8::try_from((u16::from(g) * alpha + 127) / 255).unwrap_or(0);
            let pb = u8::try_from((u16::from(b) * alpha + 127) / 255).unwrap_or(0);
            bgra.extend_from_slice(&[pb, pg, pr, a]);
        }
        let byte_size = bgra.len();
        if byte_size == 0 || byte_size > self.max_bytes {
            return;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.usage_by_tick.remove(&prev.tick);
            self.used_bytes = self.used_bytes.saturating_sub(prev.byte_size);
        }
        while self.used_bytes.saturating_add(byte_size) > self.max_bytes {
            let Some((_, oldest)) = self.usage_by_tick.pop_first() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.used_bytes = self.used_bytes.saturating_sub(evicted.byte_size);
            }
        }
        self.next_tick = self.next_tick.saturating_add(1);
        let tick = self.next_tick;
        self.usage_by_tick.insert(tick, key.clone());
        self.entries.insert(
            key,
            StoredWinThumb {
                value: WinThumbnail {
                    width,
                    height,
                    is_video,
                    bgra_bytes: bgra,
                },
                byte_size,
                tick,
            },
        );
        self.used_bytes = self.used_bytes.saturating_add(byte_size);
    }
}

#[derive(Clone, Copy)]
pub(super) struct ThumbnailLoadedPayload<'a> {
    pub(super) generation: u64,
    pub(super) revision: &'a str,
    pub(super) path: &'a str,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) is_video: bool,
    pub(super) rgba_bytes: &'a [u8],
}

impl App {
    pub(super) fn requested_thumbnail_max_size(&self) -> u32 {
        let slot_dp = self.layout_config().thumbnail_slot_size();
        let dpi_scale = u32::from(self.dpi.max(96)).saturating_mul(100) / 96;
        requested_thumbnail_pixels(slot_dp, dpi_scale)
    }

    pub(super) fn schedule_visible_thumbnails(&mut self) {
        self.schedule_visible_app_icons();
        let max_size = self.requested_thumbnail_max_size();
        let visible = self.layout_config().metrics().visible_rows.max(1);
        let (Some(folder), Some(connection)) = (&self.folder, &self.connection) else {
            return;
        };
        if folder.total == 0 {
            return;
        }
        let end = self
            .first_visible
            .saturating_add(visible)
            .saturating_add(THUMBNAIL_LOOKAHEAD_ROWS)
            .min(folder.total);
        let mut to_fetch = Vec::new();
        for index in self.first_visible..end {
            let Some(row) = folder.row_at(index) else {
                continue;
            };
            if row.folder || !is_thumbnailable_name(&row.name) {
                continue;
            }
            let key = WinThumbKey::for_row(row, max_size);
            if !self.thumbnails.should_request(&key) {
                continue;
            }
            to_fetch.push(row.path.clone());
            if to_fetch.len() >= MAX_THUMBNAIL_BATCH {
                break;
            }
        }
        if to_fetch.is_empty() {
            return;
        }
        let generation = self.thumbnails.generation;
        let revision = folder.revision.clone();
        for path in to_fetch {
            self.thumbnails.in_flight.insert(path.clone());
            let request = Input::LoadThumbnail {
                generation,
                revision: revision.clone(),
                path: path.clone(),
                max_size,
            };
            if connection.input.try_send(request).is_err() {
                self.thumbnails.in_flight.remove(&path);
                break;
            }
        }
    }

    pub(super) fn apply_thumbnail_loaded(&mut self, payload: ThumbnailLoadedPayload<'_>) {
        self.thumbnails.in_flight.remove(payload.path);
        let max_size = self.requested_thumbnail_max_size();
        let Some(folder) = self.folder.as_ref() else {
            return;
        };
        if self.thumbnails.generation != payload.generation || folder.revision != payload.revision {
            return;
        }
        let Some(row) = folder.rows.iter().find(|r| r.path == payload.path) else {
            return;
        };
        let key = WinThumbKey::for_row(row, max_size);
        self.thumbnails.insert_rgba(
            key,
            payload.width,
            payload.height,
            payload.is_video,
            payload.rgba_bytes,
        );
        invalidate(self.list);
    }

    pub(super) fn apply_thumbnail_failed(&mut self, generation: u64, revision: &str, path: &str) {
        self.thumbnails.in_flight.remove(path);
        let max_size = self.requested_thumbnail_max_size();
        let Some(folder) = self.folder.as_ref() else {
            return;
        };
        if self.thumbnails.generation != generation || folder.revision != revision {
            return;
        }
        if let Some(row) = folder.rows.iter().find(|r| r.path == path) {
            self.thumbnails
                .failed
                .insert(WinThumbKey::for_row(row, max_size));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{WinThumbKey, WinThumbnailStore};

    #[test]
    fn thumbnail_store_separates_keys_by_max_size_and_enforces_byte_budget() {
        let mut store = WinThumbnailStore::new(64);
        let key_128 = WinThumbKey {
            path: "photo.jpg".into(),
            size_bytes: 1024,
            modified_unix_secs: Some(100),
            max_size: 128,
        };
        let key_160 = WinThumbKey {
            path: "photo.jpg".into(),
            size_bytes: 1024,
            modified_unix_secs: Some(100),
            max_size: 160,
        };
        let key_192 = WinThumbKey {
            path: "other.jpg".into(),
            size_bytes: 2048,
            modified_unix_secs: Some(200),
            max_size: 192,
        };
        let rgba = vec![255_u8; 32];
        store.insert_rgba(key_128.clone(), 4, 2, false, &rgba);
        store.insert_rgba(key_160.clone(), 4, 2, false, &rgba);
        assert!(store.get(&key_128).is_some());
        assert!(store.get(&key_160).is_some());

        store.insert_rgba(key_192.clone(), 4, 2, true, &rgba);
        assert!(store.get(&key_128).is_none());
        assert!(store.get(&key_160).is_some());
        assert!(store.get(&key_192).is_some());
    }
}
