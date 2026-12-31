use windows::Win32::Foundation::{HWND, RECT};
use windows::core::{Result, w};
use zeex_core::{ThumbnailDiskCacheSettings, ThumbnailDiskCacheStatus};
use zeex_ui::{
    DEFAULT_FONT_SCALE_PCT, THUMBNAIL_DISK_CACHE_LIMIT_PRESETS_MIB, format_byte_size,
    format_thumbnail_disk_cache_limit, format_thumbnail_disk_cache_summary, mib_to_bytes,
};

use super::super::{App, Input, set_enabled, text};
use super::{
    editor_button, editor_header_label, editor_label, focus_control, scale_dpi,
    scaled_control_height, scaled_line_height, wrapped_line_count,
};

pub(in crate::win32) const THUMB_CACHE_BACK: usize = 670;
pub(in crate::win32) const THUMB_CACHE_HEADING: usize = 671;
pub(in crate::win32) const THUMB_CACHE_SUMMARY: usize = 672;
pub(in crate::win32) const THUMB_CACHE_NOTE: usize = 673;
pub(in crate::win32) const THUMB_CACHE_TOGGLE: usize = 674;
pub(in crate::win32) const THUMB_CACHE_CLEAR: usize = 675;
pub(in crate::win32) const THUMB_CACHE_LIMIT_HEADING: usize = 676;
pub(in crate::win32) const THUMB_CACHE_STATUS: usize = 677;
pub(in crate::win32) const THUMB_CACHE_PRESET_BASE: usize = 680;
pub(in crate::win32) const THUMB_CACHE_PRESET_COUNT: usize =
    THUMBNAIL_DISK_CACHE_LIMIT_PRESETS_MIB.len();

pub(super) struct ThumbnailCacheState {
    open: bool,
    busy: bool,
    status: Option<ThumbnailDiskCacheStatus>,
    feedback: String,
    back: HWND,
    heading: HWND,
    summary: HWND,
    note: HWND,
    toggle: HWND,
    clear: HWND,
    limit_heading: HWND,
    presets: Vec<HWND>,
    status_line: HWND,
}

impl ThumbnailCacheState {
    pub(super) fn new(root: HWND) -> Result<Self> {
        let mut presets = Vec::with_capacity(THUMB_CACHE_PRESET_COUNT);
        for (index, &mib) in THUMBNAIL_DISK_CACHE_LIMIT_PRESETS_MIB.iter().enumerate() {
            let btn = editor_button(root, THUMB_CACHE_PRESET_BASE + index, w!("128 MiB"))?;
            let label = format_thumbnail_disk_cache_limit(mib_to_bytes(mib));
            text(btn, &label);
            presets.push(btn);
        }
        Ok(Self {
            open: false,
            busy: false,
            status: None,
            feedback: String::new(),
            back: editor_button(root, THUMB_CACHE_BACK, w!("Back"))?,
            heading: editor_header_label(root, THUMB_CACHE_HEADING, w!("Thumbnail cache"))?,
            summary: editor_label(
                root,
                THUMB_CACHE_SUMMARY,
                w!("Connect to a phone to manage its thumbnail disk cache."),
            )?,
            note: editor_label(
                root,
                THUMB_CACHE_NOTE,
                w!("Disabling stops disk reads and writes while in-memory previews keep working."),
            )?,
            toggle: editor_button(root, THUMB_CACHE_TOGGLE, w!("Turn off disk cache"))?,
            clear: editor_button(root, THUMB_CACHE_CLEAR, w!("Clear thumbnail cache"))?,
            limit_heading: editor_label(
                root,
                THUMB_CACHE_LIMIT_HEADING,
                w!("Maximum disk cache size"),
            )?,
            presets,
            status_line: editor_label(root, THUMB_CACHE_STATUS, w!(""))?,
        })
    }

    pub(super) const fn is_open(&self) -> bool {
        self.open
    }

    pub(super) const fn current_status(&self) -> Option<ThumbnailDiskCacheStatus> {
        self.status
    }

    pub(super) fn open(&mut self, connected: bool) -> HWND {
        self.open = true;
        self.feedback.clear();
        self.sync_copy(connected);
        if connected { self.toggle } else { self.back }
    }

