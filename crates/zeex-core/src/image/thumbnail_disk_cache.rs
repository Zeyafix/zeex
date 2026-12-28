use std::collections::HashMap;
use std::fs;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contracts::ZeexError;
use crate::fs::{SourcePresence, StorageRoot, VolumeId, VolumeRegistry};
use crate::image::thumbnail_disk_codec::{
    SourceFingerprint, ThumbnailEncoderProvider, decode_thumbnail_payload,
    encode_thumbnail_payload, relative_cache_file_name,
};
use crate::image::thumbnail_disk_store::{
    DiskCacheState, DiskEntryKey, DiskEntryRecord, JOURNAL_COMPACT_THRESHOLD, JournalOp,
    append_journal_op, load_and_reconcile_startup, write_file_bytes, write_index_and_reset_journal,
};
use crate::image::{EntryThumbnail, ThumbnailMediaKind};

pub const DEFAULT_THUMBNAIL_DISK_CACHE_MAX_BYTES: u64 = 128 * 1024 * 1024;
pub const MIN_THUMBNAIL_DISK_CACHE_MAX_BYTES: u64 = 64 * 1024;
pub const MAX_THUMBNAIL_DISK_CACHE_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const DEFAULT_ORPHAN_CHECK_BATCH_SIZE: usize = 64;

const TOUCH_JOURNAL_STRIDE: u64 = 64;
const WRITER_QUEUE_CAPACITY: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThumbnailDiskCacheSettings {
    pub enabled: bool,
    pub max_bytes: u64,
}

impl Default for ThumbnailDiskCacheSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_bytes: DEFAULT_THUMBNAIL_DISK_CACHE_MAX_BYTES,
        }
    }
}

