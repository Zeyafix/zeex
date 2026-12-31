use windows::Win32::Foundation::{HWND, RECT};
use windows::core::{Result, w};
use zeex_core::ThumbnailDiskCacheStatus;
use zeex_ui::{DEFAULT_FONT_SCALE_PCT, Palette, format_thumbnail_disk_cache_settings_overview};

use super::super::{App, text};
use super::{
    editor_button, editor_header_label, scale_dpi, scaled_control_height, scaled_line_height,
};

pub(in crate::win32) const SETTINGS_OPEN: usize = 103;
pub(in crate::win32) const SETTINGS_BACK: usize = 340;
pub(in crate::win32) const SETTINGS_HEADING: usize = 341;
pub(in crate::win32) const SETTINGS_APPEARANCE: usize = 342;
pub(in crate::win32) const SETTINGS_ASSOCIATIONS: usize = 349;
pub(in crate::win32) const SETTINGS_UPDATES: usize = 350;
pub(in crate::win32) const SETTINGS_THUMB_CACHE: usize = 356;

pub(super) struct SettingsState {
    open: bool,
    back: HWND,
    heading: HWND,
    appearance: HWND,
    associations: HWND,
    thumb_cache: HWND,
    updates: HWND,
}

impl SettingsState {
    pub(super) fn new(root: HWND) -> Result<Self> {
        Ok(Self {
            open: false,
            back: editor_button(root, SETTINGS_BACK, w!("Back"))?,
            heading: editor_header_label(root, SETTINGS_HEADING, w!("Settings"))?,
            appearance: editor_button(root, SETTINGS_APPEARANCE, w!("Appearance"))?,
            associations: editor_button(root, SETTINGS_ASSOCIATIONS, w!("Files & associations"))?,
            thumb_cache: editor_button(root, SETTINGS_THUMB_CACHE, w!("Thumbnail cache"))?,
            updates: editor_button(root, SETTINGS_UPDATES, w!("Updates & about"))?,
        })
    }

    pub(super) const fn is_open(&self) -> bool {
        self.open
    }

    pub(super) const fn set_open(&mut self, open: bool) {
        self.open = open;
    }

    pub(super) const fn appearance_handle(&self) -> HWND {
        self.appearance
    }

    pub(super) const fn associations_handle(&self) -> HWND {
        self.associations
    }

    pub(super) const fn thumb_cache_handle(&self) -> HWND {
        self.thumb_cache
    }

    pub(super) const fn updates_handle(&self) -> HWND {
        self.updates
    }

    fn refresh_copy(
        &self,
        palette: Palette,
        associations_count: usize,
        thumb_cache_status: Option<ThumbnailDiskCacheStatus>,
        connected: bool,
    ) {
        let theme_name = if palette == Palette::DARK {
            "Dark theme"
        } else {
            "Light theme"
        };
        text(self.appearance, &format!("Appearance\n{theme_name}"));
        let files_desc = match associations_count {
            0 => "No remembered file-open defaults yet.".to_owned(),
            1 => "1 remembered file-open default.".to_owned(),
            n => format!("{n} remembered file-open defaults."),
        };
        text(
            self.associations,
            &format!("Files & associations\n{files_desc}"),
        );
        let thumb_desc =
            format_thumbnail_disk_cache_settings_overview(thumb_cache_status, connected);
        text(self.thumb_cache, &format!("Thumbnail cache\n{thumb_desc}"));
        let version = crate::updater::current_version_from_env();
        text(self.updates, &format!("Updates & about\nZeEx v{version}"));
    }

    pub(super) fn place(
        &self,
        rect: RECT,
        area: [i32; 4],
        dpi: u16,
        font_scale_pct: u16,
        obscured: bool,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let visible = self.open && !obscured;
        let [pad, width, _h, _button] = area;
        let layout = compute_settings_layout(&SettingsLayoutInput {
            client_height: rect.bottom,
            width,
            pad,
            dpi,
            font_scale_pct,
        });

        for (hwnd, r) in [
            (self.back, layout.back),
            (self.heading, layout.heading),
            (self.appearance, layout.appearance),
            (self.associations, layout.associations),
            (self.thumb_cache, layout.thumb_cache),
            (self.updates, layout.updates),
        ] {
            place(hwnd, r[0], r[1], r[2], r[3], visible);
        }
    }
}

impl App {
    pub(in crate::win32) fn refresh_settings_copy(&self) {
        let connected = self.connected_policy.is_some() || self.folder.is_some();
        self.editors.settings.refresh_copy(
            self.palette,
            self.editors.open_with.associations_count(),
            self.editors.thumbnail_cache.current_status(),
            connected,
        );
        self.editors.appearance.refresh_copy(
            self.palette,
            self.dpi,
            self.font_scale_pct,
            self.reduced_motion,
        );
        self.refresh_pc_access_copy();
    }

    pub(super) fn toggle_palette(&mut self) {
        self.palette = if self.palette == Palette::LIGHT {
            Palette::DARK
        } else {
            Palette::LIGHT
        };
        self.editors.set_dark_theme(self.palette == Palette::DARK);
        self.tab_previews.clear();
        let _ = self.sync_chrome();
        self.editors.apply_theme(self.palette, self.font_scale_pct);
        self.refresh_settings_copy();
        self.layout();
        self.repaint_all_visible();
    }
}

