use zeex_ui::{TransferProgressView, format_byte_size};

use super::{App, Input, invalidate, set_enabled, text, theme};

pub(super) const TRANSFER_PROGRESS_BAR: usize = 219;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TransferBarVisual {
    pub(super) percent: Option<u8>,
    pub(super) indeterminate: bool,
    pub(super) pulse_phase_permille: u16,
}

impl Default for TransferBarVisual {
    fn default() -> Self {
        Self {
            percent: None,
            indeterminate: true,
            pulse_phase_permille: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TransferBarState {
    pub(super) label: String,
    pub(super) accessible_name: String,
    pub(super) percent: Option<u8>,
    pub(super) indeterminate: bool,
    pub(super) can_cancel: bool,
    pub(super) is_remote_transfer: bool,
    pub(super) pulse_phase_permille: u16,
}

impl TransferBarState {
    pub(super) fn from_remote(view: &TransferProgressView) -> Self {
        let label = format!("{} · {}", view.headline, view.detail);
        Self {
            label,
            accessible_name: view.accessible_status.clone(),
            percent: view.percent,
            indeterminate: view.indeterminate,
            can_cancel: view.can_cancel,
            is_remote_transfer: true,
            pulse_phase_permille: 0,
        }
    }

    pub(super) fn from_local_stream(label: &str, done: u64, total: u64) -> Self {
        let (percent, indeterminate, display) = if total > 0 {
            let clamped = done.min(total);
            let pct = u128::from(clamped)
                .saturating_mul(100)
                .checked_div(u128::from(total))
                .unwrap_or(0);
            let pct_u8 = u8::try_from(pct.min(100)).unwrap_or(100);
            (
                Some(pct_u8),
                false,
                format!(
                    "{label} · {} / {} · {pct_u8}%",
                    format_byte_size(clamped),
                    format_byte_size(total)
                ),
            )
        } else {
            (None, true, label.to_owned())
        };
        Self {
            accessible_name: display.clone(),
            label: display,
            percent,
            indeterminate,
            can_cancel: true,
            is_remote_transfer: false,
            pulse_phase_permille: 0,
        }
    }

    pub(super) const fn visual(&self) -> TransferBarVisual {
        TransferBarVisual {
            percent: self.percent,
            indeterminate: self.indeterminate,
            pulse_phase_permille: self.pulse_phase_permille,
        }
    }
}

impl App {
    pub(super) fn show_remote_transfer_progress(&mut self, view: &TransferProgressView) {
        let prev_phase = self
            .ops
            .transfer
            .as_ref()
            .map_or(0, |existing| existing.pulse_phase_permille);
        let mut next = TransferBarState::from_remote(view);
        next.pulse_phase_permille = prev_phase;
        let needs_layout = self.ops.transfer.is_none();
        theme::sync_transfer_bar_chrome(next.visual());
        self.ops.transfer = Some(next);
        if needs_layout {
            self.layout();
        } else if let Some(state) = &self.ops.transfer {
            text(self.ops.banner_text, &state.label);
            text(self.ops.transfer_bar, &state.accessible_name);
            set_enabled(self.ops.banner_primary, state.can_cancel);
            invalidate(self.ops.transfer_bar);
        }
    }

    pub(super) fn clear_remote_transfer_progress(&mut self) {
        if self
            .ops
            .transfer
            .as_ref()
            .is_some_and(|state| state.is_remote_transfer)
        {
            self.ops.transfer = None;
            self.layout();
        }
    }

    pub(super) fn trigger_transfer_cancel(&mut self) {
        let Some(state) = self.ops.transfer.as_mut() else {
            return;
        };
        if !state.can_cancel {
            return;
        }
        if state.is_remote_transfer {
            state.can_cancel = false;
            state.indeterminate = true;
            state.percent = None;
            state.label = String::from("Cancelling… · Restoring destination…");
            state.accessible_name = String::from("Cancelling transfer. Restoring destination.");
            theme::sync_transfer_bar_chrome(state.visual());
            text(self.ops.banner_text, &state.label);
            text(self.ops.transfer_bar, &state.accessible_name);
            set_enabled(self.ops.banner_primary, false);
            invalidate(self.ops.transfer_bar);
            self.send_input(Input::CancelRemoteTransfer);
        } else if let Some(conn) = &self.connection {
            conn.cancel_active_transfer();
        }
    }

    pub(super) fn tick_transfer_progress_bar(&mut self) {
        let Some(state) = self.ops.transfer.as_mut() else {
            return;
        };
        if !state.indeterminate {
            return;
        }
        let next_phase = if self.reduced_motion {
            500
        } else {
            (state.pulse_phase_permille + 28) % 1000
        };
        if next_phase != state.pulse_phase_permille {
            state.pulse_phase_permille = next_phase;
            theme::sync_transfer_bar_chrome(state.visual());
            invalidate(self.ops.transfer_bar);
        }
    }
}
