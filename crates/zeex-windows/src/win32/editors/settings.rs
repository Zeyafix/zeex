use windows::Win32::Foundation::{HWND, RECT};
use windows::core::{Result, w};
use zeex_core::ThumbnailDiskCacheStatus;
use zeex_ui::{DEFAULT_FONT_SCALE_PCT, Palette, format_thumbnail_disk_cache_settings_overview};

use super::super::{App, read, set_enabled, text};
use super::{
    editor_button, editor_header_label, editor_label, scale_dpi, scaled_control_height,
    scaled_line_height, wrapped_line_count,
};

pub(in crate::win32) const SETTINGS_OPEN: usize = 103;
pub(in crate::win32) const SETTINGS_BACK: usize = 340;
pub(in crate::win32) const SETTINGS_HEADING: usize = 341;
pub(in crate::win32) const SETTINGS_APPEARANCE_HEADING: usize = 342;
pub(in crate::win32) const SETTINGS_THEME_TOGGLE: usize = 343;
pub(in crate::win32) const SETTINGS_DISPLAY_INFO: usize = 344;
pub(in crate::win32) const SETTINGS_FILES_HEADING: usize = 345;
pub(in crate::win32) const SETTINGS_ASSOCIATIONS: usize = 349;
pub(in crate::win32) const SETTINGS_UPDATES: usize = 350;
pub(in crate::win32) const SETTINGS_FILES_DESC: usize = 351;
pub(in crate::win32) const SETTINGS_UPDATES_HEADING: usize = 352;
pub(in crate::win32) const SETTINGS_UPDATES_INFO: usize = 353;
pub(in crate::win32) const SETTINGS_THUMB_CACHE_HEADING: usize = 354;
pub(in crate::win32) const SETTINGS_THUMB_CACHE_INFO: usize = 355;
pub(in crate::win32) const SETTINGS_THUMB_CACHE: usize = 356;

pub(super) struct SettingsState {
    open: bool,
    back: HWND,
    heading: HWND,
    appearance_heading: HWND,
    theme_toggle: HWND,
    display_info: HWND,
    files_heading: HWND,
    files_desc: HWND,
    associations: HWND,
    thumb_cache_heading: HWND,
    thumb_cache_info: HWND,
    thumb_cache: HWND,
    updates_heading: HWND,
    updates_info: HWND,
    updates: HWND,
}

impl SettingsState {
    pub(super) fn new(root: HWND) -> Result<Self> {
        Ok(Self {
            open: false,
            back: editor_button(root, SETTINGS_BACK, w!("Back"))?,
            heading: editor_header_label(root, SETTINGS_HEADING, w!("Settings"))?,
            appearance_heading: editor_label(root, SETTINGS_APPEARANCE_HEADING, w!("Appearance"))?,
            theme_toggle: editor_button(root, SETTINGS_THEME_TOGGLE, w!("Switch to Dark theme"))?,
            display_info: editor_label(root, SETTINGS_DISPLAY_INFO, w!(""))?,
            files_heading: editor_label(root, SETTINGS_FILES_HEADING, w!("Files & associations"))?,
            files_desc: editor_label(
                root,
                SETTINGS_FILES_DESC,
                w!("No remembered file-open defaults yet."),
            )?,
            associations: editor_button(root, SETTINGS_ASSOCIATIONS, w!("File associations"))?,
            thumb_cache_heading: editor_label(
                root,
                SETTINGS_THUMB_CACHE_HEADING,
                w!("Thumbnail cache"),
            )?,
            thumb_cache_info: editor_label(
                root,
                SETTINGS_THUMB_CACHE_INFO,
                w!("Connect to a phone to view and manage its thumbnail disk cache."),
            )?,
            thumb_cache: editor_button(root, SETTINGS_THUMB_CACHE, w!("Manage thumbnail cache"))?,
            updates_heading: editor_label(root, SETTINGS_UPDATES_HEADING, w!("Updates & about"))?,
            updates_info: editor_label(root, SETTINGS_UPDATES_INFO, w!(""))?,
            updates: editor_button(root, SETTINGS_UPDATES, w!("Check for updates"))?,
        })
    }

    pub(super) const fn is_open(&self) -> bool {
        self.open
    }

    pub(super) const fn set_open(&mut self, open: bool) {
        self.open = open;
    }

    pub(super) const fn toggle_handle(&self) -> HWND {
        self.theme_toggle
    }