impl ThumbnailDiskCacheSettings {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn validate(self) -> Result<(), ZeexError> {
        if self.max_bytes < MIN_THUMBNAIL_DISK_CACHE_MAX_BYTES {
            return Err(ZeexError::InvalidIdentifier {
                field: String::from("maxBytes"),
                reason: format!(
                    "thumbnail disk cache limit must be at least {MIN_THUMBNAIL_DISK_CACHE_MAX_BYTES} bytes"
                ),
            });
        }
        if self.max_bytes > MAX_THUMBNAIL_DISK_CACHE_MAX_BYTES {
            return Err(ZeexError::InvalidIdentifier {
                field: String::from("maxBytes"),
                reason: format!(
                    "thumbnail disk cache limit must not exceed {MAX_THUMBNAIL_DISK_CACHE_MAX_BYTES} bytes"
                ),
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThumbnailDiskCacheStatus {
    pub enabled: bool,
    pub used_bytes: u64,
    pub max_bytes: u64,
    pub entry_count: u64,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub orphan_removals: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ThumbnailDiskCacheDiagnostics {
    pub startup_reconcile_scans: u64,
    pub runtime_directory_scans: u64,
    pub dropped_stale_writes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OrphanPruneReport {
    pub checked_paths: u64,
    pub removed_entries: u64,
    pub freed_bytes: u64,
    pub deferred_inaccessible: u64,
    pub deferred_offline_volumes: u64,
    pub has_more: bool,
}

pub(crate) struct DiskDecodeGuard {
    state: Arc<Mutex<DiskCacheState>>,
    pub(crate) start_seq: u64,
    pub(crate) clear_epoch: u64,
    pub(crate) enabled_at_start: bool,
}

impl std::fmt::Debug for DiskDecodeGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskDecodeGuard")
            .field("start_seq", &self.start_seq)
            .field("clear_epoch", &self.clear_epoch)
            .field("enabled_at_start", &self.enabled_at_start)
            .finish_non_exhaustive()
    }
}

impl Drop for DiskDecodeGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.active_decodes = guard.active_decodes.saturating_sub(1);
            if guard.active_decodes == 0 {
                guard.path_invalidations.clear();
                guard.prefix_invalidations.clear();
            }
        }
    }
}

enum WriterMessage {
    Write(Box<WriteJob>),
    Flush(mpsc::Sender<()>),
    Shutdown,
}

struct WriteJob {
    volume_id: VolumeId,
    relative_path: String,
    max_size: u32,
    fingerprint: SourceFingerprint,
    width: u32,
    height: u32,
    media_kind: ThumbnailMediaKind,
    rgba_bytes: Vec<u8>,
    guard: DiskDecodeGuard,
}

struct WriterContext {
    cache_dir: PathBuf,
    state: Arc<Mutex<DiskCacheState>>,
    encoder: Arc<Mutex<Option<Arc<dyn ThumbnailEncoderProvider>>>>,
    tmp_seq: Arc<AtomicU64>,
}

pub struct ThumbnailDiskCache {
    cache_dir: PathBuf,
    state: Arc<Mutex<DiskCacheState>>,
    encoder: Arc<Mutex<Option<Arc<dyn ThumbnailEncoderProvider>>>>,
    startup_reconcile_scans: Arc<AtomicU64>,
    runtime_directory_scans: Arc<AtomicU64>,
    tmp_seq: Arc<AtomicU64>,
    writer_tx: Mutex<Option<mpsc::SyncSender<WriterMessage>>>,
    writer_handle: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for ThumbnailDiskCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThumbnailDiskCache")
            .field("cache_dir", &self.cache_dir)
            .finish_non_exhaustive()
    }
}

impl Drop for ThumbnailDiskCache {
    fn drop(&mut self) {
        if let Ok(mut tx_slot) = self.writer_tx.lock()
            && let Some(tx) = tx_slot.take()
        {
            let _ = tx.send(WriterMessage::Shutdown);
        }
        if let Ok(mut handle_slot) = self.writer_handle.lock()
            && let Some(handle) = handle_slot.take()
        {
            let _ = handle.join();
        }
        if let Ok(state) = self.state.lock()
            && state.journal_ops_since_compact > 0
        {
            let snapshot = state.snapshot_index();
            drop(state);
            let _ = write_index_and_reset_journal(&self.cache_dir, &snapshot, &self.tmp_seq);
        }
    }
}

impl ThumbnailDiskCache {
    pub fn open(
        cache_dir: impl Into<PathBuf>,
        settings: ThumbnailDiskCacheSettings,
    ) -> Result<Self, ZeexError> {
        settings.validate()?;
        let cache_dir = cache_dir.into();
        let state = Arc::new(Mutex::new(DiskCacheState::new(settings)));
        let encoder: Arc<Mutex<Option<Arc<dyn ThumbnailEncoderProvider>>>> =
            Arc::new(Mutex::new(None));
        let startup_reconcile_scans = Arc::new(AtomicU64::new(0));
        let runtime_directory_scans = Arc::new(AtomicU64::new(0));
        let tmp_seq = Arc::new(AtomicU64::new(1));

        load_and_reconcile_startup(&cache_dir, &state, &startup_reconcile_scans, &tmp_seq);

        let (tx, rx) = mpsc::sync_channel::<WriterMessage>(WRITER_QUEUE_CAPACITY);
        let ctx = WriterContext {
            cache_dir: cache_dir.clone(),
            state: Arc::clone(&state),
            encoder: Arc::clone(&encoder),
            tmp_seq: Arc::clone(&tmp_seq),
        };
        let handle = thread::Builder::new()
            .name(String::from("zeex-thumb-disk"))
            .spawn(move || run_writer_loop(&rx, &ctx))
            .map_err(|error| ZeexError::Internal {
                detail: format!("failed to spawn thumbnail disk writer: {error}"),
            })?;

        Ok(Self {
            cache_dir,
            state,
            encoder,
            startup_reconcile_scans,
            runtime_directory_scans,
            tmp_seq,
            writer_tx: Mutex::new(Some(tx)),
            writer_handle: Mutex::new(Some(handle)),
        })
    }

