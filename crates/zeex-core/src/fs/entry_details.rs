use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use cap_std::fs::Dir;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contracts::{CoreEvent, SessionId, StorageEntryKind, TabId, ZeexError};
#[cfg(any(target_os = "android", target_os = "linux", windows))]
use crate::fs::confined::is_symlink_or_reparse_point;
#[cfg(not(any(target_os = "android", target_os = "linux")))]
use crate::fs::metadata::visible_name;
use crate::fs::{StorageRoot, VolumeId};
use crate::image::audio_meta::inspect_audio_metadata_header_only;
use crate::image::video_meta::inspect_video_metadata_header_only;
use crate::image::{
    AudioFormat, ImageEngineConfig, ImageFormat, VideoFormat, VideoThumbnailProvider,
    inspect_image_dimensions_header_only,
};

pub const MAX_INSPECT_ENTRIES_BATCH: usize = 64;
pub const DEFAULT_IMAGE_DIMENSIONS_CACHE_CAPACITY: usize = 4_096;
#[cfg(any(target_os = "android", target_os = "linux"))]
const RAW_DIR_BUFFER_BYTES: usize = 16 * 1024;
#[cfg(any(target_os = "android", target_os = "linux"))]
const MAX_RAW_DIR_BUFFER_BYTES: usize = 256 * 1024;
const CANCEL_CHECK_INTERVAL_MASK: u64 = 63;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageDimensions {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryChildCounts {
    pub folder_count: u64,
    pub file_count: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct VideoDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<ImageDimensions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AudioDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate_kbps: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryEntryDetails {
    pub relative_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_dimensions: Option<ImageDimensions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_details: Option<VideoDetails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_details: Option<AudioDetails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_counts: Option<DirectoryChildCounts>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct EntryFingerprint {
    pub(crate) size_bytes: u64,
    pub(crate) modified_unix_secs: Option<u64>,
    pub(crate) modified_subsec_nanos: Option<u32>,
}

impl EntryFingerprint {
    pub(crate) fn from_cap_metadata(meta: &cap_std::fs::Metadata) -> Self {
        let (modified_unix_secs, modified_subsec_nanos) = modified_parts(meta);
        Self {
            size_bytes: meta.len(),
            modified_unix_secs,
            modified_subsec_nanos,
        }
    }

    pub(crate) fn from_cap_dir_metadata(meta: &cap_std::fs::Metadata) -> Self {
        let (modified_unix_secs, modified_subsec_nanos) = modified_parts(meta);
        Self {
            size_bytes: 0,
            modified_unix_secs,
            modified_subsec_nanos,
        }
    }
}

fn modified_parts(meta: &cap_std::fs::Metadata) -> (Option<u64>, Option<u32>) {
    meta.modified()
        .ok()
        .and_then(|time| time.into_std().duration_since(UNIX_EPOCH).ok())
        .map_or((None, None), |d| {
            (Some(d.as_secs()), Some(d.subsec_nanos()))
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CachedDetailsKind {
    ImageDimensions(Option<ImageDimensions>),
    VideoDetails(Option<VideoDetails>),
    AudioDetails(Option<AudioDetails>),
    FolderCounts(DirectoryChildCounts),
}

#[derive(Debug, Clone)]
struct CachedDetailsEntry {
    fingerprint: EntryFingerprint,
    kind: CachedDetailsKind,
    last_used_tick: u64,
}

#[derive(Debug)]
pub struct ImageDimensionsCache {
    max_entries: usize,
    next_tick: u64,
    entries: HashMap<(VolumeId, String), CachedDetailsEntry>,
    usage_by_tick: BTreeMap<u64, (VolumeId, String)>,
}

pub type EntryDetailsCache = ImageDimensionsCache;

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
    ) -> HashMap<String, (EntryFingerprint, CachedDetailsKind)> {
        let mut out = HashMap::new();
        for path in paths {
            if let Some(entry) = self.entries.get(&(volume_id.clone(), path.clone())) {
                out.insert(path.clone(), (entry.fingerprint, entry.kind));
            }
        }
        out
    }

    pub(crate) fn touch_or_insert(
        &mut self,
        volume_id: &VolumeId,
        relative_path: String,
        fingerprint: EntryFingerprint,
        kind: CachedDetailsKind,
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
            CachedDetailsEntry {
                fingerprint,
                kind,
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
        let mut ancestors = Vec::new();
        let mut current = relative_path;
        while let Some((parent, _)) = current.rsplit_once('/') {
            if !parent.is_empty() {
                ancestors.push(parent);
            }
            current = parent;
        }
        let keys: Vec<(VolumeId, String)> = self
            .entries
            .keys()
            .filter(|(vol, path)| {
                vol == volume_id
                    && (path.as_str() == relative_path
                        || path.starts_with(&prefix)
                        || ancestors.contains(&path.as_str()))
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
    video_provider: Option<Arc<dyn VideoThumbnailProvider>>,
    paths: Vec<String>,
    cached: HashMap<String, (EntryFingerprint, CachedDetailsKind)>,
}

#[derive(Debug)]
pub struct EntryInspectionResult {
    pub(crate) session_id: SessionId,
    pub(crate) tab_id: TabId,
    pub(crate) volume_id: VolumeId,
    pub(crate) entries: Vec<DirectoryEntryDetails>,
    pub(crate) updates: Vec<(String, EntryFingerprint, CachedDetailsKind)>,
}

impl EntryInspectionJob {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        session_id: SessionId,
        tab_id: TabId,
        volume_id: VolumeId,
        root: StorageRoot,
        image_config: ImageEngineConfig,
        video_provider: Option<Arc<dyn VideoThumbnailProvider>>,
        paths: Vec<String>,
        cached: HashMap<String, (EntryFingerprint, CachedDetailsKind)>,
    ) -> Self {
        Self {
            session_id,
            tab_id,
            volume_id,
            root,
            image_config,
            video_provider,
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
            video_provider,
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
            let (image_dimensions, video_details, audio_details, folder_counts) = probe_one_entry(
                &root,
                image_config,
                video_provider.as_deref(),
                &cached,
                &relative_path,
                &cancelled,
                &mut updates,
            )?;
            entries.push(DirectoryEntryDetails {
                relative_path,
                image_dimensions,
                video_details,
                audio_details,
                folder_counts,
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

type ProbedEntry = (
    Option<ImageDimensions>,
    Option<VideoDetails>,
    Option<AudioDetails>,
    Option<DirectoryChildCounts>,
);

fn probe_one_entry(
    root: &StorageRoot,
    image_config: ImageEngineConfig,
    video_provider: Option<&dyn VideoThumbnailProvider>,
    cached: &HashMap<String, (EntryFingerprint, CachedDetailsKind)>,
    relative_path: &str,
    cancelled: &impl Fn() -> bool,
    updates: &mut Vec<(String, EntryFingerprint, CachedDetailsKind)>,
) -> Result<ProbedEntry, ZeexError> {
    let Ok(entry_meta) = root.entry_metadata(relative_path) else {
        return Ok((None, None, None, None));
    };
    match entry_meta.kind {
        StorageEntryKind::Directory => {
            let counts = probe_directory_counts(root, cached, relative_path, cancelled, updates)?;
            Ok((None, None, None, counts))
        }
        StorageEntryKind::File => {
            if ImageFormat::from_path(Path::new(relative_path)).is_some() {
                let dims = probe_image_file(root, image_config, cached, relative_path, updates);
                Ok((dims, None, None, None))
            } else if let Some(format) = VideoFormat::from_path(Path::new(relative_path)) {
                let video =
                    probe_video_file(root, format, video_provider, cached, relative_path, updates);
                Ok((None, video, None, None))
            } else if let Some(format) = AudioFormat::from_path(Path::new(relative_path)) {
                let audio =
                    probe_audio_file(root, format, video_provider, cached, relative_path, updates);
                Ok((None, None, audio, None))
            } else {
                Ok((None, None, None, None))
            }
        }
        StorageEntryKind::Symlink => Ok((None, None, None, None)),
    }
}

fn probe_audio_file(
    root: &StorageRoot,
    format: AudioFormat,
    video_provider: Option<&dyn VideoThumbnailProvider>,
    cached: &HashMap<String, (EntryFingerprint, CachedDetailsKind)>,
    relative_path: &str,
    updates: &mut Vec<(String, EntryFingerprint, CachedDetailsKind)>,
) -> Option<AudioDetails> {
    let Ok((mut file, file_meta)) = root.open_regular_file_with_metadata(relative_path) else {
        return None;
    };
    let fingerprint = EntryFingerprint::from_cap_metadata(&file_meta);
    if let Some((cached_fp, CachedDetailsKind::AudioDetails(cached_audio))) =
        cached.get(relative_path)
        && *cached_fp == fingerprint
    {
        updates.push((
            relative_path.to_owned(),
            fingerprint,
            CachedDetailsKind::AudioDetails(*cached_audio),
        ));
        return *cached_audio;
    }
    let header = if file_meta.len() > 0 {
        inspect_audio_metadata_header_only(&mut file, format)
    } else {
        None
    };
    drop(file);
    let fallback = if header.and_then(|a| a.bitrate_kbps).is_none()
        && file_meta.len() > 0
        && let Some(provider) = video_provider
        && let Ok(validated) = root.resolve_non_root(relative_path)
    {
        provider.extract_audio_metadata(validated.resolved_path())
    } else {
        None
    };
    let bitrate_kbps = header
        .and_then(|a| a.bitrate_kbps)
        .or_else(|| fallback.and_then(|a| a.bitrate_kbps))
        .filter(|&kbps| kbps > 0);
    let merged = bitrate_kbps.map(|kbps| AudioDetails {
        bitrate_kbps: Some(kbps),
    });
    updates.push((
        relative_path.to_owned(),
        fingerprint,
        CachedDetailsKind::AudioDetails(merged),
    ));
    merged
}

fn probe_video_file(
    root: &StorageRoot,
    format: VideoFormat,
    video_provider: Option<&dyn VideoThumbnailProvider>,
    cached: &HashMap<String, (EntryFingerprint, CachedDetailsKind)>,
    relative_path: &str,
    updates: &mut Vec<(String, EntryFingerprint, CachedDetailsKind)>,
) -> Option<VideoDetails> {
    let Ok((mut file, file_meta)) = root.open_regular_file_with_metadata(relative_path) else {
        return None;
    };
    let fingerprint = EntryFingerprint::from_cap_metadata(&file_meta);
    if let Some((cached_fp, CachedDetailsKind::VideoDetails(cached_video))) =
        cached.get(relative_path)
        && *cached_fp == fingerprint
    {
        updates.push((
            relative_path.to_owned(),
            fingerprint,
            CachedDetailsKind::VideoDetails(*cached_video),
        ));
        return *cached_video;
    }
    let header = if file_meta.len() > 0 {
        inspect_video_metadata_header_only(&mut file, format)
    } else {
        None
    };
    drop(file);
    let needs_fallback = header.as_ref().is_none_or(|v| {
        sanitize_video_dimensions(v.dimensions).is_none()
            || sanitize_video_duration(v.duration_ms).is_none()
    });
    let fallback = if needs_fallback
        && file_meta.len() > 0
        && let Some(provider) = video_provider
        && let Ok(validated) = root.resolve_non_root(relative_path)
    {
        provider.extract_metadata(validated.resolved_path())
    } else {
        None
    };
    let merged = merge_video_details(header, fallback);
    updates.push((
        relative_path.to_owned(),
        fingerprint,
        CachedDetailsKind::VideoDetails(merged),
    ));
    merged
}

fn sanitize_video_dimensions(dims: Option<ImageDimensions>) -> Option<ImageDimensions> {
    dims.filter(|d| d.width > 0 && d.height > 0)
}

fn sanitize_video_duration(duration_ms: Option<u64>) -> Option<u64> {
    duration_ms.filter(|&ms| ms > 0)
}

fn merge_video_details(
    primary: Option<VideoDetails>,
    fallback: Option<VideoDetails>,
) -> Option<VideoDetails> {
    let dimensions = sanitize_video_dimensions(primary.and_then(|v| v.dimensions))
        .or_else(|| sanitize_video_dimensions(fallback.and_then(|v| v.dimensions)));
    let duration_ms = sanitize_video_duration(primary.and_then(|v| v.duration_ms))
        .or_else(|| sanitize_video_duration(fallback.and_then(|v| v.duration_ms)));
    (dimensions.is_some() || duration_ms.is_some()).then_some(VideoDetails {
        dimensions,
        duration_ms,
    })
}

fn probe_image_file(
    root: &StorageRoot,
    image_config: ImageEngineConfig,
    cached: &HashMap<String, (EntryFingerprint, CachedDetailsKind)>,
    relative_path: &str,
    updates: &mut Vec<(String, EntryFingerprint, CachedDetailsKind)>,
) -> Option<ImageDimensions> {
    ImageFormat::from_path(Path::new(relative_path))?;
    let Ok((mut file, file_meta)) = root.open_regular_file_with_metadata(relative_path) else {
        return None;
    };
    let fingerprint = EntryFingerprint::from_cap_metadata(&file_meta);
    if let Some((cached_fp, CachedDetailsKind::ImageDimensions(cached_dims))) =
        cached.get(relative_path)
        && *cached_fp == fingerprint
    {
        updates.push((
            relative_path.to_owned(),
            fingerprint,
            CachedDetailsKind::ImageDimensions(*cached_dims),
        ));
        return *cached_dims;
    }
    let dims = inspect_image_dimensions_header_only(image_config, &mut file, relative_path)
        .map(|(width, height)| ImageDimensions { width, height });
    updates.push((
        relative_path.to_owned(),
        fingerprint,
        CachedDetailsKind::ImageDimensions(dims),
    ));
    dims
}

fn probe_directory_counts(
    root: &StorageRoot,
    cached: &HashMap<String, (EntryFingerprint, CachedDetailsKind)>,
    relative_path: &str,
    cancelled: &impl Fn() -> bool,
    updates: &mut Vec<(String, EntryFingerprint, CachedDetailsKind)>,
) -> Result<Option<DirectoryChildCounts>, ZeexError> {
    let Ok(dir) = root.open_confined_dir_for_relative(relative_path, "expected a directory") else {
        return Ok(None);
    };
    let Ok(dir_meta) = dir.dir_metadata() else {
        return Ok(None);
    };
    let fingerprint = EntryFingerprint::from_cap_dir_metadata(&dir_meta);
    if let Some((cached_fp, CachedDetailsKind::FolderCounts(cached_counts))) =
        cached.get(relative_path)
        && *cached_fp == fingerprint
    {
        updates.push((
            relative_path.to_owned(),
            fingerprint,
            CachedDetailsKind::FolderCounts(*cached_counts),
        ));
        return Ok(Some(*cached_counts));
    }
    let Some(counts) = count_direct_children(&dir, relative_path, cancelled)? else {
        return Ok(None);
    };
    updates.push((
        relative_path.to_owned(),
        fingerprint,
        CachedDetailsKind::FolderCounts(counts),
    ));
    Ok(Some(counts))
}

#[cfg(any(target_os = "android", target_os = "linux"))]
fn count_direct_children(
    dir: &Dir,
    relative_path: &str,
    cancelled: &impl Fn() -> bool,
) -> Result<Option<DirectoryChildCounts>, ZeexError> {
    use rustix::fs::{FileType, Mode, OFlags, RawDir, openat};
    use rustix::io::Errno;

    let Ok(scan_fd) = openat(
        dir,
        c".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return Ok(None);
    };

    let mut folder_count: u64 = 0;
    let mut file_count: u64 = 0;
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
                    Err(_) => return Ok(None),
                };
                let bytes = entry.file_name().to_bytes();
                if bytes == b"." || bytes == b".." {
                    continue;
                }
                if (folder_count.saturating_add(file_count) & CANCEL_CHECK_INTERVAL_MASK) == 0
                    && cancelled()
                {
                    return Err(ZeexError::StaleDirectory {
                        path: relative_path.to_owned(),
                    });
                }
                let Ok(name) = std::str::from_utf8(bytes) else {
                    return Ok(None);
                };
                let is_dir = match entry.file_type() {
                    FileType::Directory => true,
                    FileType::Unknown => match dir.symlink_metadata(name) {
                        Ok(metadata) => {
                            !is_symlink_or_reparse_point(&metadata) && metadata.is_dir()
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(_) => return Ok(None),
                    },
                    _ => false,
                };
                if is_dir {
                    folder_count = folder_count.saturating_add(1);
                } else {
                    file_count = file_count.saturating_add(1);
                }
            }
        }
        if !grow_buffer {
            return Ok(Some(DirectoryChildCounts {
                folder_count,
                file_count,
            }));
        }
        let next_capacity = buffer.capacity().saturating_mul(2);
        if next_capacity > MAX_RAW_DIR_BUFFER_BYTES {
            return Ok(None);
        }
        buffer.reserve_exact(next_capacity.saturating_sub(buffer.capacity()));
    }
}

#[cfg(not(any(target_os = "android", target_os = "linux")))]
fn count_direct_children(
    dir: &Dir,
    relative_path: &str,
    cancelled: &impl Fn() -> bool,
) -> Result<Option<DirectoryChildCounts>, ZeexError> {
    let Ok(entries) = dir.entries() else {
        return Ok(None);
    };
    let mut folder_count: u64 = 0;
    let mut file_count: u64 = 0;
    for item in entries {
        if (folder_count.saturating_add(file_count) & CANCEL_CHECK_INTERVAL_MASK) == 0
            && cancelled()
        {
            return Err(ZeexError::StaleDirectory {
                path: relative_path.to_owned(),
            });
        }
        let Ok(entry) = item else {
            return Ok(None);
        };
        let Ok(Some(name)) = visible_name(entry.file_name(), relative_path) else {
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let is_dir = if file_type.is_dir() {
            #[cfg(windows)]
            {
                let Ok(meta) = dir.symlink_metadata(&name) else {
                    continue;
                };
                !is_symlink_or_reparse_point(&meta)
            }
            #[cfg(not(windows))]
            {
                true
            }
        } else {
            false
        };
        if is_dir {
            folder_count = folder_count.saturating_add(1);
        } else {
            file_count = file_count.saturating_add(1);
        }
    }
    Ok(Some(DirectoryChildCounts {
        folder_count,
        file_count,
    }))
}

impl EntryInspectionResult {
    pub(crate) fn into_event(self, cache: &mut ImageDimensionsCache) -> CoreEvent {
        for (path, fingerprint, kind) in self.updates {
            cache.touch_or_insert(&self.volume_id, path, fingerprint, kind);
        }
        CoreEvent::DirectoryEntriesInspected {
            session_id: self.session_id,
            tab_id: self.tab_id,
            entries: self.entries,
        }
    }
}
