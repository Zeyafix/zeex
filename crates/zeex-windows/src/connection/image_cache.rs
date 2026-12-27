use std::sync::Mutex;

#[cfg(test)]
use zeex_core::PreviewCacheStats;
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

    #[cfg(test)]
    pub(super) fn stats(&self) -> PreviewCacheStats {
        self.inner
            .lock()
            .map_or_else(|_| PreviewCacheStats::default(), |cache| cache.stats())
    }
}

#[cfg(test)]
mod tests {
    use zeex_core::{ImageFormat, ImagePreview, PreviewRequest, VolumeId};

    use super::ClientImagePreviewCache;

    fn sample_preview(bytes: usize, revision: u64) -> ImagePreview {
        ImagePreview {
            width: 16,
            height: 16,
            rgba_bytes: vec![255; bytes],
            source_width: 16,
            source_height: 16,
            format: ImageFormat::Png,
            revision,
        }
    }

    #[test]
    fn client_preview_cache_enforces_budget_revision_and_invalidation() {
        let cache = ClientImagePreviewCache::new(1024);
        let vol = VolumeId::primary();
        let req = PreviewRequest::new(640, 480);

        assert!(cache.insert(&vol, "Photos/a.jpg", req, sample_preview(400, 1)));
        assert!(cache.insert(&vol, "Photos/b.jpg", req, sample_preview(400, 1)));
        assert_eq!(cache.stats().entries, 2);
        assert_eq!(cache.stats().used_bytes, 800);

        assert!(cache.get(&vol, "Photos/a.jpg", req, 1).is_some());
        assert!(cache.get(&vol, "Photos/a.jpg", req, 2).is_none());

        assert!(cache.insert(&vol, "Photos/c.jpg", req, sample_preview(400, 1)));
        assert!(cache.stats().used_bytes <= 1024);
        assert!(cache.contains(&vol, "Photos/a.jpg", req, 1));
        assert!(!cache.contains(&vol, "Photos/b.jpg", req, 1));

        cache.invalidate_path(&vol, "Photos/a.jpg");
        assert!(!cache.contains(&vol, "Photos/a.jpg", req, 1));

        cache.clear();
        assert_eq!(cache.stats().entries, 0);
        assert_eq!(cache.stats().used_bytes, 0);
    }
}