    #[must_use]
    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn set_encoder_provider(&self, provider: Option<Arc<dyn ThumbnailEncoderProvider>>) {
        if let Ok(mut guard) = self.encoder.lock() {
            *guard = provider;
        }
    }

    pub fn flush_pending_writes(&self) {
        let sender = self
            .writer_tx
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().cloned());
        if let Some(tx) = sender {
            let (done_tx, done_rx) = mpsc::channel();
            if tx.send(WriterMessage::Flush(done_tx)).is_ok() {
                let _ = done_rx.recv();
            }
        }
    }

    pub fn status(&self) -> ThumbnailDiskCacheStatus {
        self.flush_pending_writes();
        self.state
            .lock()
            .map_or_else(|_| ThumbnailDiskCacheStatus::default(), |g| g.status())
    }

    #[must_use]
    pub fn diagnostics(&self) -> ThumbnailDiskCacheDiagnostics {
        let dropped = self
            .state
            .lock()
            .map_or(0, |guard| guard.dropped_stale_writes);
        ThumbnailDiskCacheDiagnostics {
            startup_reconcile_scans: self.startup_reconcile_scans.load(Ordering::Acquire),
            runtime_directory_scans: self.runtime_directory_scans.load(Ordering::Acquire),
            dropped_stale_writes: dropped,
        }
    }

    pub(crate) fn begin_decode(&self) -> Option<DiskDecodeGuard> {
        let mut guard = self.state.lock().ok()?;
        guard.active_decodes = guard.active_decodes.saturating_add(1);
        Some(DiskDecodeGuard {
            state: Arc::clone(&self.state),
            start_seq: guard.mutation_seq,
            clear_epoch: guard.clear_epoch,
            enabled_at_start: guard.settings.enabled,
        })
    }

    pub(crate) fn is_decode_still_valid(
        &self,
        guard: &DiskDecodeGuard,
        volume_id: &VolumeId,
        relative_path: &str,
    ) -> bool {
        self.state.lock().is_ok_and(|mut state| {
            let valid =
                state.is_token_valid(volume_id, relative_path, guard.start_seq, guard.clear_epoch);
            if !valid {
                state.dropped_stale_writes = state.dropped_stale_writes.saturating_add(1);
            }
            valid
        })
    }

    pub(crate) fn get(
        &self,
        volume_id: &VolumeId,
        relative_path: &str,
        max_size: u32,
        fingerprint: SourceFingerprint,
        revision: u64,
    ) -> Option<EntryThumbnail> {
        let key = DiskEntryKey {
            volume_id: volume_id.clone(),
            relative_path: relative_path.to_owned(),
            max_size,
        };
        let lookup = {
            let mut state = self.state.lock().ok()?;
            if !state.settings.enabled {
                return None;
            }
            let Some(existing) = state.entries.get(&key) else {
                state.misses = state.misses.saturating_add(1);
                return None;
            };
            if existing.fingerprint != fingerprint {
                let outdated = state.remove_key(&key);
                state.misses = state.misses.saturating_add(1);
                drop(state);
                if let Some(rec) = outdated {
                    let _ = fs::remove_file(self.cache_dir.join(&rec.file_rel));
                    let _ = append_journal_op(&self.cache_dir, &JournalOp::Remove { key });
                }
                return None;
            }
            let file_rel = existing.file_rel.clone();
            let format = existing.format;
            let width = existing.width;
            let height = existing.height;
            let media_kind = existing.media_kind;
            let old_tick = existing.last_used_tick;
            state.next_tick = state.next_tick.saturating_add(1);
            let new_tick = state.next_tick;
            state.lru_by_tick.remove(&old_tick);
            state.lru_by_tick.insert(new_tick, key.clone());
            if let Some(entry_mut) = state.entries.get_mut(&key) {
                entry_mut.last_used_tick = new_tick;
            }
            (file_rel, format, width, height, media_kind, new_tick)
        };

        let (file_rel, format, expected_w, expected_h, media_kind, new_tick) = lookup;
        let full_path = self.cache_dir.join(&file_rel);
        let Ok(raw_bytes) = fs::read(&full_path) else {
            self.drop_missing_or_corrupt_entry(&key, &file_rel, false);
            return None;
        };
        let Some((width, height, rgba_bytes)) = decode_thumbnail_payload(format, &raw_bytes) else {
            self.drop_missing_or_corrupt_entry(&key, &file_rel, true);
            return None;
        };
        if width != expected_w || height != expected_h {
            self.drop_missing_or_corrupt_entry(&key, &file_rel, true);
            return None;
        }

        let should_log_touch = self.state.lock().is_ok_and(|mut state| {
            state.hits = state.hits.saturating_add(1);
            state.touches_since_journal = state.touches_since_journal.saturating_add(1);
            if state.touches_since_journal >= TOUCH_JOURNAL_STRIDE {
                state.touches_since_journal = 0;
                state.journal_ops_since_compact = state.journal_ops_since_compact.saturating_add(1);
                true
            } else {
                false
            }
        });
        if should_log_touch {
            let _ = append_journal_op(
                &self.cache_dir,
                &JournalOp::Touch {
                    key,
                    tick: new_tick,
                },
            );
        }

        Some(EntryThumbnail {
            relative_path: relative_path.to_owned(),
            media_kind,
            width,
            height,
            revision,
            rgba_bytes,
        })
    }