    #[allow(clippy::too_many_arguments)]
    fn refresh_copy(
        &self,
        palette: Palette,
        dpi: u16,
        font_scale_pct: u16,
        reduced_motion: bool,
        associations_count: usize,
        thumb_cache_status: Option<ThumbnailDiskCacheStatus>,
        connected: bool,
    ) {
        let is_dark = palette == Palette::DARK;
        let theme_name = if is_dark { "Dark theme" } else { "Light theme" };
        text(
            self.theme_toggle,
            if is_dark {
                "Switch to Light theme"
            } else {
                "Switch to Dark theme"
            },
        );
        let dpi_pct = u32::from(dpi.max(96)).saturating_mul(100) / 96;
        let motion = if reduced_motion {
            "Reduced motion on"
        } else {
            "Animations on"
        };
        text(
            self.display_info,
            &format!("{theme_name} · {dpi_pct}% DPI · {font_scale_pct}% text scale · {motion}"),
        );
        let files_desc = match associations_count {
            0 => "No remembered file-open defaults yet.".to_owned(),
            1 => "1 remembered file-open default.".to_owned(),
            n => format!("{n} remembered file-open defaults."),
        };
        text(self.files_desc, &files_desc);
        let assoc_label = if associations_count == 0 {
            "File associations".to_owned()
        } else {
            format!("File associations ({associations_count})")
        };
        text(self.associations, &assoc_label);
        text(
            self.thumb_cache_info,
            &format_thumbnail_disk_cache_settings_overview(thumb_cache_status, connected),
        );
        set_enabled(self.thumb_cache, connected);
        let version = crate::updater::current_version_from_env();
        text(
            self.updates_info,
            &format!("ZeEx v{version} · Check GitHub Releases for newer stable versions."),
        );
        text(self.updates, &format!("Check for updates · v{version}"));
    }

    #[allow(clippy::too_many_arguments)]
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
        let [pad, width, _h, button] = area;
        let display_text = read(self.display_info);
        let files_text = read(self.files_desc);
        let thumb_cache_text = read(self.thumb_cache_info);
        let updates_text = read(self.updates_info);
        let layout = compute_settings_layout(&SettingsLayoutInput {
            client_height: rect.bottom,
            width,
            pad,
            button,
            dpi,
            font_scale_pct,
            display_text: &display_text,
            files_text: &files_text,
            thumb_cache_text: &thumb_cache_text,
            updates_text: &updates_text,
        });

        for (hwnd, r) in [
            (self.back, layout.back),
            (self.heading, layout.heading),
            (self.appearance_heading, layout.appearance_heading),
            (self.theme_toggle, layout.theme_toggle),
            (self.display_info, layout.display_info),
            (self.files_heading, layout.files_heading),
            (self.files_desc, layout.files_desc),
            (self.associations, layout.associations),
            (self.thumb_cache_heading, layout.thumb_cache_heading),
            (self.thumb_cache_info, layout.thumb_cache_info),
            (self.thumb_cache, layout.thumb_cache),
            (self.updates_heading, layout.updates_heading),
            (self.updates_info, layout.updates_info),
            (self.updates, layout.updates),
        ] {
            place(hwnd, r[0], r[1], r[2], r[3], visible);
        }
    }
}

