use windows::Win32::Foundation::{HWND, RECT};

use super::super::layout::scale_px;
use super::{MAX_DISCOVERED_SLOTS, PairingPanel, PairingScreenMode};

#[derive(Clone, Copy)]
struct PairingFrame {
    rect: RECT,
    left: i32,
    top: i32,
    form: i32,
    pad: i32,
    h: i32,
    dpi: u16,
    status: HWND,
}

impl PairingFrame {
    fn half_button_width(self) -> i32 {
        ((self.form - self.pad) / 2)
            .min(scale_px(220, self.dpi))
            .max(scale_px(130, self.dpi))
    }
}

impl PairingPanel {
    pub(in crate::win32) fn hide_controls(&self, place: &impl Fn(HWND, i32, i32, i32, i32, bool)) {
        for hidden in [
            self.heading,
            self.address.label,
            self.address.input,
            self.transport,
            self.pair,
            self.pair_qr,
            self.pair_discover,
            self.pair_manual,
            self.qr_view,
            self.sas_view,
        ] {
            place(hidden, 0, 0, 1, 1, false);
        }
        for &btn in &self.discovered_buttons {
            place(btn, 0, 0, 1, 1, false);
        }
    }

    pub(in crate::win32) fn place(
        &self,
        rect: RECT,
        area: [i32; 3],
        dpi: u16,
        status: HWND,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h] = area;
        self.hide_controls(place);
        let form = width.min(scale_px(580, dpi));
        let frame = PairingFrame {
            rect,
            left: (rect.right - form) / 2,
            top: h + pad * 2,
            form,
            pad,
            h,
            dpi,
            status,
        };
        place(self.heading, frame.left, frame.top, form, h, true);
        match self.mode {
            PairingScreenMode::Discovering => self.layout_discovering(frame, place),
            PairingScreenMode::DevicePicker => self.layout_devices(frame, place),
            PairingScreenMode::ManualForm => self.layout_manual_form(frame, place),
            PairingScreenMode::QrPending => self.layout_qr(frame, place),
            PairingScreenMode::ManualPending => self.layout_manual_pending(frame, place),
        }
    }

    fn layout_discovering(
        &self,
        frame: PairingFrame,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let btn_w = frame.half_button_width();
        place(
            frame.status,
            frame.left,
            frame.top + frame.h + frame.pad,
            frame.form,
            frame.h * 2,
            true,
        );
        let btn_y = frame.top + frame.h * 3 + frame.pad * 2;
        place(self.pair_manual, frame.left, btn_y, btn_w, frame.h, true);
        place(
            self.pair_discover,
            frame.left + btn_w + frame.pad,
            btn_y,
            btn_w,
            frame.h,
            true,
        );
    }

    fn layout_devices(&self, frame: PairingFrame, place: &impl Fn(HWND, i32, i32, i32, i32, bool)) {
        let mut y = frame.top + frame.h + frame.pad;
        let count = self.discovered_phones.len().min(MAX_DISCOVERED_SLOTS);
        for (idx, &btn) in self.discovered_buttons.iter().enumerate() {
            if idx < count {
                place(btn, frame.left, y, frame.form, frame.h, true);
                y += frame.h + frame.pad / 2;
            }
        }
        y += frame.pad / 2;
        let btn_w = frame.half_button_width();
        place(self.pair_discover, frame.left, y, btn_w, frame.h, true);
        place(
            self.pair_manual,
            frame.left + btn_w + frame.pad,
            y,
            btn_w,
            frame.h,
            true,
        );
        place(
            frame.status,
            frame.left,
            y + frame.h + frame.pad,
            frame.form,
            frame.h * 2,
            true,
        );
    }

    fn layout_manual_form(
        &self,
        frame: PairingFrame,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let mut y = frame.top + frame.h + frame.pad;
        place(self.address.label, frame.left, y, frame.form, frame.h, true);
        place(
            self.address.input,
            frame.left,
            y + frame.h - frame.pad / 2,
            frame.form,
            frame.h,
            true,
        );
        y += frame.h * 2;
        place(self.transport, frame.left, y, frame.form, frame.h, true);
        y += frame.h + frame.pad;
        let btn_w = frame.half_button_width();
        place(self.pair, frame.left, y, btn_w, frame.h, true);
        place(
            self.pair_qr,
            frame.left + btn_w + frame.pad,
            y,
            btn_w,
            frame.h,
            true,
        );
        y += frame.h + frame.pad / 2;
        place(self.pair_discover, frame.left, y, btn_w, frame.h, true);
        place(
            frame.status,
            frame.left,
            y + frame.h + frame.pad,
            frame.form,
            frame.h * 2,
            true,
        );
    }

    fn layout_qr(&self, frame: PairingFrame, place: &impl Fn(HWND, i32, i32, i32, i32, bool)) {
        place(
            self.transport,
            frame.left,
            frame.top + frame.h,
            frame.form,
            frame.h,
            true,
        );
        let wide_three = frame.form >= scale_px(480, frame.dpi);
        let btn_rows = if wide_three { 1 } else { 2 };
        let btn_y = if self.qr.is_some() {
            let qr_y = frame.top + frame.h * 2 + frame.pad;
            let reserved = qr_y + frame.h * (btn_rows + 2) + frame.pad * (btn_rows + 2);
            let qr_side = (frame.rect.bottom - reserved)
                .min(frame.form)
                .min(scale_px(260, frame.dpi))
                .max(scale_px(150, frame.dpi));
            let qr_x = frame.left + (frame.form - qr_side) / 2;
            place(self.qr_view, qr_x, qr_y, qr_side, qr_side, true);
            qr_y + qr_side + frame.pad
        } else {
            frame.top + frame.h * 2 + frame.pad
        };
        if wide_three {
            let btn_w = (frame.form - frame.pad * 2) / 3;
            place(self.pair, frame.left, btn_y, btn_w, frame.h, true);
            place(
                self.pair_qr,
                frame.left + btn_w + frame.pad,
                btn_y,
                btn_w,
                frame.h,
                true,
            );
            place(
                self.pair_manual,
                frame.left + (btn_w + frame.pad) * 2,
                btn_y,
                btn_w,
                frame.h,
                true,
            );
            place(
                frame.status,
                frame.left,
                btn_y + frame.h + frame.pad,
                frame.form,
                frame.h * 2,
                true,
            );
        } else {
            let btn_w = ((frame.form - frame.pad) / 2).max(scale_px(116, frame.dpi));
            place(self.pair, frame.left, btn_y, btn_w, frame.h, true);
            place(
                self.pair_qr,
                frame.left + btn_w + frame.pad,
                btn_y,
                btn_w,
                frame.h,
                true,
            );
            place(
                self.pair_manual,
                frame.left,
                btn_y + frame.h + frame.pad / 2,
                frame.form,
                frame.h,
                true,
            );
            place(
                frame.status,
                frame.left,
                btn_y + frame.h * 2 + frame.pad + frame.pad / 2,
                frame.form,
                frame.h * 2,
                true,
            );
        }
    }

    fn layout_manual_pending(
        &self,
        frame: PairingFrame,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        place(
            self.transport,
            frame.left,
            frame.top + frame.h,
            frame.form,
            frame.h,
            true,
        );
        let btn_y = if self.manual_pending.is_some() {
            let card_y = frame.top + frame.h * 2 + frame.pad;
            let card_h = scale_px(128, frame.dpi).max(frame.h * 3);
            place(self.sas_view, frame.left, card_y, frame.form, card_h, true);
            card_y + card_h + frame.pad
        } else {
            frame.top + frame.h * 2 + frame.pad
        };
        let btn_w = frame.half_button_width();
        place(self.pair, frame.left, btn_y, btn_w, frame.h, true);
        place(
            self.pair_qr,
            frame.left + btn_w + frame.pad,
            btn_y,
            btn_w,
            frame.h,
            true,
        );
        place(
            frame.status,
            frame.left,
            btn_y + frame.h + frame.pad,
            frame.form,
            frame.h * 2,
            true,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use crate::connection::TransportMode;
    use crate::qr::QrCode;

    use super::super::{Field, ManualPendingState, QrState};
    use super::*;

    fn fake_hwnd(id: usize) -> HWND {
        HWND(std::ptr::without_provenance_mut(id))
    }

    fn fake_panel(mode: PairingScreenMode) -> PairingPanel {
        PairingPanel {
            heading: fake_hwnd(1),
            address: Field {
                label: fake_hwnd(2),
                input: fake_hwnd(3),
            },
            transport: fake_hwnd(4),
            pair: fake_hwnd(5),
            pair_qr: fake_hwnd(6),
            pair_discover: fake_hwnd(7),
            pair_manual: fake_hwnd(8),
            qr_view: fake_hwnd(9),
            sas_view: fake_hwnd(10),
            discovered_buttons: (0..MAX_DISCOVERED_SLOTS)
                .map(|slot| fake_hwnd(20 + slot))
                .collect(),
            mode,
            discovery: None,
            discovered_phones: Vec::new(),
            active_qr_target: None,
            qr: None,
            manual_pending: None,
        }
    }

    fn collect_visibility(panel: &PairingPanel, status: HWND) -> BTreeMap<isize, bool> {
        let rect = RECT {
            left: 0,
            top: 0,
            right: 824,
            bottom: 611,
        };
        let state = RefCell::new(BTreeMap::new());
        panel.place(rect, [20, 784, 36], 96, status, &|hwnd, _, _, _, _, vis| {
            state.borrow_mut().insert(hwnd.0 as isize, vis);
        });
        state.into_inner()
    }

    #[test]
    fn pairing_layout_toggles_controls_for_each_screen_mode() {
        let status = fake_hwnd(11);

        let manual = fake_panel(PairingScreenMode::ManualForm);
        let vis = collect_visibility(&manual, status);
        assert_eq!(vis.get(&(manual.address.input.0 as isize)), Some(&true));
        assert_eq!(vis.get(&(manual.pair.0 as isize)), Some(&true));
        assert_eq!(vis.get(&(manual.pair_qr.0 as isize)), Some(&true));
        assert_eq!(vis.get(&(manual.qr_view.0 as isize)), Some(&false));
        assert_eq!(vis.get(&(manual.sas_view.0 as isize)), Some(&false));

        let mut qr_panel = fake_panel(PairingScreenMode::QrPending);
        qr_panel.qr = QrCode::encode(b"zeex://pair").map(|code| QrState {
            code,
            expires_at_unix_secs: 60,
            transport: TransportMode::Https,
            last_remaining: 60,
        });
        let vis = collect_visibility(&qr_panel, status);
        assert_eq!(vis.get(&(qr_panel.qr_view.0 as isize)), Some(&true));
        assert_eq!(vis.get(&(qr_panel.address.input.0 as isize)), Some(&false));
        assert_eq!(vis.get(&(qr_panel.sas_view.0 as isize)), Some(&false));

        let mut sas_panel = fake_panel(PairingScreenMode::ManualPending);
        sas_panel.manual_pending = Some(ManualPendingState {
            transport: TransportMode::Https,
            verification_code: Some("123456".to_owned()),
            expires_at_unix_secs: 60,
            last_remaining: 60,
        });
        let vis = collect_visibility(&sas_panel, status);
        assert_eq!(vis.get(&(sas_panel.sas_view.0 as isize)), Some(&true));
        assert_eq!(vis.get(&(sas_panel.qr_view.0 as isize)), Some(&false));
        assert_eq!(vis.get(&(sas_panel.address.input.0 as isize)), Some(&false));
    }
}