    pub(crate) fn enqueue_write(
        &self,
        volume_id: VolumeId,
        relative_path: String,
        max_size: u32,
        fingerprint: SourceFingerprint,
        thumbnail: &EntryThumbnail,
        guard: DiskDecodeGuard,
    ) {
        if !guard.enabled_at_start {
            return;
        }
        let sender = self
            .writer_tx
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().cloned());
        let Some(tx) = sender else {
            return;
        };
        let job = WriteJob {
            volume_id,
            relative_path,
            max_size,
            fingerprint,
            width: thumbnail.width,
            height: thumbnail.height,
            media_kind: thumbnail.media_kind,
            rgba_bytes: thumbnail.rgba_bytes.clone(),
            guard,
        };
        let _ = tx.send(WriterMessage::Write(Box::new(job)));
    }

    pub fn update_settings(
        &self,
        settings: ThumbnailDiskCacheSettings,
    ) -> Result<ThumbnailDiskCacheStatus, ZeexError> {
        settings.validate()?;
        let (evicted, snapshot_opt, disabled_now) = {
            let mut state = self.state.lock().map_err(|_| ZeexError::Internal {
                detail: String::from("thumbnail disk cache lock poisoned"),
            })?;
            let was_enabled = state.settings.enabled;
            state.settings = settings;
            if was_enabled && !settings.enabled {
                state.mutation_seq = state.mutation_seq.saturating_add(1);
                state.clear_epoch = state.clear_epoch.saturating_add(1);
            }
            let evicted = state.evict_over_limit();
            let snapshot_opt = if evicted.is_empty() {
                None
            } else {
                state.journal_ops_since_compact = 0;
                Some(state.snapshot_index())
            };
            (evicted, snapshot_opt, !settings.enabled)
        };
        if disabled_now {
            self.flush_pending_writes();
        }
        for (_, file_rel) in &evicted {
            let _ = fs::remove_file(self.cache_dir.join(file_rel));
        }
        if let Some(snapshot) = snapshot_opt {
            let _ = write_index_and_reset_journal(&self.cache_dir, &snapshot, &self.tmp_seq);
        }
        Ok(self.status())
    }

    pub fn clear(&self) -> Result<(u64, u64, ThumbnailDiskCacheStatus), ZeexError> {
        {
            let mut state = self.state.lock().map_err(|_| ZeexError::Internal {
                detail: String::from("thumbnail disk cache lock poisoned"),
            })?;
            state.clear_epoch = state.clear_epoch.saturating_add(1);
            state.mutation_seq = state.mutation_seq.saturating_add(1);
        }
        self.flush_pending_writes();
        let (files_to_remove, removed_entries, freed_bytes, snapshot) = {
            let mut state = self.state.lock().map_err(|_| ZeexError::Internal {
                detail: String::from("thumbnail disk cache lock poisoned"),
            })?;
            let removed_entries = u64::try_from(state.entries.len()).unwrap_or(u64::MAX);
            let freed_bytes = state.used_bytes;
            let files: Vec<String> = state
                .entries
                .values()
                .map(|rec| rec.file_rel.clone())
                .collect();
            state.entries.clear();
            state.lru_by_tick.clear();
            state.by_volume_path.clear();
            state.used_bytes = 0;
            state.orphan_cursor = None;
            state.journal_ops_since_compact = 0;
            state.touches_since_journal = 0;
            let snapshot = state.snapshot_index();
            (files, removed_entries, freed_bytes, snapshot)
        };
        for file_rel in files_to_remove {
            let _ = fs::remove_file(self.cache_dir.join(&file_rel));
        }
        let _ = write_index_and_reset_journal(&self.cache_dir, &snapshot, &self.tmp_seq);
        let status = self
            .state
            .lock()
            .map_or_else(|_| ThumbnailDiskCacheStatus::default(), |g| g.status());
        Ok((removed_entries, freed_bytes, status))
    }

    pub fn invalidate_path_in_volume(&self, volume_id: &VolumeId, relative_path: &str) -> usize {
        self.invalidate_matching(volume_id, relative_path, true)
    }

    pub fn invalidate_path_or_prefix_in_volume(
        &self,
        volume_id: &VolumeId,
        relative_path: &str,
    ) -> usize {
        self.invalidate_matching(volume_id, relative_path, false)
    }

    fn invalidate_matching(
        &self,
        volume_id: &VolumeId,
        relative_path: &str,
        exact_only: bool,
    ) -> usize {
        let (removed_files, removed_keys, should_compact) = {
            let Ok(mut state) = self.state.lock() else {
                return 0;
            };
            state.record_invalidation(volume_id, relative_path, exact_only);
            let keys = if exact_only {
                let exact = (volume_id.clone(), relative_path.to_owned());
                state
                    .by_volume_path
                    .get(&exact)
                    .map_or_else(Vec::new, |sizes| {
                        sizes
                            .iter()
                            .map(|&max_size| DiskEntryKey {
                                volume_id: volume_id.clone(),
                                relative_path: relative_path.to_owned(),
                                max_size,
                            })
                            .collect()
                    })
            } else {
                state.matching_keys_for_prefix(volume_id, relative_path)
            };
            let mut files = Vec::with_capacity(keys.len());
            for key in &keys {
                if let Some(rec) = state.remove_key(key) {
                    files.push(rec.file_rel);
                }
            }
            let count = files.len();
            if count > 0 {
                state.journal_ops_since_compact =
                    state.journal_ops_since_compact.saturating_add(count);
            }
            let compact = if state.journal_ops_since_compact >= JOURNAL_COMPACT_THRESHOLD {
                state.journal_ops_since_compact = 0;
                Some(state.snapshot_index())
            } else {
                None
            };
            (files, keys, compact)
        };

        let removed_count = removed_files.len();
        for file_rel in removed_files {
            let _ = fs::remove_file(self.cache_dir.join(&file_rel));
        }
        if let Some(snapshot) = should_compact {
            let _ = write_index_and_reset_journal(&self.cache_dir, &snapshot, &self.tmp_seq);
        } else {
            for key in removed_keys {
                let _ = append_journal_op(&self.cache_dir, &JournalOp::Remove { key });
            }
        }
        removed_count
    }

    pub fn prune_orphans_batch(
        &self,
        volumes: &VolumeRegistry,
        max_paths: usize,
    ) -> OrphanPruneReport {
        let batch_limit = max_paths.max(1);
        let (candidates, has_more) = {
            let Ok(mut state) = self.state.lock() else {
                return OrphanPruneReport::default();
            };
            if state.by_volume_path.is_empty() {
                state.orphan_cursor = None;
                return OrphanPruneReport::default();
            }
            let mut batch = Vec::with_capacity(batch_limit);
            if let Some(cursor) = state.orphan_cursor.clone() {
                for (vp, _) in state
                    .by_volume_path
                    .range((Bound::Excluded(cursor), Bound::Unbounded))
                {
                    if batch.len() >= batch_limit {
                        break;
                    }
                    batch.push((
                        vp.0.clone(),
                        vp.1.clone(),
                        state.mutation_seq,
                        state.next_tick,
                    ));
                }
            }
            if batch.is_empty() {
                for vp in state.by_volume_path.keys() {
                    if batch.len() >= batch_limit {
                        break;
                    }
                    batch.push((
                        vp.0.clone(),
                        vp.1.clone(),
                        state.mutation_seq,
                        state.next_tick,
                    ));
                }
            }
            let next_cursor = batch
                .last()
                .map(|(vol, path, _, _)| (vol.clone(), path.clone()));
            let has_more = next_cursor.as_ref().is_some_and(|last| {
                state
                    .by_volume_path
                    .range((Bound::Excluded(last.clone()), Bound::Unbounded))
                    .next()
                    .is_some()
            });
            state.orphan_cursor = if has_more { next_cursor } else { None };
            (batch, has_more)
        };

        let mut report = OrphanPruneReport {
            has_more,
            ..OrphanPruneReport::default()
        };
        let mut mounted_cache: HashMap<VolumeId, Option<StorageRoot>> = HashMap::new();
        for (volume_id, relative_path, observed_seq, observed_tick) in candidates {
            report.checked_paths = report.checked_paths.saturating_add(1);
            let root_opt = mounted_cache
                .entry(volume_id.clone())
                .or_insert_with(|| volumes.require_root(&volume_id).ok().cloned());
            let Some(root) = root_opt.as_ref() else {
                report.deferred_offline_volumes = report.deferred_offline_volumes.saturating_add(1);
                continue;
            };
            match root.probe_regular_file_presence(&relative_path) {
                SourcePresence::Present => {}
                SourcePresence::Inaccessible => {
                    report.deferred_inaccessible = report.deferred_inaccessible.saturating_add(1);
                }
                SourcePresence::DefinitelyMissing => {
                    let (removed_entries, freed_bytes) = self.remove_orphan_if_unmodified(
                        &volume_id,
                        &relative_path,
                        observed_seq,
                        observed_tick,
                    );
                    report.removed_entries = report.removed_entries.saturating_add(removed_entries);
                    report.freed_bytes = report.freed_bytes.saturating_add(freed_bytes);
                }
            }
        }
        report
    }

    fn remove_orphan_if_unmodified(
        &self,
        volume_id: &VolumeId,
        relative_path: &str,
        observed_seq: u64,
        observed_tick: u64,
    ) -> (u64, u64) {
        let (files, keys, freed, snapshot_opt) = {
            let Ok(mut state) = self.state.lock() else {
                return (0, 0);
            };
            let exact = (volume_id.clone(), relative_path.to_owned());
            if state
                .path_invalidations
                .get(&exact)
                .is_some_and(|&seq| seq > observed_seq)
            {
                return (0, 0);
            }
            let Some(sizes) = state.by_volume_path.get(&exact).cloned() else {
                return (0, 0);
            };
            let removable_sizes: Vec<u32> = sizes
                .into_iter()
                .filter(|&max_size| {
                    let key = DiskEntryKey {
                        volume_id: volume_id.clone(),
                        relative_path: relative_path.to_owned(),
                        max_size,
                    };
                    state
                        .entries
                        .get(&key)
                        .is_some_and(|rec| rec.last_used_tick <= observed_tick)
                })
                .collect();
            if removable_sizes.is_empty() {
                return (0, 0);
            }
            state.record_invalidation(volume_id, relative_path, true);
            let mut files = Vec::with_capacity(removable_sizes.len());
            let mut keys = Vec::with_capacity(removable_sizes.len());
            let mut freed = 0_u64;
            for max_size in removable_sizes {
                let key = DiskEntryKey {
                    volume_id: volume_id.clone(),
                    relative_path: relative_path.to_owned(),
                    max_size,
                };
                if let Some(rec) = state.remove_key(&key) {
                    freed = freed.saturating_add(rec.file_bytes);
                    files.push(rec.file_rel);
                    keys.push(key);
                }
            }
            let removed_u64 = u64::try_from(files.len()).unwrap_or(u64::MAX);
            state.orphan_removals = state.orphan_removals.saturating_add(removed_u64);
            state.journal_ops_since_compact =
                state.journal_ops_since_compact.saturating_add(files.len());
            let snapshot_opt = if state.journal_ops_since_compact >= JOURNAL_COMPACT_THRESHOLD {
                state.journal_ops_since_compact = 0;
                Some(state.snapshot_index())
            } else {
                None
            };
            (files, keys, freed, snapshot_opt)
        };
        let removed_count = u64::try_from(files.len()).unwrap_or(u64::MAX);
        for file_rel in files {
            let _ = fs::remove_file(self.cache_dir.join(&file_rel));
        }
        if let Some(snapshot) = snapshot_opt {
            let _ = write_index_and_reset_journal(&self.cache_dir, &snapshot, &self.tmp_seq);
        } else {
            for key in keys {
                let _ = append_journal_op(&self.cache_dir, &JournalOp::Remove { key });
            }
        }
        (removed_count, freed)
    }

    fn drop_missing_or_corrupt_entry(
        &self,
        key: &DiskEntryKey,
        expected_file_rel: &str,
        unlink_file: bool,
    ) {
        let removed = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            state.misses = state.misses.saturating_add(1);
            let matches = state
                .entries
                .get(key)
                .is_some_and(|rec| rec.file_rel == expected_file_rel);
            if matches { state.remove_key(key) } else { None }
        };
        if let Some(rec) = removed {
            if unlink_file {
                let _ = fs::remove_file(self.cache_dir.join(&rec.file_rel));
            }
            let _ = append_journal_op(&self.cache_dir, &JournalOp::Remove { key: key.clone() });
        }
    }
}

