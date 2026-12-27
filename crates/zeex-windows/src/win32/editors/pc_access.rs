use windows::Win32::Foundation::{HWND, RECT};
use windows::core::{Result, w};
use zeex_ui::DEFAULT_FONT_SCALE_PCT;

use super::super::{App, read, text};
use super::{
    editor_button, editor_header_label, editor_label, scale_dpi, scaled_control_height,
    scaled_line_height, wrapped_line_count,
};
use crate::connection::{ConnectedPolicy, TransportMode};

pub(in crate::win32) const PC_ACCESS_BACK: usize = 360;
pub(in crate::win32) const PC_ACCESS_HEADING: usize = 361;
pub(in crate::win32) const PC_ACCESS_CONNECTION_HEADING: usize = 362;
pub(in crate::win32) const PC_ACCESS_POLICY_HEADING: usize = 363;
pub(in crate::win32) const SETTINGS_POLICY_SUMMARY: usize = 346;
pub(in crate::win32) const SETTINGS_POLICY_NOTE: usize = 347;
pub(in crate::win32) const SETTINGS_DISCONNECT: usize = 348;

pub(super) struct PcAccessState {
    open: bool,
    back: HWND,
    heading: HWND,
    connection_heading: HWND,
    policy_summary: HWND,
    policy_heading: HWND,
    policy_note: HWND,
    disconnect: HWND,
}