impl App {
    pub(in crate::win32) fn refresh_settings_copy(&self) {
        self.editors.settings.refresh_copy(
            self.palette,
            self.dpi,
            self.font_scale_pct,
            self.reduced_motion,
            self.editors.open_with.associations_count(),
            self.editors.thumbnail_cache.current_status(),
            self.connected_policy.is_some() || self.folder.is_some(),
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

struct SettingsLayoutInput<'a> {
    client_height: i32,
    width: i32,
    pad: i32,
    button: i32,
    dpi: u16,
    font_scale_pct: u16,
    display_text: &'a str,
    files_text: &'a str,
    thumb_cache_text: &'a str,
    updates_text: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
struct SettingsLayout {
    back: [i32; 4],
    heading: [i32; 4],
    appearance_heading: [i32; 4],
    theme_toggle: [i32; 4],
    display_info: [i32; 4],
    files_heading: [i32; 4],
    files_desc: [i32; 4],
    associations: [i32; 4],
    thumb_cache_heading: [i32; 4],
    thumb_cache_info: [i32; 4],
    thumb_cache: [i32; 4],
    updates_heading: [i32; 4],
    updates_info: [i32; 4],
    updates: [i32; 4],
    inline_actions: bool,
}

struct InlineLayoutParams {
    pad: i32,
    top_y: i32,
    left: i32,
    form: i32,
    icon_btn: i32,
    heading_w: i32,
    heading_h: i32,
    line_h: i32,
    btn_h: i32,
    dpi: u16,
}

fn compute_inline_settings_layout(p: &InlineLayoutParams) -> SettingsLayout {
    let split_gap = p.pad / 2;
    let inline_btn_w = (p.form * 44 / 100).max(scale_dpi(120, p.dpi).min(p.form / 2));
    let inline_text_w = (p.form - inline_btn_w - split_gap).max(80);
    let row_gap = (p.pad / 4).max(2);
    let cat_gap = (p.pad / 3).max(4);
    let row_h = p.btn_h.max(p.line_h);
    let mut y = p.top_y + p.btn_h + cat_gap;

    let appearance_heading = [p.left, y, p.form, p.heading_h];
    y += p.heading_h + row_gap;
    let display_info = [p.left, y, inline_text_w, row_h];
    let theme_toggle = [p.left + inline_text_w + split_gap, y, inline_btn_w, p.btn_h];
    y += row_h + cat_gap;

    let files_heading = [p.left, y, p.form, p.heading_h];
    y += p.heading_h + row_gap;
    let files_desc = [p.left, y, inline_text_w, row_h];
    let associations = [p.left + inline_text_w + split_gap, y, inline_btn_w, p.btn_h];
    y += row_h + cat_gap;

    let thumb_cache_heading = [p.left, y, p.form, p.heading_h];
    y += p.heading_h + row_gap;
    let thumb_cache_info = [p.left, y, inline_text_w, row_h];
    let thumb_cache = [p.left + inline_text_w + split_gap, y, inline_btn_w, p.btn_h];
    y += row_h + cat_gap;

    let updates_heading = [p.left, y, p.form, p.heading_h];
    y += p.heading_h + row_gap;
    let updates_info = [p.left, y, inline_text_w, row_h];
    let updates = [p.left + inline_text_w + split_gap, y, inline_btn_w, p.btn_h];

    SettingsLayout {
        back: [p.pad, p.top_y, p.icon_btn, p.btn_h],
        heading: [p.pad + p.icon_btn + p.pad, p.top_y, p.heading_w, p.btn_h],
        appearance_heading,
        theme_toggle,
        display_info,
        files_heading,
        files_desc,
        associations,
        thumb_cache_heading,
        thumb_cache_info,
        thumb_cache,
        updates_heading,
        updates_info,
        updates,
        inline_actions: true,
    }
}

struct StackedLayoutParams {
    pad: i32,
    top_y: i32,
    left: i32,
    form: i32,
    icon_btn: i32,
    heading_w: i32,
    heading_h: i32,
    action_w: i32,
    btn_h: i32,
    section_gap: i32,
    item_gap: i32,
    display_h: i32,
    files_h: i32,
    thumb_cache_h: i32,
    updates_h: i32,
}

fn compute_stacked_settings_layout(p: &StackedLayoutParams) -> SettingsLayout {
    let mut y = p.top_y + p.btn_h + p.section_gap;
    let appearance_heading = [p.left, y, p.form, p.heading_h];
    y += p.heading_h + p.item_gap;
    let theme_toggle = [p.left, y, p.action_w, p.btn_h];
    y += p.btn_h + p.item_gap;
    let display_info = [p.left, y, p.form, p.display_h];
    y += p.display_h + p.section_gap;

    let files_heading = [p.left, y, p.form, p.heading_h];
    y += p.heading_h + p.item_gap;
    let files_desc = [p.left, y, p.form, p.files_h];
    y += p.files_h + p.item_gap;
    let associations = [p.left, y, p.action_w, p.btn_h];
    y += p.btn_h + p.section_gap;

    let thumb_cache_heading = [p.left, y, p.form, p.heading_h];
    y += p.heading_h + p.item_gap;
    let thumb_cache_info = [p.left, y, p.form, p.thumb_cache_h];
    y += p.thumb_cache_h + p.item_gap;
    let thumb_cache = [p.left, y, p.action_w, p.btn_h];
    y += p.btn_h + p.section_gap;

    let updates_heading = [p.left, y, p.form, p.heading_h];
    y += p.heading_h + p.item_gap;
    let updates_info = [p.left, y, p.form, p.updates_h];
    y += p.updates_h + p.item_gap;
    let updates = [p.left, y, p.action_w, p.btn_h];

    SettingsLayout {
        back: [p.pad, p.top_y, p.icon_btn, p.btn_h],
        heading: [p.pad + p.icon_btn + p.pad, p.top_y, p.heading_w, p.btn_h],
        appearance_heading,
        theme_toggle,
        display_info,
        files_heading,
        files_desc,
        associations,
        thumb_cache_heading,
        thumb_cache_info,
        thumb_cache,
        updates_heading,
        updates_info,
        updates,
        inline_actions: false,
    }
}

fn compute_settings_layout(input: &SettingsLayoutInput<'_>) -> SettingsLayout {
    let width_scale = i32::from(input.font_scale_pct.max(DEFAULT_FONT_SCALE_PCT));
    let line_h = scaled_line_height(input.dpi, input.font_scale_pct);
    let btn_h = scaled_control_height(input.dpi, input.font_scale_pct);
    let compact = input.font_scale_pct > DEFAULT_FONT_SCALE_PCT;
    let heading_h = if compact {
        line_h
    } else {
        btn_h.min(line_h + scale_dpi(6, input.dpi))
    };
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
    let item_gap = if compact {
        input.pad / 4
    } else {
        scale_dpi(6, input.dpi)
    };
    let scaled_form = scale_dpi(640, input.dpi) * width_scale / 100;
    let form = input
        .width
        .min(scaled_form)
        .max(scale_dpi(260, input.dpi).min(input.width));
    let left = input.pad + (input.width - form) / 2;
    let icon_btn = (btn_h + scale_dpi(4, input.dpi)).max(scale_dpi(36, input.dpi));
    let action_w = ((input.button * 2 + scale_dpi(32, input.dpi)) * width_scale / 100)
        .min(form)
        .max(scale_dpi(220, input.dpi).min(form));
    let block_pad = scale_dpi(4, input.dpi);

    let display_h = wrapped_line_count(input.display_text, form, input.dpi, input.font_scale_pct)
        * line_h
        + block_pad;
    let files_h = wrapped_line_count(input.files_text, form, input.dpi, input.font_scale_pct)
        * line_h
        + block_pad;
    let thumb_cache_h = wrapped_line_count(
        input.thumb_cache_text,
        form,
        input.dpi,
        input.font_scale_pct,
    ) * line_h
        + block_pad;
    let updates_h = wrapped_line_count(input.updates_text, form, input.dpi, input.font_scale_pct)
        * line_h
        + block_pad;

    let stacked_end = top_y
        + btn_h
        + section_gap * 4
        + heading_h * 4
        + item_gap * 8
        + btn_h * 4
        + display_h
        + files_h
        + thumb_cache_h
        + updates_h;
    let heading_w = (input.width - icon_btn - input.pad).max(60);

    if stacked_end > input.client_height - (input.pad / 4) {
        return compute_inline_settings_layout(&InlineLayoutParams {
            pad: input.pad,
            top_y,
            left,
            form,
            icon_btn,
            heading_w,
            heading_h,
            line_h,
            btn_h,
            dpi: input.dpi,
        });
    }

    compute_stacked_settings_layout(&StackedLayoutParams {
        pad: input.pad,
        top_y,
        left,
        form,
        icon_btn,
        heading_w,
        heading_h,
        action_w,
        btn_h,
        section_gap,
        item_gap,
        display_h,
        files_h,
        thumb_cache_h,
        updates_h,
    })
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
        let display_text = "Light theme · 100% DPI · 100% text scale · Animations on";
        let files_text = "No remembered file-open defaults yet.";
        let thumb_cache_text = "12.4 MiB / 128 MiB · 420 thumbnails · Disk cache On";
        let updates_text = "ZeEx v0.2.0 · Check GitHub Releases for newer stable versions.";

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
            let button = scale_dpi(124, dpi)
                .min((width - pad) / 5)
                .max(scale_dpi(76, dpi));
            let layout = compute_settings_layout(&SettingsLayoutInput {
                client_height: client_h,
                width,
                pad,
                button,
                dpi,
                font_scale_pct,
                display_text,
                files_text,
                thumb_cache_text,
                updates_text,
            });

            assert!(layout.updates[1] + layout.updates[3] <= client_h);
            if layout.inline_actions {
                assert!(layout.display_info[0] + layout.display_info[2] <= layout.theme_toggle[0]);
                assert!(layout.files_desc[0] + layout.files_desc[2] <= layout.associations[0]);
                assert!(
                    layout.thumb_cache_info[0] + layout.thumb_cache_info[2]
                        <= layout.thumb_cache[0]
                );
                assert!(layout.updates_info[0] + layout.updates_info[2] <= layout.updates[0]);
                assert_vertical_stack_non_overlapping(&[
                    layout.heading,
                    layout.appearance_heading,
                    layout.theme_toggle,
                    layout.files_heading,
                    layout.associations,
                    layout.thumb_cache_heading,
                    layout.thumb_cache,
                    layout.updates_heading,
                    layout.updates,
                ]);
            } else {
                assert_vertical_stack_non_overlapping(&[
                    layout.heading,
                    layout.appearance_heading,
                    layout.theme_toggle,
                    layout.display_info,
                    layout.files_heading,
                    layout.files_desc,
                    layout.associations,
                    layout.thumb_cache_heading,
                    layout.thumb_cache_info,
                    layout.thumb_cache,
                    layout.updates_heading,
                    layout.updates_info,
                    layout.updates,
                ]);
            }
        }
    }
}
