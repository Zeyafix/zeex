use std::collections::{BTreeMap, HashMap};
use std::io::{Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contracts::{CoreEvent, SessionId, TabId, ZeexError};
use crate::fs::{AudioDetails, StorageRoot, ValidatedPath, VideoDetails, VolumeId};
use crate::image::avi_decode::decode_self_contained_avi;
use crate::image::avi_demux::{demux_avi_elementary, demux_avi_self_contained};
use crate::image::detect::{detect_supported_format, map_fs_error};
use crate::image::thumbnail_disk_codec::SourceFingerprint;
use crate::image::{ImageEngine, PreviewRequest};

pub const DEFAULT_THUMBNAIL_MAX_DIMENSION: u32 = 160;
pub const MIN_THUMBNAIL_DIMENSION: u32 = 32;
pub const MAX_THUMBNAIL_DIMENSION: u32 = 192;
pub const MAX_THUMBNAIL_RGBA_BYTES: usize =
    MAX_THUMBNAIL_DIMENSION as usize * MAX_THUMBNAIL_DIMENSION as usize * 4;
pub const DEFAULT_THUMBNAIL_CACHE_MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VideoFormat {
    Mp4,
    Mkv,
    Webm,
    Mov,
    Avi,
    ThreeGp,
    M4v,
}

impl VideoFormat {
    #[must_use]
    pub fn from_extension(ext: &str) -> Option<Self> {
        if ext.eq_ignore_ascii_case("mp4") {
            Some(Self::Mp4)
        } else if ext.eq_ignore_ascii_case("mkv") {
            Some(Self::Mkv)
        } else if ext.eq_ignore_ascii_case("webm") {
            Some(Self::Webm)
        } else if ext.eq_ignore_ascii_case("mov") {
            Some(Self::Mov)
        } else if ext.eq_ignore_ascii_case("avi") {
            Some(Self::Avi)
        } else if ext.eq_ignore_ascii_case("3gp") {
            Some(Self::ThreeGp)
        } else if ext.eq_ignore_ascii_case("m4v") {
            Some(Self::M4v)
        } else {
            None
        }
    }

    #[must_use]
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        Self::from_extension(ext)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoElementaryCodec {
    Mpeg4,
    Avc,
    Hevc,
    H263,
    Vp8,
    Vp9,
}

impl VideoElementaryCodec {
    #[must_use]
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Mpeg4 => "video/mp4v-es",
            Self::Avc => "video/avc",
            Self::Hevc => "video/hevc",
            Self::H263 => "video/3gpp",
            Self::Vp8 => "video/x-vnd.on2.vp8",
            Self::Vp9 => "video/x-vnd.on2.vp9",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElementaryVideoFrame {
    pub codec: VideoElementaryCodec,
    pub width: u32,
    pub height: u32,
    pub codec_config: Vec<u8>,
    pub frame_bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedVideoThumbnail {
    pub width: u32,
    pub height: u32,
    pub rgba_bytes: Vec<u8>,
}

pub trait VideoThumbnailProvider: Send + Sync + std::fmt::Debug {
    fn extract_thumbnail(
        &self,
        resolved_path: &Path,
        max_dimension: u32,
    ) -> Option<DecodedVideoThumbnail>;

    fn decode_video_frame(
        &self,
        _frame: &ElementaryVideoFrame,
        _max_dimension: u32,
    ) -> Option<DecodedVideoThumbnail> {
        None
    }

    fn extract_metadata(&self, _resolved_path: &Path) -> Option<VideoDetails> {
        None
    }

    fn extract_audio_metadata(&self, _resolved_path: &Path) -> Option<AudioDetails> {
        None
    }
}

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
    pub fn set_video_thumbnail_provider(
        &self,
        provider: Option<Arc<dyn VideoThumbnailProvider>>,
    ) -> Result<(), ZeexError> {
        let mut guard = self.lock_state()?;
        guard.video_provider = provider;
        Ok(())
    }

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
        let clamped_size = max_size.clamp(MIN_THUMBNAIL_DIMENSION, MAX_THUMBNAIL_DIMENSION);
        let generation = self.path_generation(volume_id, canonical_relative)?;
        let revision = super::compute_file_revision(&file_meta, generation);
        let fingerprint = SourceFingerprint::from_cap_metadata(&file_meta);
        let cache_key = ThumbnailCacheKey::for_volume(
            volume_id.clone(),
            canonical_relative,
            clamped_size,
            revision,
        );

        let disk_cache = {
            let mut guard = self.lock_state()?;
            if let Some(cached) = guard.thumbnails.get(&cache_key) {
                return Ok((cached, true));
            }
            guard.thumbnail_disk_cache.clone()
        };

        if let Some(ref disk) = disk_cache
            && let Some(from_disk) = disk.get(
                volume_id,
                canonical_relative,
                clamped_size,
                fingerprint,
                revision,
            )
        {
            self.store_thumbnail_if_current(
                volume_id,
                canonical_relative,
                generation,
                cache_key,
                &from_disk,
            )?;
            return Ok((from_disk, true));
        }

        let decode_guard = disk_cache.as_ref().and_then(|disk| disk.begin_decode());

        let thumbnail =
            if let Some(video_format) = VideoFormat::from_path(Path::new(canonical_relative)) {
                self.decode_video_thumbnail_uncached(
                    &mut file,
                    video_format,
                    &validated,
                    canonical_relative,
                    file_meta.len(),
                    clamped_size,
                    revision,
                )?
            } else {
                self.decode_image_thumbnail_uncached(
                    &mut file,
                    canonical_relative,
                    clamped_size,
                    revision,
                )?
            };

        let disk_still_valid = match (&disk_cache, &decode_guard) {
            (Some(disk), Some(guard)) => {
                disk.is_decode_still_valid(guard, volume_id, canonical_relative)
            }
            _ => true,
        };
        if disk_still_valid {
            self.store_thumbnail_if_current(
                volume_id,
                canonical_relative,
                generation,
                cache_key,
                &thumbnail,
            )?;
            if let (Some(disk), Some(guard)) = (disk_cache, decode_guard) {
                disk.enqueue_write(
                    volume_id.clone(),
                    canonical_relative.to_owned(),
                    clamped_size,
                    fingerprint,
                    &thumbnail,
                    guard,
                );
            }
        }

        Ok((thumbnail, false))
    }

    fn decode_image_thumbnail_uncached(
        &self,
        file: &mut cap_std::fs::File,
        canonical_relative: &str,
        clamped_size: u32,
        revision: u64,
    ) -> Result<EntryThumbnail, ZeexError> {
        let format = detect_supported_format(file, canonical_relative)?;
        let _ = file
            .seek(SeekFrom::Start(0))
            .map_err(|error| map_fs_error(canonical_relative, &error))?;

        let preview = self.decode_preview_uncached(
            file,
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
        Ok(EntryThumbnail {
            relative_path: canonical_relative.to_owned(),
            media_kind: ThumbnailMediaKind::Image,
            width: preview.width,
            height: preview.height,
            revision,
            rgba_bytes: preview.rgba_bytes,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn decode_video_thumbnail_uncached(
        &self,
        file: &mut cap_std::fs::File,
        video_format: VideoFormat,
        validated: &ValidatedPath,
        canonical_relative: &str,
        file_len: u64,
        clamped_size: u32,
        revision: u64,
    ) -> Result<EntryThumbnail, ZeexError> {
        if file_len == 0 {
            return Err(ZeexError::InvalidImageData {
                path: canonical_relative.to_owned(),
                reason: String::from("video file is empty"),
            });
        }
        if video_format == VideoFormat::Avi
            && let Some(demuxed) = demux_avi_self_contained(file, file_len)
            && let Some(decoded) = decode_self_contained_avi(
                &demuxed,
                canonical_relative,
                clamped_size,
                self.config.max_jpeg_preview_decode_bytes,
            )
        {
            validate_video_thumbnail(canonical_relative, &decoded, clamped_size)?;
            return Ok(EntryThumbnail {
                relative_path: canonical_relative.to_owned(),
                media_kind: ThumbnailMediaKind::Video,
                width: decoded.width,
                height: decoded.height,
                revision,
                rgba_bytes: decoded.rgba_bytes,
            });
        }
        let provider = {
            let guard = self.lock_state()?;
            guard.video_provider.clone()
        };
        let Some(provider) = provider else {
            return Err(ZeexError::UnsupportedImageFormat {
                path: canonical_relative.to_owned(),
                reason: String::from("video thumbnail extractor is not available on this host"),
            });
        };
        let decoded = provider
            .extract_thumbnail(validated.resolved_path(), clamped_size)
            .or_else(|| {
                if video_format != VideoFormat::Avi {
                    return None;
                }
                let candidates = demux_avi_elementary(file, file_len)?;
                candidates
                    .iter()
                    .find_map(|frame| provider.decode_video_frame(frame, clamped_size))
            });
        let Some(decoded) = decoded else {
            return Err(ZeexError::InvalidImageData {
                path: canonical_relative.to_owned(),
                reason: String::from("failed to extract video thumbnail frame"),
            });
        };
        validate_video_thumbnail(canonical_relative, &decoded, clamped_size)?;
        Ok(EntryThumbnail {
            relative_path: canonical_relative.to_owned(),
            media_kind: ThumbnailMediaKind::Video,
            width: decoded.width,
            height: decoded.height,
            revision,
            rgba_bytes: decoded.rgba_bytes,
        })
    }

    fn store_thumbnail_if_current(
        &self,
        volume_id: &VolumeId,
        canonical_relative: &str,
        generation: u64,
        cache_key: ThumbnailCacheKey,
        thumbnail: &EntryThumbnail,
    ) -> Result<(), ZeexError> {
        let mut guard = self.lock_state()?;
        let current_generation = guard
            .generations
            .get(&(volume_id.clone(), canonical_relative.to_owned()))
            .copied()
            .unwrap_or(0);
        if current_generation == generation {
            let _ = guard.thumbnails.insert(cache_key, thumbnail.clone());
        }
        Ok(())
    }
}

fn validate_video_thumbnail(
    canonical_relative: &str,
    decoded: &DecodedVideoThumbnail,
    clamped_size: u32,
) -> Result<(), ZeexError> {
    if decoded.width == 0
        || decoded.height == 0
        || decoded.width > clamped_size
        || decoded.height > clamped_size
    {
        return Err(ZeexError::InvalidImageData {
            path: canonical_relative.to_owned(),
            reason: String::from("video thumbnail dimensions are out of bounds"),
        });
    }
    let expected = usize::try_from(decoded.width)
        .ok()
        .and_then(|w| {
            usize::try_from(decoded.height)
                .ok()
                .and_then(|h| w.checked_mul(h))
        })
        .and_then(|px| px.checked_mul(4));
    let Some(expected_len) = expected else {
        return Err(ZeexError::ResourceLimitExceeded {
            resource: String::from("entry_thumbnail"),
            limit_bytes: MAX_THUMBNAIL_RGBA_BYTES as u64,
            reason: String::from("video thumbnail byte size overflow"),
        });
    };
    if expected_len > MAX_THUMBNAIL_RGBA_BYTES
        || decoded.rgba_bytes.len() > MAX_THUMBNAIL_RGBA_BYTES
    {
        return Err(ZeexError::ResourceLimitExceeded {
            resource: String::from("entry_thumbnail"),
            limit_bytes: MAX_THUMBNAIL_RGBA_BYTES as u64,
            reason: String::from("decoded video thumbnail exceeds RGBA byte budget"),
        });
    }
    if decoded.rgba_bytes.len() != expected_len {
        return Err(ZeexError::InvalidImageData {
            path: canonical_relative.to_owned(),
            reason: String::from("video thumbnail RGBA buffer length mismatch"),
        });
    }
    Ok(())
}
