use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::fs::VolumeId;
use crate::image::ThumbnailMediaKind;
use crate::image::thumbnail_disk_cache::{ThumbnailDiskCacheSettings, ThumbnailDiskCacheStatus};
use crate::image::thumbnail_disk_codec::{SourceFingerprint, ThumbnailDiskFormat};

const INDEX_FILE_NAME: &str = "index.json";
const JOURNAL_FILE_NAME: &str = "journal.log";
const INDEX_SCHEMA_VERSION: u32 = 1;
pub(super) const JOURNAL_COMPACT_THRESHOLD: usize = 2_048;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DiskEntryKey {
    pub(super) volume_id: VolumeId,
    pub(super) relative_path: String,
    pub(super) max_size: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DiskEntryRecord {
    pub(super) file_rel: String,
    pub(super) file_bytes: u64,
    pub(super) fingerprint: SourceFingerprint,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) media_kind: ThumbnailMediaKind,
    pub(super) format: ThumbnailDiskFormat,
    pub(super) last_used_tick: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PersistedIndexFile {
    schema_version: u32,
    next_tick: u64,
    entries: Vec<PersistedIndexItem>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedIndexItem {
    key: DiskEntryKey,
    record: DiskEntryRecord,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(super) enum JournalOp {
    Put {
        key: DiskEntryKey,
        record: DiskEntryRecord,
    },
    Remove {
        key: DiskEntryKey,
    },
    Touch {
        key: DiskEntryKey,
        tick: u64,
    },
    Clear,
}

#[derive(Debug)]
pub(super) struct DiskCacheState {
    pub(super) settings: ThumbnailDiskCacheSettings,
    pub(super) used_bytes: u64,
    pub(super) next_tick: u64,
    pub(super) hits: u64,
    pub(super) misses: u64,
    pub(super) evictions: u64,
    pub(super) orphan_removals: u64,
    pub(super) dropped_stale_writes: u64,
    pub(super) mutation_seq: u64,
    pub(super) clear_epoch: u64,
    pub(super) active_decodes: usize,
    pub(super) path_invalidations: HashMap<(VolumeId, String), u64>,
    pub(super) prefix_invalidations: HashMap<(VolumeId, String), u64>,
    pub(super) entries: HashMap<DiskEntryKey, DiskEntryRecord>,
    pub(super) lru_by_tick: BTreeMap<u64, DiskEntryKey>,
    pub(super) by_volume_path: BTreeMap<(VolumeId, String), Vec<u32>>,
    pub(super) created_shards: HashSet<String>,
    pub(super) orphan_cursor: Option<(VolumeId, String)>,
    pub(super) journal_ops_since_compact: usize,
    pub(super) touches_since_journal: u64,
}

impl DiskCacheState {
    pub(super) fn new(settings: ThumbnailDiskCacheSettings) -> Self {
        Self {
            settings,
            used_bytes: 0,
            next_tick: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            orphan_removals: 0,
            dropped_stale_writes: 0,
            mutation_seq: 1,
            clear_epoch: 1,
            active_decodes: 0,
            path_invalidations: HashMap::new(),
            prefix_invalidations: HashMap::new(),
            entries: HashMap::new(),
            lru_by_tick: BTreeMap::new(),
            by_volume_path: BTreeMap::new(),
            created_shards: HashSet::new(),
            orphan_cursor: None,
            journal_ops_since_compact: 0,
            touches_since_journal: 0,
        }
    }

    pub(super) fn status(&self) -> ThumbnailDiskCacheStatus {
        ThumbnailDiskCacheStatus {
            enabled: self.settings.enabled,
            used_bytes: self.used_bytes,
            max_bytes: self.settings.max_bytes,
            entry_count: u64::try_from(self.entries.len()).unwrap_or(u64::MAX),
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            orphan_removals: self.orphan_removals,
        }
    }

    pub(super) fn insert_record(
        &mut self,
        key: DiskEntryKey,
        record: DiskEntryRecord,
    ) -> Option<String> {
        let mut replaced_file = None;
        if let Some(prev) = self.entries.remove(&key) {
            self.lru_by_tick.remove(&prev.last_used_tick);
            self.used_bytes = self.used_bytes.saturating_sub(prev.file_bytes);
            if prev.file_rel != record.file_rel {
                replaced_file = Some(prev.file_rel);
            }
        }
        let tick = record.last_used_tick;
        self.next_tick = self.next_tick.max(tick);
        self.used_bytes = self.used_bytes.saturating_add(record.file_bytes);
        self.lru_by_tick.insert(tick, key.clone());
        let sizes = self
            .by_volume_path
            .entry((key.volume_id.clone(), key.relative_path.clone()))
            .or_default();
        if !sizes.contains(&key.max_size) {
            sizes.push(key.max_size);
        }
        self.entries.insert(key, record);
        replaced_file
    }

    pub(super) fn remove_key(&mut self, key: &DiskEntryKey) -> Option<DiskEntryRecord> {
        let removed = self.entries.remove(key)?;
        self.lru_by_tick.remove(&removed.last_used_tick);
        self.used_bytes = self.used_bytes.saturating_sub(removed.file_bytes);
        let vp = (key.volume_id.clone(), key.relative_path.clone());
        if let Some(sizes) = self.by_volume_path.get_mut(&vp) {
            sizes.retain(|&size| size != key.max_size);
            if sizes.is_empty() {
                self.by_volume_path.remove(&vp);
            }
        }
        Some(removed)
    }

    pub(super) fn evict_over_limit(&mut self) -> Vec<(DiskEntryKey, String)> {
        let mut evicted = Vec::new();
        while self.used_bytes > self.settings.max_bytes {
            let Some((_, oldest_key)) = self.lru_by_tick.pop_first() else {
                break;
            };
            if let Some(record) = self.entries.remove(&oldest_key) {
                self.used_bytes = self.used_bytes.saturating_sub(record.file_bytes);
                self.evictions = self.evictions.saturating_add(1);
                let vp = (
                    oldest_key.volume_id.clone(),
                    oldest_key.relative_path.clone(),
                );
                if let Some(sizes) = self.by_volume_path.get_mut(&vp) {
                    sizes.retain(|&size| size != oldest_key.max_size);
                    if sizes.is_empty() {
                        self.by_volume_path.remove(&vp);
                    }
                }
                evicted.push((oldest_key, record.file_rel));
            }
        }
        evicted
    }

    pub(super) fn matching_keys_for_prefix(
        &self,
        volume_id: &VolumeId,
        relative_path: &str,
    ) -> Vec<DiskEntryKey> {
        let mut keys = Vec::new();
        if relative_path.is_empty() {
            let start = (volume_id.clone(), String::new());
            for ((vol, path), sizes) in self.by_volume_path.range(start..) {
                if vol != volume_id {
                    break;
                }
                for &max_size in sizes {
                    keys.push(DiskEntryKey {
                        volume_id: vol.clone(),
                        relative_path: path.clone(),
                        max_size,
                    });
                }
            }
            return keys;
        }
        let exact = (volume_id.clone(), relative_path.to_owned());
        if let Some(sizes) = self.by_volume_path.get(&exact) {
            for &max_size in sizes {
                keys.push(DiskEntryKey {
                    volume_id: volume_id.clone(),
                    relative_path: relative_path.to_owned(),
                    max_size,
                });
            }
        }
        let prefix = format!("{relative_path}/");
        let start = (volume_id.clone(), prefix.clone());
        for ((vol, path), sizes) in self.by_volume_path.range(start..) {
            if vol != volume_id || !path.starts_with(&prefix) {
                break;
            }
            for &max_size in sizes {
                keys.push(DiskEntryKey {
                    volume_id: vol.clone(),
                    relative_path: path.clone(),
                    max_size,
                });
            }
        }
        keys
    }

    pub(super) fn record_invalidation(
        &mut self,
        volume_id: &VolumeId,
        prefix: &str,
        exact_only: bool,
    ) {
        self.mutation_seq = self.mutation_seq.saturating_add(1);
        if self.active_decodes == 0 {
            return;
        }
        let seq = self.mutation_seq;
        if exact_only {
            self.path_invalidations
                .insert((volume_id.clone(), prefix.to_owned()), seq);
        } else {
            self.prefix_invalidations
                .insert((volume_id.clone(), prefix.to_owned()), seq);
        }
    }

    pub(super) fn is_token_valid(
        &self,
        volume_id: &VolumeId,
        relative_path: &str,
        start_seq: u64,
        clear_epoch: u64,
    ) -> bool {
        if self.clear_epoch != clear_epoch {
            return false;
        }
        if self
            .path_invalidations
            .get(&(volume_id.clone(), relative_path.to_owned()))
            .is_some_and(|&seq| seq > start_seq)
        {
            return false;
        }
        if self
            .prefix_invalidations
            .get(&(volume_id.clone(), String::new()))
            .is_some_and(|&seq| seq > start_seq)
        {
            return false;
        }
        if self
            .prefix_invalidations
            .get(&(volume_id.clone(), relative_path.to_owned()))
            .is_some_and(|&seq| seq > start_seq)
        {
            return false;
        }
        let mut cursor = relative_path;
        while let Some((parent, _)) = cursor.rsplit_once('/') {
            if self
                .prefix_invalidations
                .get(&(volume_id.clone(), parent.to_owned()))
                .is_some_and(|&seq| seq > start_seq)
            {
                return false;
            }
            cursor = parent;
        }
        true
    }

    pub(super) fn snapshot_index(&self) -> PersistedIndexFile {
        let entries = self
            .entries
            .iter()
            .map(|(key, record)| PersistedIndexItem {
                key: key.clone(),
                record: record.clone(),
            })
            .collect();
        PersistedIndexFile {
            schema_version: INDEX_SCHEMA_VERSION,
            next_tick: self.next_tick,
            entries,
        }
    }
}

pub(super) fn write_file_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.flush()
}

pub(super) fn append_journal_op(cache_dir: &Path, op: &JournalOp) -> io::Result<()> {
    let Ok(mut line) = serde_json::to_string(op) else {
        return Ok(());
    };
    line.push('\n');
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(cache_dir.join(JOURNAL_FILE_NAME))?;
    file.write_all(line.as_bytes())
}

pub(super) fn write_index_and_reset_journal(
    cache_dir: &Path,
    snapshot: &PersistedIndexFile,
    tmp_seq: &AtomicU64,
) -> io::Result<()> {
    fs::create_dir_all(cache_dir)?;
    let encoded = serde_json::to_vec(snapshot)
        .map_err(|error| io::Error::other(format!("index serialize failed: {error}")))?;
    let seq = tmp_seq.fetch_add(1, Ordering::Relaxed);
    let tmp_index = cache_dir.join(format!("{INDEX_FILE_NAME}.{seq}.tmp"));
    let final_index = cache_dir.join(INDEX_FILE_NAME);
    if let Err(err) = write_file_bytes(&tmp_index, &encoded) {
        let _ = fs::remove_file(&tmp_index);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp_index, &final_index) {
        let _ = fs::remove_file(&tmp_index);
        return Err(err);
    }
    let _ = fs::remove_file(cache_dir.join(JOURNAL_FILE_NAME));
    Ok(())
}

pub(super) fn load_and_reconcile_startup(
    cache_dir: &Path,
    state_arc: &Arc<Mutex<DiskCacheState>>,
    startup_scans: &AtomicU64,
    tmp_seq: &AtomicU64,
) {
    if !cache_dir.exists() {
        return;
    }
    let Ok(mut state) = state_arc.lock() else {
        return;
    };
    load_index_and_journal_into_state(cache_dir, &mut state);
    startup_scans.fetch_add(1, Ordering::AcqRel);
    let actual_files = scan_and_clean_disk_files(cache_dir, &mut state);
    reconcile_state_with_disk_files(cache_dir, &mut state, &actual_files);
    let evicted = state.evict_over_limit();
    for (_, file_rel) in evicted {
        let _ = fs::remove_file(cache_dir.join(file_rel));
    }
    state.journal_ops_since_compact = 0;
    let snapshot = state.snapshot_index();
    drop(state);
    let _ = write_index_and_reset_journal(cache_dir, &snapshot, tmp_seq);
}

fn load_index_and_journal_into_state(cache_dir: &Path, state: &mut DiskCacheState) {
    if let Ok(bytes) = fs::read(cache_dir.join(INDEX_FILE_NAME))
        && let Ok(parsed) = serde_json::from_slice::<PersistedIndexFile>(&bytes)
        && parsed.schema_version == INDEX_SCHEMA_VERSION
    {
        state.next_tick = parsed.next_tick;
        for item in parsed.entries {
            let _ = state.insert_record(item.key, item.record);
        }
    }
    let Ok(journal_file) = File::open(cache_dir.join(JOURNAL_FILE_NAME)) else {
        return;
    };
    let reader = BufReader::new(journal_file);
    for line_res in reader.lines() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(op) = serde_json::from_str::<JournalOp>(trimmed) else {
            continue;
        };
        match op {
            JournalOp::Put { key, record } => {
                let _ = state.insert_record(key, record);
            }
            JournalOp::Remove { key } => {
                let _ = state.remove_key(&key);
            }
            JournalOp::Touch { key, tick } => {
                if let Some(prev_tick) = state.entries.get(&key).map(|rec| rec.last_used_tick) {
                    state.lru_by_tick.remove(&prev_tick);
                    state.next_tick = state.next_tick.max(tick);
                    state.lru_by_tick.insert(tick, key.clone());
                    if let Some(rec) = state.entries.get_mut(&key) {
                        rec.last_used_tick = tick;
                    }
                }
            }
            JournalOp::Clear => {
                state.entries.clear();
                state.lru_by_tick.clear();
                state.by_volume_path.clear();
                state.used_bytes = 0;
            }
        }
    }
}

fn scan_and_clean_disk_files(cache_dir: &Path, state: &mut DiskCacheState) -> HashMap<String, u64> {
    let mut found = HashMap::new();
    let Ok(top_entries) = fs::read_dir(cache_dir) else {
        return found;
    };
    for entry_res in top_entries {
        let Ok(entry) = entry_res else {
            continue;
        };
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_file() {
            if name != INDEX_FILE_NAME && name != JOURNAL_FILE_NAME {
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        if meta.is_dir() && is_shard_dir_name(&name) {
            state.created_shards.insert(name.clone());
            scan_shard_dir(&path, &name, &mut found);
        }
    }
    found
}

fn scan_shard_dir(shard_path: &Path, shard_name: &str, found: &mut HashMap<String, u64>) {
    let Ok(entries) = fs::read_dir(shard_path) else {
        return;
    };
    for entry_res in entries {
        let Ok(entry) = entry_res else {
            continue;
        };
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if Path::new(&name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("tmp"))
        {
            let _ = fs::remove_file(&path);
            continue;
        }
        found.insert(format!("{shard_name}/{name}"), meta.len());
    }
}

fn reconcile_state_with_disk_files(
    cache_dir: &Path,
    state: &mut DiskCacheState,
    actual_files: &HashMap<String, u64>,
) {
    let mut kept_files = HashSet::new();
    let all_keys: Vec<DiskEntryKey> = state.entries.keys().cloned().collect();
    for key in all_keys {
        let file_rel = state
            .entries
            .get(&key)
            .map(|rec| rec.file_rel.clone())
            .unwrap_or_default();
        if let Some(&actual_len) = actual_files.get(&file_rel) {
            kept_files.insert(file_rel);
            if let Some(rec) = state.entries.get_mut(&key)
                && rec.file_bytes != actual_len
            {
                state.used_bytes = state
                    .used_bytes
                    .saturating_sub(rec.file_bytes)
                    .saturating_add(actual_len);
                rec.file_bytes = actual_len;
            }
        } else {
            let _ = state.remove_key(&key);
        }
    }
    for file_rel in actual_files.keys() {
        if !kept_files.contains(file_rel) {
            let _ = fs::remove_file(cache_dir.join(file_rel));
        }
    }
    state.used_bytes = state
        .entries
        .values()
        .fold(0_u64, |acc, rec| acc.saturating_add(rec.file_bytes));
}

fn is_shard_dir_name(name: &str) -> bool {
    name.len() == 2 && name.bytes().all(|b| b.is_ascii_hexdigit())
}
