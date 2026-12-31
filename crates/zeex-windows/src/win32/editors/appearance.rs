use windows::Win32::Foundation::{HWND, RECT};
use windows::core::{Result, w};
use zeex_ui::{DEFAULT_FONT_SCALE_PCT, Palette};

use super::super::{App, read, text};
use super::{
    editor_button, editor_header_label, editor_label, focus_control, scale_dpi,
    scaled_control_height, scaled_line_height, wrapped_line_count,
};

pub(in crate::win32) const APPEARANCE_BACK: usize = 370;
pub(in crate::win32) const APPEARANCE_HEADING: usize = 371;
pub(in crate::win32) const APPEARANCE_THEME_HEADING: usize = 372;
pub(in crate::win32) const APPEARANCE_DISPLAY_HEADING: usize = 373;
pub(in crate::win32) const SETTINGS_THEME_TOGGLE: usize = 343;
pub(in crate::win32) const SETTINGS_DISPLAY_INFO: usize = 344;

pub(super) struct AppearanceState {
    open: bool,
    back: HWND,
    heading: HWND,
    theme_heading: HWND,
    theme_toggle: HWND,
    display_heading: HWND,
    display_info: HWND,
}

impl AppearanceState {
    pub(super) fn new(root: HWND) -> Result<Self> {
        Ok(Self {
            open: false,
            back: editor_button(root, APPEARANCE_BACK, w!("Back"))?,
            heading: editor_header_label(root, APPEARANCE_HEADING, w!("Appearance"))?,
            theme_heading: editor_label(root, APPEARANCE_THEME_HEADING, w!("Theme"))?,
            theme_toggle: editor_button(root, SETTINGS_THEME_TOGGLE, w!("Switch to Dark theme"))?,
            display_heading: editor_label(root, APPEARANCE_DISPLAY_HEADING, w!("Display"))?,
            display_info: editor_label(root, SETTINGS_DISPLAY_INFO, w!(""))?,
        })
    }

    pub(super) const fn is_open(&self) -> bool {
        self.open
    }

    pub(super) const fn open(&mut self) -> HWND {
        self.open = true;
        self.theme_toggle
    }

    pub(super) const fn close(&mut self) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        true
    }

    pub(super) fn refresh_copy(
        &self,
        palette: Palette,
        dpi: u16,
        font_scale_pct: u16,
        reduced_motion: bool,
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
        let display_text = read(self.display_info);
        let layout = compute_appearance_layout(&AppearanceLayoutInput {
            client_height: rect.bottom,
            width,
            pad,
            button,
            dpi,
            font_scale_pct,
            display_text: &display_text,
        });

        for (hwnd, r) in [
            (self.back, layout.back),
            (self.heading, layout.heading),
            (self.theme_heading, layout.theme_heading),
            (self.theme_toggle, layout.theme_toggle),
            (self.display_heading, layout.display_heading),
            (self.display_info, layout.display_info),
        ] {
            place(hwnd, r[0], r[1], r[2], r[3], visible);
        }
    }
}

impl App {
    pub(super) fn open_appearance_panel(&mut self) {
        self.refresh_settings_copy();
        let focus = self.editors.appearance.open();
        self.layout();
        self.repaint_all_visible();
        focus_control(focus);
    }

    pub(in crate::win32) fn close_appearance_panel(&mut self) -> bool {
        if !self.editors.appearance.close() {
            return false;
        }
        self.refresh_settings_copy();
        self.layout();
        self.repaint_all_visible();
        if self.editors.settings.is_open() {
            focus_control(self.editors.settings.appearance_handle());
        } else {
            self.restore_list_focus();
        }
        true
    }

    pub(super) fn appearance_click(&mut self, id: usize) -> bool {
        match id {
            APPEARANCE_BACK => self.close_appearance_panel(),
            SETTINGS_THEME_TOGGLE => {
                self.toggle_palette();
                true
            }
            _ => false,
        }
    }
}

struct AppearanceLayoutInput<'a> {
    client_height: i32,
    width: i32,
    pad: i32,
    button: i32,
    dpi: u16,
    font_scale_pct: u16,
    display_text: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
struct AppearanceLayout {
    back: [i32; 4],
    heading: [i32; 4],
    theme_heading: [i32; 4],
    theme_toggle: [i32; 4],
    display_heading: [i32; 4],
    display_info: [i32; 4],
}

fn compute_appearance_layout(input: &AppearanceLayoutInput<'_>) -> AppearanceLayout {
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
        scale_dpi(8, input.dpi)
    };
    let scaled_form = scale_dpi(640, input.dpi) * width_scale / 100;
    let form = input
        .width
        .min(scaled_form)
        .max(scale_dpi(260, input.dpi).min(input.width));
    let left = input.pad + (input.width - form) / 2;
    let icon_btn = (btn_h + scale_dpi(4, input.dpi)).max(scale_dpi(36, input.dpi));
    let heading_w = (input.width - icon_btn - input.pad).max(60);
    let action_w = ((input.button * 2 + scale_dpi(40, input.dpi)) * width_scale / 100)
        .min(form)
        .max(scale_dpi(240, input.dpi).min(form));
    let block_pad = scale_dpi(4, input.dpi);
    let display_lines =
        wrapped_line_count(input.display_text, form, input.dpi, input.font_scale_pct);
    let mut y = top_y + btn_h + section_gap;
    let theme_heading = [left, y, form, heading_h];
    y += heading_h + item_gap;
    let theme_toggle = [left, y, action_w, btn_h];
    y += btn_h + section_gap;
    let display_heading = [left, y, form, heading_h];
    y += heading_h + item_gap;
    let max_display_h = (input.client_height - y - input.pad / 4).max(line_h);
    let display_h = (display_lines * line_h + block_pad).min(max_display_h);
    let display_info = [left, y, form, display_h];

    AppearanceLayout {
        back: [input.pad, top_y, icon_btn, btn_h],
        heading: [input.pad + icon_btn + input.pad, top_y, heading_w, btn_h],
        theme_heading,
        theme_toggle,
        display_heading,
        display_info,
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
    fn appearance_layout_stays_non_overlapping_across_50_to_300_scale() {
        let display_text = "Light theme · 100% DPI · 100% text scale · Animations on";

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
            let layout = compute_appearance_layout(&AppearanceLayoutInput {
                client_height: client_h,
                width,
                pad,
                button,
                dpi,
                font_scale_pct,
                display_text,
            });

            assert!(layout.display_info[1] + layout.display_info[3] <= client_h);
            assert_vertical_stack_non_overlapping(&[
                layout.heading,
                layout.theme_heading,
                layout.theme_toggle,
                layout.display_heading,
                layout.display_info,
            ]);
        }
    }
}