impl PcAccessState {
    pub(super) fn new(root: HWND) -> Result<Self> {
        Ok(Self {
            open: false,
            back: editor_button(root, PC_ACCESS_BACK, w!("Back"))?,
            heading: editor_header_label(root, PC_ACCESS_HEADING, w!("PC access settings"))?,
            connection_heading: editor_label(
                root,
                PC_ACCESS_CONNECTION_HEADING,
                w!("Active connection"),
            )?,
            policy_summary: editor_label(root, SETTINGS_POLICY_SUMMARY, w!("Not connected"))?,
            policy_heading: editor_label(
                root,
                PC_ACCESS_POLICY_HEADING,
                w!("Phone-only security policy"),
            )?,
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

    pub(super) const fn focus_handle(&self, connected: bool) -> HWND {
        if connected {
            self.disconnect
        } else {
            self.back
        }
    }

    pub(super) fn refresh_copy(&self, policy: Option<&ConnectedPolicy>) {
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
        let layout = compute_pc_access_layout(&PcAccessLayoutInput {
            client_height: rect.bottom,
            width,
            pad,
            button,
            dpi,
            font_scale_pct,
            summary_text: &summary_text,
            note_text: &note_text,
        });

        for (hwnd, r) in [
            (self.back, layout.back),
            (self.heading, layout.heading),
            (self.connection_heading, layout.connection_heading),
            (self.policy_summary, layout.policy_summary),
            (self.policy_heading, layout.policy_heading),
            (self.policy_note, layout.policy_note),
        ] {
            place(hwnd, r[0], r[1], r[2], r[3], visible);
        }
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
    pub(in crate::win32) fn refresh_pc_access_copy(&self) {
        self.editors
            .pc_access
            .refresh_copy(self.connected_policy.as_ref());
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

struct PcAccessLayoutInput<'a> {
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
struct PcAccessLayout {
    back: [i32; 4],
    heading: [i32; 4],
    connection_heading: [i32; 4],
    policy_summary: [i32; 4],
    policy_heading: [i32; 4],
    policy_note: [i32; 4],
    disconnect: [i32; 4],
    disconnect_in_header: bool,
}

fn compute_pc_access_layout(input: &PcAccessLayoutInput<'_>) -> PcAccessLayout {
    let width_scale = i32::from(input.font_scale_pct.max(DEFAULT_FONT_SCALE_PCT));
    let line_h = scaled_line_height(input.dpi, input.font_scale_pct);
    let btn_h = scaled_control_height(input.dpi, input.font_scale_pct);
    let compact = input.font_scale_pct > DEFAULT_FONT_SCALE_PCT;
    let label_h = if compact {
        line_h
    } else {
        btn_h.min(line_h + scale_dpi(8, input.dpi))
    };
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
    let tight_gap = if compact {
        scale_dpi(2, input.dpi)
    } else {
        scale_dpi(4, input.dpi)
    };
    let scaled_form = scale_dpi(640, input.dpi) * width_scale / 100;
    let form = input
        .width
        .min(scaled_form)
        .max(scale_dpi(260, input.dpi).min(input.width));
    let left = input.pad + (input.width - form) / 2;
    let icon_btn = (btn_h + scale_dpi(4, input.dpi)).max(scale_dpi(36, input.dpi));
    let disconnect_w = ((input.button * 2 + scale_dpi(24, input.dpi)) * width_scale / 100)
        .min(form)
        .max(scale_dpi(200, input.dpi).min(form));

    let summary_lines =
        wrapped_line_count(input.summary_text, form, input.dpi, input.font_scale_pct);
    let note_lines = wrapped_line_count(input.note_text, form, input.dpi, input.font_scale_pct);
    let block_pad = scale_dpi(4, input.dpi);
    let summary_h = if compact {
        summary_lines * line_h + block_pad
    } else {
        (summary_lines * line_h + block_pad).max(line_h * 5 + block_pad)
    };
    let note_h = if compact {
        note_lines * line_h + block_pad
    } else {
        (note_lines * line_h + block_pad).max(line_h * 2 + block_pad)
    };

    let mut y = top_y + btn_h + section_gap;
    let connection_heading = [left, y, form, label_h];
    y += label_h + tight_gap;
    let policy_summary = [left, y, form, summary_h];
    y += summary_h + section_gap;
    let policy_heading = [left, y, form, label_h];
    y += label_h + tight_gap;
    let policy_note = [left, y, form, note_h];
    let disconnect_y = y + note_h + item_gap;

    let disconnect_in_header = disconnect_y + btn_h > input.client_height - (input.pad / 4);
    let header_disconnect_w = disconnect_w.min((input.width - icon_btn - input.pad * 3).max(80));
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
        [left, disconnect_y, disconnect_w, btn_h]
    };

    PcAccessLayout {
        back: [input.pad, top_y, icon_btn, btn_h],
        heading: [input.pad + icon_btn + input.pad, top_y, heading_w, btn_h],
        connection_heading,
        policy_summary,
        policy_heading,
        policy_note,
        disconnect,
        disconnect_in_header,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeex_ui::ROW_STYLE;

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
    fn pc_access_layout_stays_non_overlapping_across_50_to_300_font_scales() {
        let summary = connected_policy_summary();
        let note = policy_note_text();

        for (client_w, client_h, dpi, font_scale_pct) in [
            (824, 611, 96_u16, 50_u16),
            (824, 611, 96_u16, 100_u16),
            (824, 611, 96_u16, 150_u16),
            (1236, 916, 144_u16, 100_u16),
            (824, 611, 96_u16, 200_u16),
            (1280, 800, 96_u16, 250_u16),
            (1280, 800, 96_u16, 300_u16),
        ] {
            let pad = scale_dpi(i32::from(ROW_STYLE.gutter), dpi);
            let width = client_w - pad * 2;
            let button = scale_dpi(124, dpi)
                .min((width - pad) / 5)
                .max(scale_dpi(76, dpi));
            let layout = compute_pc_access_layout(&PcAccessLayoutInput {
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
            assert!(layout.disconnect[1] + layout.disconnect[3] <= client_h);

            if layout.disconnect_in_header {
                assert!(layout.heading[0] + layout.heading[2] <= layout.disconnect[0]);
                assert_vertical_stack_non_overlapping(&[
                    layout.heading,
                    layout.connection_heading,
                    layout.policy_summary,
                    layout.policy_heading,
                    layout.policy_note,
                ]);
            } else {
                assert_vertical_stack_non_overlapping(&[
                    layout.heading,
                    layout.connection_heading,
                    layout.policy_summary,
                    layout.policy_heading,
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
