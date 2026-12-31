use std::sync::Mutex;

use zeex_core::{
    DEFAULT_PREVIEW_CACHE_MAX_BYTES, ImagePreview, ImagePreviewCache, PreviewCacheKey,
    PreviewRequest, VolumeId,
};

pub(super) struct ClientImagePreviewCache {
    inner: Mutex<ImagePreviewCache>,
}

impl ClientImagePreviewCache {
    pub(super) fn new(max_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(ImagePreviewCache::new(max_bytes)),
        }
    }

    pub(super) fn with_default_budget() -> Self {
        Self::new(DEFAULT_PREVIEW_CACHE_MAX_BYTES)
    }

    pub(super) fn max_bytes(&self) -> usize {
        self.inner
            .lock()
            .map_or(DEFAULT_PREVIEW_CACHE_MAX_BYTES, |cache| cache.max_bytes())
    }

    pub(super) fn contains(
        &self,
        volume_id: &VolumeId,
        relative_path: &str,
        request: PreviewRequest,
        revision: u64,
    ) -> bool {
        let clamped = request.clamped();
        let key = PreviewCacheKey::for_volume(
            volume_id.clone(),
            relative_path,
            clamped.max_width,
            clamped.max_height,
            revision,
        );
        self.inner
            .lock()
            .is_ok_and(|cache| cache.contains_key(&key))
    }

    pub(super) fn get(
        &self,
        volume_id: &VolumeId,
        relative_path: &str,
        request: PreviewRequest,
        revision: u64,
    ) -> Option<ImagePreview> {
        let clamped = request.clamped();
        let key = PreviewCacheKey::for_volume(
            volume_id.clone(),
            relative_path,
            clamped.max_width,
            clamped.max_height,
            revision,
        );
        self.inner.lock().ok()?.get(&key)
    }

    pub(super) fn insert(
        &self,
        volume_id: &VolumeId,
        relative_path: &str,
        request: PreviewRequest,
        preview: ImagePreview,
    ) -> bool {
        let clamped = request.clamped();
        let key = PreviewCacheKey::for_volume(
            volume_id.clone(),
            relative_path,
            clamped.max_width,
            clamped.max_height,
            preview.revision,
        );
        self.inner
            .lock()
            .is_ok_and(|mut cache| cache.insert(key, preview))
    }

    pub(super) fn invalidate_path(&self, volume_id: &VolumeId, relative_path: &str) {
        if let Ok(mut cache) = self.inner.lock() {
            let _ = cache.invalidate_path_or_prefix_in_volume(volume_id, relative_path);
        }
    }

    pub(super) fn invalidate_paths(&self, volume_id: &VolumeId, paths: &[String]) {
        if let Ok(mut cache) = self.inner.lock() {
            for path in paths {
                let _ = cache.invalidate_path_or_prefix_in_volume(volume_id, path);
            }
        }
    }

    pub(super) fn clear(&self) {
        if let Ok(mut cache) = self.inner.lock() {
            cache.clear();
        }
    }
}