    pub(super) fn close(&mut self) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        true
    }

    pub(super) fn reset_connected(&mut self) {
        self.open = false;
        self.busy = false;
        self.status = None;
        self.feedback.clear();
    }

    pub(super) fn set_busy(&mut self, busy: bool, connected: bool) {
        self.busy = busy;
        self.sync_copy(connected);
    }

    pub(super) fn apply_status(
        &mut self,
        status: ThumbnailDiskCacheStatus,
        feedback: Option<String>,
        connected: bool,
    ) {
        self.busy = false;
        self.status = Some(status);
        if let Some(msg) = feedback {
            self.feedback = msg;
        }
        self.sync_copy(connected);
    }

    pub(super) fn set_error(&mut self, message: String, connected: bool) {
        self.busy = false;
        self.feedback = message;
        self.sync_copy(connected);
    }

    pub(super) fn sync_copy(&self, connected: bool) {
        if !connected {
            text(
                self.summary,
                "Connect to a phone to view and manage its thumbnail disk cache.",
            );
            text(
                self.note,
                "Disk cache settings apply to the connected phone's directory thumbnail cache.",
            );
            text(self.status_line, &self.feedback);
            set_enabled(self.toggle, false);
            set_enabled(self.clear, false);
            for &btn in &self.presets {
                set_enabled(btn, false);
            }
            return;
        }
        if let Some(st) = self.status {
            text(self.summary, &format_thumbnail_disk_cache_summary(st));
            text(
                self.note,
                if st.enabled {
                    "Cached thumbnails speed up scrolling large folders across restarts."
                } else {
                    "Disk caching is off. In-memory previews keep working."
                },
            );
            text(
                self.toggle,
                if st.enabled {
                    "Turn off disk cache"
                } else {
                    "Turn on disk cache"
                },
            );
            set_enabled(self.toggle, !self.busy);
            set_enabled(
                self.clear,
                !self.busy && (st.used_bytes > 0 || st.entry_count > 0),
            );
            for (&btn, &mib) in self
                .presets
                .iter()
                .zip(THUMBNAIL_DISK_CACHE_LIMIT_PRESETS_MIB.iter())
            {
                let bytes = mib_to_bytes(mib);
                let base = format_thumbnail_disk_cache_limit(bytes);
                let label = if st.max_bytes == bytes {
                    format!("{base} (Active)")
                } else {
                    base
                };
                text(btn, &label);
                set_enabled(btn, !self.busy);
            }
        } else {
            text(self.summary, "Loading phone thumbnail disk cache status…");
            text(
                self.note,
                "Disabling stops disk reads and writes while in-memory previews keep working.",
            );
            set_enabled(self.toggle, false);
            set_enabled(self.clear, false);
            for &btn in &self.presets {
                set_enabled(btn, false);
            }
        }
        text(self.status_line, &self.feedback);
    }

    pub(super) fn place(
        &self,
        rect: RECT,
        area: [i32; 4],
        dpi: u16,
        font_scale_pct: u16,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let visible = self.open;
        let [pad, width, _h, button] = area;
        let width_scale = i32::from(font_scale_pct.max(DEFAULT_FONT_SCALE_PCT));
        let line_h = scaled_line_height(dpi, font_scale_pct);
        let btn_h = scaled_control_height(dpi, font_scale_pct);
        let gap = scale_dpi(8, dpi);
        let section_gap = scale_dpi(14, dpi);
        let scaled_form = scale_dpi(660, dpi) * width_scale / 100;
        let form = width.min(scaled_form).max(scale_dpi(280, dpi).min(width));
        let left = pad + (width - form) / 2;
        let icon_btn = (btn_h + scale_dpi(4, dpi)).max(scale_dpi(36, dpi));
        let heading_w = (width - icon_btn - pad).max(60);
        let mut y = pad;

        place(self.back, pad, y, icon_btn, btn_h, visible);
        place(
            self.heading,
            pad + icon_btn + pad,
            y,
            heading_w,
            btn_h,
            visible,
        );
        y += btn_h + section_gap;

        let summary_h =
            wrapped_line_count(&super::super::read(self.summary), form, dpi, font_scale_pct)
                * line_h
                + scale_dpi(4, dpi);
        place(self.summary, left, y, form, summary_h, visible);
        y += summary_h + gap;

        let note_h = wrapped_line_count(&super::super::read(self.note), form, dpi, font_scale_pct)
            * line_h
            + scale_dpi(4, dpi);
        place(self.note, left, y, form, note_h, visible);
        y += note_h + section_gap;

        let action_w = ((form - gap) / 2).max(button);
        place(self.toggle, left, y, action_w, btn_h, visible);
        place(
            self.clear,
            left + action_w + gap,
            y,
            (form - action_w - gap).max(80),
            btn_h,
            visible,
        );
        y += btn_h + section_gap;

        place(
            self.limit_heading,
            left,
            y,
            form,
            line_h + scale_dpi(4, dpi),
            visible,
        );
        y += line_h + gap;

        let cols = if form >= scale_dpi(520, dpi) {
            4
        } else if form >= scale_dpi(340, dpi) {
            3
        } else {
            2
        };
        let cell_w = ((form - gap * (cols - 1)) / cols).max(60);
        let mut preset_y = y;
        for (index, &btn) in self.presets.iter().enumerate() {
            let idx = i32::try_from(index).unwrap_or(0);
            let col = idx % cols;
            let row = idx / cols;
            let bx = left + col * (cell_w + gap);
            let by = y + row * (btn_h + gap);
            place(btn, bx, by, cell_w, btn_h, visible);
            preset_y = by + btn_h;
        }
        y = preset_y + section_gap;

        let status_h = (rect.bottom - y - pad).clamp(line_h, line_h * 3);
        place(self.status_line, left, y, form, status_h, visible);
    }
}