fn run_writer_loop(rx: &mpsc::Receiver<WriterMessage>, ctx: &WriterContext) {
    while let Ok(msg) = rx.recv() {
        match msg {
            WriterMessage::Write(job) => process_write_job(*job, ctx),
            WriterMessage::Flush(done) => {
                let _ = done.send(());
            }
            WriterMessage::Shutdown => break,
        }
    }
}

fn ensure_shard_directory(ctx: &WriterContext, shard: &str) -> bool {
    let need_shard_dir = ctx
        .state
        .lock()
        .is_ok_and(|state| !state.created_shards.contains(shard));
    if !need_shard_dir {
        return true;
    }
    if fs::create_dir_all(ctx.cache_dir.join(shard)).is_err() {
        return false;
    }
    if let Ok(mut state) = ctx.state.lock() {
        state.created_shards.insert(shard.to_owned());
    }
    true
}

fn finalize_committed_write(
    ctx: &WriterContext,
    key: DiskEntryKey,
    record: DiskEntryRecord,
    replaced: Option<String>,
    evicted: Vec<(DiskEntryKey, String)>,
    compact_snapshot: Option<crate::image::thumbnail_disk_store::PersistedIndexFile>,
) {
    if let Some(old_rel) = replaced {
        let _ = fs::remove_file(ctx.cache_dir.join(old_rel));
    }
    for (_, evicted_rel) in &evicted {
        let _ = fs::remove_file(ctx.cache_dir.join(evicted_rel));
    }
    if let Some(snapshot) = compact_snapshot {
        let _ = write_index_and_reset_journal(&ctx.cache_dir, &snapshot, &ctx.tmp_seq);
    } else {
        let _ = append_journal_op(&ctx.cache_dir, &JournalOp::Put { key, record });
        for (evicted_key, _) in evicted {
            let _ = append_journal_op(&ctx.cache_dir, &JournalOp::Remove { key: evicted_key });
        }
    }
}

