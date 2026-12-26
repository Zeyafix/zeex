use windows::Win32::Foundation::{HWND, RECT};
use windows::core::{Result, w};
use zeex_ui::{DEFAULT_FONT_SCALE_PCT, Palette, ROW_STYLE};

use super::super::{App, read, text};
use super::{
    editor_button, editor_header_label, editor_label, scale_dpi, scaled_control_height,
    scaled_line_height,
};
use crate::connection::{ConnectedPolicy, TransportMode};

pub(in crate::win32) const SETTINGS_OPEN: usize = 103;
pub(in crate::win32) const SETTINGS_BACK: usize = 340;
const SETTINGS_HEADING: usize = 341;
const SETTINGS_THEME_LABEL: usize = 342;
pub(in crate::win32) const SETTINGS_THEME_TOGGLE: usize = 343;
const SETTINGS_DISPLAY_INFO: usize = 344;
const SETTINGS_POLICY_HEADING: usize = 345;
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::win32) const SETTINGS_POLICY_SUMMARY: usize = 346;
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::win32) const SETTINGS_POLICY_NOTE: usize = 347;
pub(in crate::win32) const SETTINGS_DISCONNECT: usize = 348;
pub(in crate::win32) const SETTINGS_ASSOCIATIONS: usize = 349;

pub(super) struct SettingsState {
    open: bool,
    back: HWND,
    heading: HWND,
    theme_label: HWND,
    theme_toggle: HWND,
    associations: HWND,
    display_info: HWND,
    policy_heading: HWND,
    policy_summary: HWND,
    policy_note: HWND,
    disconnect: HWND,
}