impl App {
    pub(in crate::win32) const fn is_thumb_cache_connected(&self) -> bool {
        self.connected_policy.is_some() || self.folder.is_some()
    }

    pub(in crate::win32) fn request_thumbnail_cache_status(&self) {
        if self.is_thumb_cache_connected() {
            self.send_input(Input::GetThumbnailDiskCacheStatus);
        }
    }

    pub(super) fn open_thumbnail_cache_panel(&mut self) {
        let connected = self.is_thumb_cache_connected();
        let focus = self.editors.thumbnail_cache.open(connected);
        if connected {
            self.editors.thumbnail_cache.set_busy(true, connected);
            self.send_input(Input::GetThumbnailDiskCacheStatus);
        }
        self.layout();
        self.repaint_all_visible();
        focus_control(focus);
    }

    pub(in crate::win32) fn close_thumbnail_cache_panel(&mut self) -> bool {
        if !self.editors.thumbnail_cache.close() {
            return false;
        }
        self.refresh_settings_copy();
        self.layout();
        self.repaint_all_visible();
        focus_control(self.editors.settings.thumb_cache_handle());
        true
    }

    pub(in crate::win32) fn handle_thumbnail_cache_status(
        &mut self,
        status: ThumbnailDiskCacheStatus,
    ) {
        let connected = self.is_thumb_cache_connected();
        self.editors
            .thumbnail_cache
            .apply_status(status, None, connected);
        self.refresh_settings_copy();
        if self.editors.thumbnail_cache.is_open() || self.editors.settings.is_open() {
            self.layout();
            self.repaint_all_visible();
        }
    }

    pub(in crate::win32) fn handle_thumbnail_cache_cleared(
        &mut self,
        removed_entries: u64,
        freed_bytes: u64,
        status: ThumbnailDiskCacheStatus,
    ) {
        let connected = self.is_thumb_cache_connected();
        let feedback = if removed_entries == 0 {
            String::from("Thumbnail cache is already empty.")
        } else {
            format!(
                "Cleared {removed_entries} cached thumbnail(s) ({} freed).",
                format_byte_size(freed_bytes)
            )
        };
        self.editors
            .thumbnail_cache
            .apply_status(status, Some(feedback), connected);
        self.refresh_settings_copy();
        if self.editors.thumbnail_cache.is_open() || self.editors.settings.is_open() {
            self.layout();
            self.repaint_all_visible();
        }
    }

    pub(in crate::win32) fn handle_thumbnail_cache_error(&mut self, message: &str) {
        let connected = self.is_thumb_cache_connected();
        self.editors.thumbnail_cache.set_error(
            format!("Thumbnail cache action failed: {message}"),
            connected,
        );
        if self.editors.thumbnail_cache.is_open() {
            self.layout();
            self.repaint_all_visible();
        }
    }

    pub(super) fn thumbnail_cache_click(&mut self, id: usize) -> bool {
        if id == THUMB_CACHE_BACK {
            let _ = self.close_thumbnail_cache_panel();
            return true;
        }
        if id == THUMB_CACHE_TOGGLE {
            if let Some(current) = self.editors.thumbnail_cache.current_status() {
                let next = ThumbnailDiskCacheSettings {
                    enabled: !current.enabled,
                    max_bytes: current.max_bytes,
                };
                self.editors
                    .thumbnail_cache
                    .set_busy(true, self.is_thumb_cache_connected());
                self.send_input(Input::UpdateThumbnailDiskCacheSettings(next));
                self.repaint_all_visible();
            }
            return true;
        }
        if id == THUMB_CACHE_CLEAR {
            self.editors
                .thumbnail_cache
                .set_busy(true, self.is_thumb_cache_connected());
            self.send_input(Input::ClearThumbnailDiskCache);
            self.repaint_all_visible();
            return true;
        }
        if (THUMB_CACHE_PRESET_BASE..THUMB_CACHE_PRESET_BASE + THUMB_CACHE_PRESET_COUNT)
            .contains(&id)
        {
            let index = id - THUMB_CACHE_PRESET_BASE;
            if let (Some(&mib), Some(current)) = (
                THUMBNAIL_DISK_CACHE_LIMIT_PRESETS_MIB.get(index),
                self.editors.thumbnail_cache.current_status(),
            ) {
                let next = ThumbnailDiskCacheSettings {
                    enabled: current.enabled,
                    max_bytes: mib_to_bytes(mib),
                };
                self.editors
                    .thumbnail_cache
                    .set_busy(true, self.is_thumb_cache_connected());
                self.send_input(Input::UpdateThumbnailDiskCacheSettings(next));
                self.repaint_all_visible();
            }
            return true;
        }
        false
    }
}
