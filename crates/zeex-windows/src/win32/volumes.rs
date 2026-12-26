use windows::Win32::{
    Foundation::HWND,
    UI::{
        Input::KeyboardAndMouse::SetFocus,
        WindowsAndMessaging::{BS_OWNERDRAW, WINDOW_STYLE, WS_TABSTOP},
    },
};
use windows::core::{Result, w};
use zeex_ui::{NavigationAction, StorageVolumeView};

use super::{App, Input, control, invalidate, text};

pub(super) const VOLUMES_OPEN: usize = 510;
pub(super) const VOLUMES_BACK: usize = 511;
pub(super) const VOLUMES_TITLE: usize = 512;
pub(super) const VOLUME_SLOT: usize = 520;
pub(super) const MAX_VOLUME_SLOTS: usize = 8;

pub(super) struct VolumesPanel {
    pub(super) open: bool,
    pub(super) items: Vec<StorageVolumeView>,
    trigger: HWND,
    back: HWND,
    title: HWND,
    slots: Vec<HWND>,
}

impl VolumesPanel {
    pub(super) fn new(root: HWND) -> Result<Self> {
        let button = |id, name| {
            control(
                root,
                w!("BUTTON"),
                name,
                id,
                WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW.unsigned_abs()),
            )
        };
        let mut slots = Vec::with_capacity(MAX_VOLUME_SLOTS);
        for index in 0..MAX_VOLUME_SLOTS {
            slots.push(button(VOLUME_SLOT + index, w!("Storage volume"))?);
        }
        Ok(Self {
            open: false,
            items: Vec::new(),
            trigger: button(VOLUMES_OPEN, w!("Storage"))?,
            back: button(VOLUMES_BACK, w!("Back"))?,
            title: control(
                root,
                w!("STATIC"),
                w!("Storage"),
                VOLUMES_TITLE,
                WINDOW_STYLE::default(),
            )?,
            slots,
        })
    }

    pub(super) fn reset(&mut self) {
        self.open = false;
        self.items.clear();
        text(self.trigger, "Storage");
        for &slot in &self.slots {
            text(slot, "");
        }
    }

    pub(super) fn update(&mut self, next: Vec<StorageVolumeView>) -> bool {
        if self.items == next {
            return false;
        }
        self.items = next;
        let trigger_label = self.active_volume().map_or_else(
            || "Storage".to_owned(),
            |vol| format!("Storage: {}", vol.accessible_label),
        );
        text(self.trigger, &trigger_label);
        for (index, &slot) in self.slots.iter().enumerate() {
            if let Some(volume) = self.items.get(index) {
                text(slot, &volume.accessible_label);
            } else {
                text(slot, "");
            }
        }
        self.invalidate_all();
        true
    }

    pub(super) fn active_volume(&self) -> Option<&StorageVolumeView> {
        self.items
            .iter()
            .find(|vol| vol.active)
            .or_else(|| self.items.first())
    }

    pub(super) fn invalidate_all(&self) {
        invalidate(self.trigger);
        for &slot in &self.slots {
            invalidate(slot);
        }
    }

    pub(super) fn hide_all(&self, place: &impl Fn(HWND, i32, i32, i32, i32, bool)) {
        place(self.trigger, 0, 0, 1, 1, false);
        place(self.back, 0, 0, 1, 1, false);
        place(self.title, 0, 0, 1, 1, false);
        for &slot in &self.slots {
            place(slot, 0, 0, 1, 1, false);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn place(
        &self,
        connected: bool,
        other_overlay: bool,
        area: [i32; 4],
        icon_btn: i32,
        card_min_h: i32,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) -> i32 {
        let [pad, width, h, button] = area;
        let gap = pad / 2;
        let right_edge = pad + width - icon_btn * 3 - gap * 3;
        let min_crumb_band = (button * 2).max(icon_btn * 4);
        let max_trigger_left = pad + icon_btn + gap + min_crumb_band + gap;
        let full_trigger_w = (button + icon_btn + pad).min(icon_btn * 4 + pad);
        let trigger_w = if right_edge - full_trigger_w >= max_trigger_left {
            full_trigger_w
        } else {
            icon_btn
        };
        let trigger_x = right_edge - trigger_w;
        let show_trigger = connected
            && !self.items.is_empty()
            && !other_overlay
            && trigger_x > pad + icon_btn + gap;
        place(
            self.trigger,
            trigger_x,
            pad,
            trigger_w.max(1),
            h,
            show_trigger,
        );

        let show_panel = connected && self.open;
        let top = h + 2 * pad;
        place(self.back, pad, top, icon_btn, h, show_panel);
        place(
            self.title,
            pad + icon_btn + gap,
            top,
            (width - icon_btn - gap).max(1),
            h,
            show_panel,
        );

        let card_h = (h * 2 + pad).max(card_min_h);
        let list_top = top + h + pad;
        for (index, &slot) in self.slots.iter().enumerate() {
            let visible = show_panel && index < self.items.len();
            let y = list_top + i32::try_from(index).unwrap_or_default() * (card_h + gap);
            place(slot, pad, y, width, card_h, visible);
        }
        if show_trigger {
            trigger_x - gap
        } else {
            right_edge
        }
    }
}

impl App {
    pub(super) fn show_volumes(&mut self, open: bool) {
        if open && self.volumes.items.is_empty() {
            return;
        }
        if open {
            self.tabs.open = false;
            self.ops.trash_open = false;
            self.clipboard.open = false;
        }
        self.volumes.open = open;
        self.layout();
        self.volumes.invalidate_all();
        let focus_target = if open {
            let active_slot = self
                .volumes
                .items
                .iter()
                .position(|vol| vol.active)
                .unwrap_or(0);
            self.volumes
                .slots
                .get(active_slot)
                .copied()
                .unwrap_or(self.volumes.back)
        } else {
            self.list
        };
        unsafe {
            let _ = SetFocus(Some(focus_target));
        }
        self.list_focused = !open;
        self.sync_uia();
    }

    pub(super) fn volumes_click(&mut self, id: usize) -> bool {
        match id {
            VOLUMES_OPEN => {
                self.show_volumes(!self.volumes.open);
                true
            }
            VOLUMES_BACK => {
                self.show_volumes(false);
                true
            }
            slot if (VOLUME_SLOT..VOLUME_SLOT + MAX_VOLUME_SLOTS).contains(&slot) => {
                let index = slot - VOLUME_SLOT;
                if let Some(volume) = self.volumes.items.get(index) {
                    let volume_id = volume.id.clone();
                    self.show_volumes(false);
                    if let Some(connection) = &self.connection
                        && connection
                            .input
                            .try_send(Input::Navigate(
                                NavigationAction::SwitchVolume { id: volume_id },
                                self.first_visible,
                            ))
                            .is_err()
                    {
                        text(self.status, "Waiting for the phone. Try again.");
                    }
                }
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use zeex_core::{StorageVolumeInfo, VolumeId};

    use super::*;

    fn fake_hwnd(id: usize) -> HWND {
        HWND(std::ptr::without_provenance_mut(id))
    }

    fn sample_volumes(active_sd: bool) -> Vec<StorageVolumeView> {
        let primary = VolumeId::primary();
        let sd = VolumeId::new("sd-card").unwrap_or_else(|_| VolumeId::primary());
        let active = if active_sd {
            sd.clone()
        } else {
            primary.clone()
        };
        StorageVolumeView::from_list(
            &[
                StorageVolumeInfo {
                    volume_id: primary,
                    label: "Internal storage".to_owned(),
                    is_primary: true,
                    removable: false,
                    readonly: false,
                    total_bytes: 128_000_000,
                    used_bytes: 64_000_000,
                    free_bytes: 64_000_000,
                },
                StorageVolumeInfo {
                    volume_id: sd,
                    label: "SD Card".to_owned(),
                    is_primary: false,
                    removable: true,
                    readonly: true,
                    total_bytes: 32_000_000,
                    used_bytes: 31_000_000,
                    free_bytes: 1_000_000,
                },
            ],
            &active,
        )
    }

    fn fake_panel(open: bool, items: Vec<StorageVolumeView>) -> VolumesPanel {
        VolumesPanel {
            open,
            items,
            trigger: fake_hwnd(1),
            back: fake_hwnd(2),
            title: fake_hwnd(3),
            slots: (0..MAX_VOLUME_SLOTS)
                .map(|idx| fake_hwnd(10 + idx))
                .collect(),
        }
    }

    fn collect_visibility(
        panel: &VolumesPanel,
        connected: bool,
        other_overlay: bool,
    ) -> BTreeMap<isize, bool> {
        let state = RefCell::new(BTreeMap::new());
        let _ = panel.place(
            connected,
            other_overlay,
            [20, 784, 36, 124],
            40,
            74,
            &|hwnd, _, _, _, _, visible| {
                state.borrow_mut().insert(hwnd.0 as isize, visible);
            },
        );
        state.into_inner()
    }

    #[test]
    fn storage_switcher_tracks_active_volume_capacity_and_open_close_visibility() {
        let mut panel = fake_panel(false, sample_volumes(false));
        assert!(panel.active_volume().is_some_and(|vol| {
            vol.label == "Internal storage" && vol.active && vol.accessible_label.contains("used")
        }));

        let closed = collect_visibility(&panel, true, false);
        assert_eq!(closed.get(&(panel.trigger.0 as isize)), Some(&true));
        assert_eq!(closed.get(&(panel.back.0 as isize)), Some(&false));
        assert_eq!(closed.get(&(panel.title.0 as isize)), Some(&false));
        assert_eq!(
            panel
                .slots
                .first()
                .and_then(|hwnd| closed.get(&(hwnd.0 as isize))),
            Some(&false)
        );

        panel.open = true;
        panel.items = sample_volumes(true);
        assert!(panel.active_volume().is_some_and(|vol| {
            vol.label == "SD Card" && vol.active && vol.readonly && vol.high_usage
        }));

        let opened = collect_visibility(&panel, true, false);
        assert_eq!(opened.get(&(panel.trigger.0 as isize)), Some(&true));
        assert_eq!(opened.get(&(panel.back.0 as isize)), Some(&true));
        assert_eq!(opened.get(&(panel.title.0 as isize)), Some(&true));
        assert_eq!(
            panel
                .slots
                .first()
                .and_then(|hwnd| opened.get(&(hwnd.0 as isize))),
            Some(&true)
        );
        assert_eq!(
            panel
                .slots
                .get(1)
                .and_then(|hwnd| opened.get(&(hwnd.0 as isize))),
            Some(&true)
        );
        assert_eq!(
            panel
                .slots
                .get(2)
                .and_then(|hwnd| opened.get(&(hwnd.0 as isize))),
            Some(&false)
        );

        let blocked = collect_visibility(&panel, true, true);
        assert_eq!(blocked.get(&(panel.trigger.0 as isize)), Some(&false));

        let hidden = RefCell::new(BTreeMap::new());
        panel.hide_all(&|hwnd, _, _, _, _, visible| {
            hidden.borrow_mut().insert(hwnd.0 as isize, visible);
        });
        assert!(hidden.into_inner().values().all(|&visible| !visible));
    }
}