impl SettingsState {
    pub(super) fn new(root: HWND) -> Result<Self> {
        Ok(Self {
            open: false,
            back: editor_button(root, SETTINGS_BACK, w!("Back"))?,
            heading: editor_header_label(root, SETTINGS_HEADING, w!("Settings"))?,
            theme_label: editor_label(root, SETTINGS_THEME_LABEL, w!("Appearance · Light theme"))?,
            theme_toggle: editor_button(root, SETTINGS_THEME_TOGGLE, w!("Switch to Dark theme"))?,
            associations: editor_button(root, SETTINGS_ASSOCIATIONS, w!("File associations"))?,
            display_info: editor_label(root, SETTINGS_DISPLAY_INFO, w!(""))?,
            policy_heading: editor_label(
                root,
                SETTINGS_POLICY_HEADING,
                w!("PC access policy (read-only)"),
            )?,
            policy_summary: editor_label(root, SETTINGS_POLICY_SUMMARY, w!("Not connected"))?,
            policy_note: editor_label(
                root,
                SETTINGS_POLICY_NOTE,
                w!(
                    "Transport security (TLS or Trusted HTTP), automatic TLS reset rules, and revoking other PC sessions are managed exclusively on the phone."
                ),
            )?,
            disconnect: editor_button(root, SETTINGS_DISCONNECT, w!("Disconnect session"))?,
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

    fn refresh_copy(
        &self,
        palette: Palette,
        dpi: u16,
        font_scale_pct: u16,
        reduced_motion: bool,
        policy: Option<&ConnectedPolicy>,
        associations_count: usize,
    ) {
        let is_dark = palette == Palette::DARK;
        text(
            self.theme_label,
            if is_dark {
                "Appearance · Dark theme"
            } else {
                "Appearance · Light theme"
            },
        );
        text(
            self.theme_toggle,
            if is_dark {
                "Switch to Light theme"
            } else {
                "Switch to Dark theme"
            },
        );
        let assoc_label = if associations_count == 0 {
            "File associations".to_owned()
        } else {
            format!("File associations ({associations_count})")
        };
        text(self.associations, &assoc_label);
        let dpi_pct = u32::from(dpi.max(96)).saturating_mul(100) / 96;
        let motion = if reduced_motion {
            "Reduced motion on"
        } else {
            "Animations on"
        };
        text(
            self.display_info,
            &format!("Display · {dpi_pct}% DPI · {font_scale_pct}% text scale · {motion}"),
        );
        let summary = format_policy_summary(policy);
        text(self.policy_summary, &summary);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn place(
        &self,
        rect: RECT,
        area: [i32; 4],
        dpi: u16,
        font_scale_pct: u16,
        connected: bool,
        obscured: bool,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let visible = self.open && !obscured;
        let [pad, width, _h, button] = area;
        let summary_text = read(self.policy_summary);
        let note_text = read(self.policy_note);
        let layout = compute_settings_layout(&SettingsLayoutInput {
            client_height: rect.bottom,
            width,
            pad,
            button,
            dpi,
            font_scale_pct,
            summary_text: &summary_text,
            note_text: &note_text,
        });

        place(
            self.back,
            layout.back[0],
            layout.back[1],
            layout.back[2],
            layout.back[3],
            visible,
        );
        place(
            self.heading,
            layout.heading[0],
            layout.heading[1],
            layout.heading[2],
            layout.heading[3],
            visible,
        );
        place(
            self.theme_label,
            layout.theme_label[0],
            layout.theme_label[1],
            layout.theme_label[2],
            layout.theme_label[3],
            visible,
        );
        place(
            self.theme_toggle,
            layout.theme_toggle[0],
            layout.theme_toggle[1],
            layout.theme_toggle[2],
            layout.theme_toggle[3],
            visible,
        );
        place(
            self.associations,
            layout.associations[0],
            layout.associations[1],
            layout.associations[2],
            layout.associations[3],
            visible,
        );
        place(
            self.display_info,
            layout.display_info[0],
            layout.display_info[1],
            layout.display_info[2],
            layout.display_info[3],
            visible,
        );
        place(
            self.policy_heading,
            layout.policy_heading[0],
            layout.policy_heading[1],
            layout.policy_heading[2],
            layout.policy_heading[3],
            visible,
        );
        place(
            self.policy_summary,
            layout.policy_summary[0],
            layout.policy_summary[1],
            layout.policy_summary[2],
            layout.policy_summary[3],
            visible,
        );
        place(
            self.policy_note,
            layout.policy_note[0],
            layout.policy_note[1],
            layout.policy_note[2],
            layout.policy_note[3],
            visible,
        );
        place(
            self.disconnect,
            layout.disconnect[0],
            layout.disconnect[1],
            layout.disconnect[2],
            layout.disconnect[3],
            visible && connected,
        );
    }
}

impl App {
    pub(in crate::win32) fn refresh_settings_copy(&self) {
        self.editors.settings.refresh_copy(
            self.palette,
            self.dpi,
            self.font_scale_pct,
            self.reduced_motion,
            self.connected_policy.as_ref(),
            self.editors.open_with.associations_count(),
        );
    }

    pub(super) fn toggle_palette(&mut self) {
        self.palette = if self.palette == Palette::LIGHT {
            Palette::DARK
        } else {
            Palette::LIGHT
        };
        self.editors.set_dark_theme(self.palette == Palette::DARK);
        let _ = self.sync_chrome();
        self.editors.apply_theme(self.palette, self.font_scale_pct);
        self.refresh_settings_copy();
        self.layout();
        self.repaint_all_visible();
    }
}

fn format_policy_summary(policy: Option<&ConnectedPolicy>) -> String {
    let Some(policy) = policy else {
        return "Status: Not connected\r\nPair with your phone via LAN QR discovery or manual address confirmation to view live session details.".to_owned();
    };
    let transport = match policy.transport {
        TransportMode::Https => "HTTPS (pinned SHA-256 certificate)",
        TransportMode::TrustedHttp => "Trusted HTTP (unencrypted — enabled on phone)",
        TransportMode::Invalid => "Unknown",
    };
    let mut lines = vec![
        format!("Status: Connected · Session {}", policy.session_id),
        format!("Phone address: {}", policy.url),
        format!("Transport: {transport}"),
    ];
    if let Some(fingerprint) = &policy.fingerprint {
        lines.push("Pinned TLS SHA-256:".to_owned());
        if fingerprint.len() > 48
            && let (Some(first), Some(second)) = (fingerprint.get(..48), fingerprint.get(48..))
        {
            lines.push(first.to_owned());
            lines.push(second.to_owned());
        } else {
            lines.push(fingerprint.clone());
        }
    }
    lines.join("\r\n")
}

fn wrapped_line_count(text: &str, max_width_px: i32, dpi: u16, font_scale_pct: u16) -> i32 {
    let text_dip =
        i32::from(ROW_STYLE.text) * i32::from(font_scale_pct.max(DEFAULT_FONT_SCALE_PCT)) / 100;
    let avg_char_dip = (text_dip * 11 + 15) / 20;
    let avg_char_px = scale_dpi(avg_char_dip, dpi).max(1);
    let chars_per_line = (max_width_px / avg_char_px).max(12);
    let mut total = 0_i32;
    for raw in text.split('\n') {
        let chars = i32::try_from(raw.trim_end_matches('\r').chars().count())
            .unwrap_or(1)
            .max(1);
        total += (chars + chars_per_line - 1) / chars_per_line;
    }
    total.max(1)
}

struct SettingsLayoutInput<'a> {
    client_height: i32,
    width: i32,
    pad: i32,
    button: i32,
    dpi: u16,
    font_scale_pct: u16,
    summary_text: &'a str,
    note_text: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
struct SettingsLayout {
    back: [i32; 4],
    heading: [i32; 4],
    theme_label: [i32; 4],
    theme_toggle: [i32; 4],
    associations: [i32; 4],
    display_info: [i32; 4],
    policy_heading: [i32; 4],
    policy_summary: [i32; 4],
    policy_note: [i32; 4],
    disconnect: [i32; 4],
    disconnect_in_header: bool,
}

fn compute_settings_layout(input: &SettingsLayoutInput<'_>) -> SettingsLayout {
    let scale = i32::from(input.font_scale_pct.max(DEFAULT_FONT_SCALE_PCT));
    let line_h = scaled_line_height(input.dpi, input.font_scale_pct);
    let btn_h = scaled_control_height(input.dpi, input.font_scale_pct);
    let label_h = if scale > 100 { line_h } else { btn_h };
    let compact = scale > 100;
    let top_y = if compact {
        (input.pad * 5) / 8
    } else {
        input.pad
    };
    let section_gap = if compact {
        (input.pad * 3) / 8
    } else {
        input.pad * 2
    };
    let item_gap = if compact { input.pad / 4 } else { input.pad };
    let tight_gap = if compact { scale_dpi(2, input.dpi) } else { 0 };
    let scaled_form = scale_dpi(640, input.dpi) * scale / 100;
    let form = input
        .width
        .min(scaled_form)
        .max(scale_dpi(260, input.dpi).min(input.width));
    let left = input.pad + (input.width - form) / 2;
    let icon_btn = (btn_h + scale_dpi(4, input.dpi)).max(scale_dpi(36, input.dpi));
    let toggle_w = ((input.button * 2 + scale_dpi(24, input.dpi)) * scale / 100)
        .min(form)
        .max(scale_dpi(200, input.dpi).min(form));

    let summary_lines =
        wrapped_line_count(input.summary_text, form, input.dpi, input.font_scale_pct);
    let note_lines = wrapped_line_count(input.note_text, form, input.dpi, input.font_scale_pct);
    let block_pad = scale_dpi(4, input.dpi);
    let summary_h = if compact {
        summary_lines * line_h + block_pad
    } else {
        (summary_lines * line_h + block_pad).max(btn_h * 5)
    };
    let note_h = if compact {
        note_lines * line_h + block_pad
    } else {
        (note_lines * line_h + block_pad).max(btn_h * 2)
    };

    let mut y = top_y + btn_h + section_gap;
    let theme_label = [left, y, form, label_h];
    y += label_h + tight_gap;
    let pair_w = ((form - input.pad) / 2).max(120.min(form));
    let theme_w = toggle_w.min(pair_w);
    let assoc_w = (form - theme_w - input.pad).min(pair_w).max(120.min(form));
    let theme_toggle = [left, y, theme_w, btn_h];
    let associations = [left + theme_w + input.pad, y, assoc_w, btn_h];
    y += btn_h + item_gap;
    let display_info = [left, y, form, label_h];
    y += label_h + section_gap;
    let policy_heading = [left, y, form, label_h];
    y += label_h + tight_gap;
    let policy_summary = [left, y, form, summary_h];
    y += summary_h + item_gap;
    let policy_note = [left, y, form, note_h];
    let disconnect_y = y + note_h + item_gap;

    let disconnect_in_header = disconnect_y + btn_h > input.client_height - (input.pad / 4);
    let header_disconnect_w = toggle_w.min((input.width - icon_btn - input.pad * 3).max(80));
    let heading_w = if disconnect_in_header {
        (input.width - icon_btn - input.pad * 2 - header_disconnect_w).max(60)
    } else {
        (input.width - icon_btn - input.pad).max(60)
    };
    let disconnect = if disconnect_in_header {
        [
            input.pad + input.width - header_disconnect_w,
            top_y,
            header_disconnect_w,
            btn_h,
        ]
    } else {
        [left, disconnect_y, toggle_w, btn_h]
    };

    SettingsLayout {
        back: [input.pad, top_y, icon_btn, btn_h],
        heading: [input.pad + icon_btn + input.pad, top_y, heading_w, btn_h],
        theme_label,
        theme_toggle,
        associations,
        display_info,
        policy_heading,
        policy_summary,
        policy_note,
        disconnect,
        disconnect_in_header,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected_policy_summary() -> String {
        format_policy_summary(Some(&ConnectedPolicy {
            url: "https://192.168.1.73:8443".to_owned(),
            transport: TransportMode::Https,
            fingerprint: Some(
                "91:AA:99:BD:54:AC:88:E8:48:CC:A6:2A:A9:0A:96:2F:6E:A9:E2:6F:F4:E7:CC:D4:14:7E:13:B9:2A:2B:3F:EF"
                    .to_owned(),
            ),
            session_id: "pc-91fa511bcd0440dd00e17232ada77ac7".to_owned(),
        }))
    }

    fn policy_note_text() -> &'static str {
        "Transport security (TLS or Trusted HTTP), automatic TLS reset rules, and revoking other PC sessions are managed exclusively on the phone."
    }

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
    fn settings_layout_fits_connected_tls_summary_and_note_at_100_150_and_200_scale() {
        let summary = connected_policy_summary();
        let note = policy_note_text();

        for (client_w, client_h, dpi, font_scale_pct, expect_header_disconnect) in [
            (824, 611, 96_u16, 100_u16, false),
            (824, 611, 96_u16, 150_u16, false),
            (1236, 916, 144_u16, 100_u16, false),
            (824, 611, 96_u16, 200_u16, true),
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
                summary_text: &summary,
                note_text: note,
            });
            let line_h = scaled_line_height(dpi, font_scale_pct);
            let summary_lines =
                wrapped_line_count(&summary, layout.policy_summary[2], dpi, font_scale_pct);
            let note_lines = wrapped_line_count(note, layout.policy_note[2], dpi, font_scale_pct);

            assert!(layout.policy_summary[3] >= summary_lines * line_h);
            assert!(layout.policy_note[3] >= note_lines * line_h);
            assert_eq!(layout.disconnect_in_header, expect_header_disconnect);
            assert!(layout.disconnect[1] + layout.disconnect[3] <= client_h);

            if layout.disconnect_in_header {
                assert!(layout.heading[0] + layout.heading[2] <= layout.disconnect[0]);
                assert_vertical_stack_non_overlapping(&[
                    layout.heading,
                    layout.theme_label,
                    layout.theme_toggle,
                    layout.display_info,
                    layout.policy_heading,
                    layout.policy_summary,
                    layout.policy_note,
                ]);
            } else {
                assert_vertical_stack_non_overlapping(&[
                    layout.heading,
                    layout.theme_label,
                    layout.theme_toggle,
                    layout.display_info,
                    layout.policy_heading,
                    layout.policy_summary,
                    layout.policy_note,
                    layout.disconnect,
                ]);
            }
        }
    }

    #[test]
    fn policy_summary_formats_disconnected_https_and_trusted_http_states() {
        assert!(format_policy_summary(None).contains("Status: Not connected"));
        let https = connected_policy_summary();
        assert!(https.contains("HTTPS (pinned SHA-256 certificate)"));
        assert!(https.contains("Pinned TLS SHA-256:"));
        let http = format_policy_summary(Some(&ConnectedPolicy {
            url: "http://192.168.1.73:8080".to_owned(),
            transport: TransportMode::TrustedHttp,
            fingerprint: None,
            session_id: "pc-http".to_owned(),
        }));
        assert!(http.contains("Trusted HTTP"));
        assert!(!http.contains("Pinned TLS SHA-256:"));
    }
}
