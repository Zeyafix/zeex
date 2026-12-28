use zeex_ui::{FolderWindow, is_inspectable_entry_name};

use super::{App, Input, invalidate};

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CachedRowDetails {
    pub(super) image_dimensions: Option<(u32, u32)>,
    pub(super) video_dimensions: Option<(u32, u32)>,
    pub(super) video_duration_ms: Option<u64>,
    pub(super) audio_bitrate_kbps: Option<u32>,
    pub(super) folder_counts: Option<(u64, u64)>,
}

impl App {
    pub(super) fn schedule_visible_inspection(&mut self) {
        const MAX_INSPECT_BATCH: usize = 32;
        const LOOKAHEAD_ROWS: u32 = 8;
        let (Some(folder), Some(connection)) = (&self.folder, &self.connection) else {
            return;
        };
        if folder.total == 0 {
            return;
        }
        let visible = self.layout_config().metrics().visible_rows.max(1);
        let end = self
            .first_visible
            .saturating_add(visible)
            .saturating_add(LOOKAHEAD_ROWS)
            .min(folder.total);
        let mut paths = Vec::new();
        for index in self.first_visible..end {
            let Some(row) = folder.row_at(index) else {
                continue;
            };
            let needs_inspect = if row.folder {
                row.folder_count.is_none()
            } else {
                row.image_width.is_none()
                    && row.video_width.is_none()
                    && row.video_duration_ms.is_none()
                    && row.audio_bitrate_kbps.is_none()
                    && is_inspectable_entry_name(&row.name)
            };
            if !needs_inspect {
                continue;
            }
            if self.inspected_cache.contains_key(&row.path)
                || self.in_flight_inspect.contains(&row.path)
            {
                continue;
            }
            paths.push(row.path.clone());
            if paths.len() >= MAX_INSPECT_BATCH {
                break;
            }
        }
        if paths.is_empty() {
            return;
        }
        for path in &paths {
            self.in_flight_inspect.insert(path.clone());
        }
        self.inspect_generation = self.inspect_generation.saturating_add(1);
        let request = Input::InspectEntries {
            generation: self.inspect_generation,
            revision: folder.revision.clone(),
            paths: paths.clone(),
        };
        if connection.input.try_send(request).is_err() {
            for path in &paths {
                self.in_flight_inspect.remove(path);
            }
        }
    }

    pub(super) fn apply_entry_details(
        &mut self,
        _generation: u64,
        revision: &str,
        entries: &[zeex_core::DirectoryEntryDetails],
    ) {
        const MAX_CACHED_DETAILS: usize = 512;
        for detail in entries {
            self.in_flight_inspect.remove(&detail.relative_path);
        }
        let Some(folder) = self.folder.as_mut() else {
            return;
        };
        if folder.revision != revision {
            return;
        }
        if self.inspected_cache.len() > MAX_CACHED_DETAILS {
            self.inspected_cache.clear();
        }
        for detail in entries {
            self.inspected_cache.insert(
                detail.relative_path.clone(),
                CachedRowDetails {
                    image_dimensions: detail.image_dimensions.map(|d| (d.width, d.height)),
                    video_dimensions: detail
                        .video_details
                        .and_then(|v| v.dimensions)
                        .map(|d| (d.width, d.height)),
                    video_duration_ms: detail.video_details.and_then(|v| v.duration_ms),
                    audio_bitrate_kbps: detail.audio_details.and_then(|a| a.bitrate_kbps),
                    folder_counts: detail.folder_counts.map(|c| (c.folder_count, c.file_count)),
                },
            );
        }
        if folder.apply_entry_details(entries, self.tz_offset_secs) {
            self.sync_uia();
            invalidate(self.list);
        }
    }

    pub(super) fn sync_folder_inspection_cache(
        &mut self,
        window: &mut FolderWindow,
        revision_changed: bool,
        switched: bool,
    ) {
        window.apply_tz_offset(self.tz_offset_secs);
        let revision_or_path_changed = switched
            || revision_changed
            || self
                .folder
                .as_ref()
                .is_none_or(|old| old.path != window.path || old.revision != window.revision);
        if revision_or_path_changed {
            self.inspect_generation = self.inspect_generation.saturating_add(1);
            self.inspected_cache.clear();
            self.in_flight_inspect.clear();
            self.thumbnails.reset_for_revision();
            return;
        }
        for row in &mut window.rows {
            if let Some(&cached) = self.inspected_cache.get(&row.path) {
                if row.folder && row.folder_count.is_none() {
                    let _ = row.apply_folder_counts(cached.folder_counts);
                } else if !row.folder {
                    if row.image_width.is_none() && cached.image_dimensions.is_some() {
                        let _ = row
                            .apply_image_dimensions(cached.image_dimensions, self.tz_offset_secs);
                    }
                    if row.video_width.is_none()
                        && row.video_duration_ms.is_none()
                        && (cached.video_dimensions.is_some() || cached.video_duration_ms.is_some())
                    {
                        let _ = row
                            .apply_video_details(cached.video_dimensions, cached.video_duration_ms);
                    }
                    if row.audio_bitrate_kbps.is_none() && cached.audio_bitrate_kbps.is_some() {
                        let _ = row.apply_audio_details(cached.audio_bitrate_kbps);
                    }
                }
            }
        }
    }
}