fn process_write_job(job: WriteJob, ctx: &WriterContext) {
    let still_valid = ctx.state.lock().is_ok_and(|mut state| {
        let ok = state.settings.enabled
            && state.is_token_valid(
                &job.volume_id,
                &job.relative_path,
                job.guard.start_seq,
                job.guard.clear_epoch,
            );
        if !ok {
            state.dropped_stale_writes = state.dropped_stale_writes.saturating_add(1);
        }
        ok
    });
    if !still_valid {
        return;
    }

    let encoder = ctx.encoder.lock().ok().and_then(|g| g.clone());
    let Some((format, encoded_bytes)) =
        encode_thumbnail_payload(encoder.as_deref(), job.width, job.height, &job.rgba_bytes)
    else {
        return;
    };
    let file_bytes = u64::try_from(encoded_bytes.len()).unwrap_or(u64::MAX);
    let (shard, file_rel) =
        relative_cache_file_name(&job.volume_id, &job.relative_path, job.max_size, format);
    if !ensure_shard_directory(ctx, &shard) {
        return;
    }

    let seq = ctx.tmp_seq.fetch_add(1, Ordering::Relaxed);
    let tmp_path = ctx.cache_dir.join(format!("{file_rel}.{seq}.tmp"));
    let final_path = ctx.cache_dir.join(&file_rel);
    if write_file_bytes(&tmp_path, &encoded_bytes).is_err() {
        let _ = fs::remove_file(&tmp_path);
        return;
    }

    let commit_outcome = {
        let Ok(mut state) = ctx.state.lock() else {
            let _ = fs::remove_file(&tmp_path);
            return;
        };
        let valid_now = state.settings.enabled
            && file_bytes <= state.settings.max_bytes
            && state.is_token_valid(
                &job.volume_id,
                &job.relative_path,
                job.guard.start_seq,
                job.guard.clear_epoch,
            );
        if !valid_now || fs::rename(&tmp_path, &final_path).is_err() {
            if !valid_now {
                state.dropped_stale_writes = state.dropped_stale_writes.saturating_add(1);
            }
            drop(state);
            let _ = fs::remove_file(&tmp_path);
            return;
        }
        state.next_tick = state.next_tick.saturating_add(1);
        let tick = state.next_tick;
        let key = DiskEntryKey {
            volume_id: job.volume_id,
            relative_path: job.relative_path,
            max_size: job.max_size,
        };
        let record = DiskEntryRecord {
            file_rel,
            file_bytes,
            fingerprint: job.fingerprint,
            width: job.width,
            height: job.height,
            media_kind: job.media_kind,
            format,
            last_used_tick: tick,
        };
        let replaced = state.insert_record(key.clone(), record.clone());
        let evicted = state.evict_over_limit();
        state.journal_ops_since_compact = state
            .journal_ops_since_compact
            .saturating_add(1)
            .saturating_add(evicted.len());
        let compact_snapshot = if state.journal_ops_since_compact >= JOURNAL_COMPACT_THRESHOLD {
            state.journal_ops_since_compact = 0;
            Some(state.snapshot_index())
        } else {
            None
        };
        (key, record, replaced, evicted, compact_snapshot)
    };

    let (key, record, replaced, evicted, compact_snapshot) = commit_outcome;
    finalize_committed_write(ctx, key, record, replaced, evicted, compact_snapshot);
}