struct SettingsLayoutInput {
    client_height: i32,
    width: i32,
    pad: i32,
    dpi: u16,
    font_scale_pct: u16,
}

#[derive(Debug, PartialEq, Eq)]
struct SettingsLayout {
    back: [i32; 4],
    heading: [i32; 4],
    appearance: [i32; 4],
    associations: [i32; 4],
    thumb_cache: [i32; 4],
    updates: [i32; 4],
    compact_cards: bool,
}

fn compute_settings_layout(input: &SettingsLayoutInput) -> SettingsLayout {
    let width_scale = i32::from(input.font_scale_pct.max(DEFAULT_FONT_SCALE_PCT));
    let line_h = scaled_line_height(input.dpi, input.font_scale_pct);
    let btn_h = scaled_control_height(input.dpi, input.font_scale_pct);
    let compact = input.font_scale_pct > DEFAULT_FONT_SCALE_PCT;
    let top_y = if compact {
        (input.pad * 5) / 8
    } else {
        input.pad
    };
    let section_gap = if compact {
        input.pad / 2
    } else {
        (input.pad * 3) / 2
    };
    let card_gap = if compact {
        (input.pad / 2).max(scale_dpi(6, input.dpi))
    } else {
        scale_dpi(12, input.dpi)
    };
    let scaled_form = scale_dpi(640, input.dpi) * width_scale / 100;
    let form = input
        .width
        .min(scaled_form)
        .max(scale_dpi(260, input.dpi).min(input.width));
    let left = input.pad + (input.width - form) / 2;
    let icon_btn = (btn_h + scale_dpi(4, input.dpi)).max(scale_dpi(36, input.dpi));
    let heading_w = (input.width - icon_btn - input.pad).max(60);

    let full_card_h = (line_h * 2 + scale_dpi(24, input.dpi))
        .max(btn_h + line_h + scale_dpi(6, input.dpi))
        .max(scale_dpi(64, input.dpi));
    let full_end = top_y + btn_h + section_gap + full_card_h * 4 + card_gap * 3;
    let avail_bottom = input.client_height - (input.pad / 4);
    let (card_h, gap, compact_cards) = if full_end <= avail_bottom {
        (full_card_h, card_gap, false)
    } else {
        let tight_gap = (input.pad / 3).max(scale_dpi(4, input.dpi));
        let budget = (avail_bottom - (top_y + btn_h + section_gap) - tight_gap * 3).max(4);
        let fitted_h = (budget / 4).min(full_card_h).max(btn_h.min(budget / 4));
        (fitted_h, tight_gap, true)
    };

    let mut y = top_y + btn_h + section_gap;
    let appearance = [left, y, form, card_h];
    y += card_h + gap;
    let associations = [left, y, form, card_h];
    y += card_h + gap;
    let thumb_cache = [left, y, form, card_h];
    y += card_h + gap;
    let updates = [left, y, form, card_h];

    SettingsLayout {
        back: [input.pad, top_y, icon_btn, btn_h],
        heading: [input.pad + icon_btn + input.pad, top_y, heading_w, btn_h],
        appearance,
        associations,
        thumb_cache,
        updates,
        compact_cards,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeex_ui::ROW_STYLE;

    fn assert_vertical_stack_non_overlapping(rects: &[[i32; 4]]) {
        for pair in rects.windows(2) {
            if let [upper, lower] = pair {
                assert!(
                    upper[1] + upper[3] <= lower[1],
                    "overlapping rects: upper={upper:?} lower={lower:?}"
                );
            }
        }
    }

    #[test]
    fn settings_layout_stays_clean_and_non_overlapping_across_50_to_300_scale() {
        for (client_w, client_h, dpi, font_scale_pct) in [
            (824, 611, 96_u16, 50_u16),
            (824, 611, 96_u16, 100_u16),
            (824, 611, 96_u16, 150_u16),
            (1236, 916, 144_u16, 100_u16),
            (824, 611, 96_u16, 200_u16),
            (824, 611, 96_u16, 250_u16),
            (1280, 800, 96_u16, 300_u16),
        ] {
            let pad = scale_dpi(i32::from(ROW_STYLE.gutter), dpi);
            let width = client_w - pad * 2;
            let layout = compute_settings_layout(&SettingsLayoutInput {
                client_height: client_h,
                width,
                pad,
                dpi,
                font_scale_pct,
            });

            assert!(layout.updates[1] + layout.updates[3] <= client_h);
            assert!(layout.appearance[3] > 0);
            assert_eq!(layout.appearance[2], layout.associations[2]);
            assert_eq!(layout.associations[2], layout.thumb_cache[2]);
            assert_eq!(layout.thumb_cache[2], layout.updates[2]);
            assert_vertical_stack_non_overlapping(&[
                layout.heading,
                layout.appearance,
                layout.associations,
                layout.thumb_cache,
                layout.updates,
            ]);
            if font_scale_pct <= 150 {
                assert!(!layout.compact_cards);
            }
        }
    }
}
