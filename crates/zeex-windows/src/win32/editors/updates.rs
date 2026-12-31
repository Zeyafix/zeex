use windows::Win32::{
    Foundation::{HWND, RECT},
    UI::WindowsAndMessaging::{
        DestroyWindow, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, WINDOW_STYLE, WS_BORDER,
        WS_TABSTOP, WS_VSCROLL,
    },
};
use windows::core::{Result, w};
use zeex_client::update::{UpdateDownloadProgress, VerifiedUpdateDownload};
use zeex_core::{
    AvailableRelease, UpdateCheckReport, UpdateStatus, format_asset_size, format_release_date,
};
use zeex_ui::DEFAULT_FONT_SCALE_PCT;

use super::super::{App, control, set_enabled, text};
use super::{
    editor_button, editor_header_label, editor_label, focus_control, scale_dpi,
    scaled_control_height, scaled_line_height,
};
use crate::updater::{
    UpdateWorker, UpdateWorkerEvent, apply_portable_exe_swap, current_version_from_env,
    relaunch_updated_exe, should_skip_relaunch, staging_dir_for, update_config_from_env,
};

pub(in crate::win32) const UPDATES_BACK: usize = 660;
const UPDATES_HEADING: usize = 661;
pub(in crate::win32) const UPDATES_CHECK: usize = 662;
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::win32) const UPDATES_STATUS: usize = 663;
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::win32) const UPDATES_META: usize = 664;
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::win32) const UPDATES_CHANGELOG: usize = 665;
pub(in crate::win32) const UPDATES_PRIMARY: usize = 666;
pub(in crate::win32) const UPDATES_SECONDARY: usize = 667;

enum UpdatesPhase {
    Idle,
    Checking,
    UpToDate(String),
    Available(AvailableRelease),
    Downloading {
        release: AvailableRelease,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    ReadyToInstall {
        release: AvailableRelease,
        verified: VerifiedUpdateDownload,
    },
    Error(String),
}

pub(super) struct UpdatesState {
    open: bool,
    back: HWND,
    heading: HWND,
    check_btn: HWND,
    status: HWND,
    meta: HWND,
    changelog: HWND,
    primary_btn: HWND,
    secondary_btn: HWND,
    phase: UpdatesPhase,
    worker: UpdateWorker,
}

impl UpdatesState {
    pub(super) fn new(root: HWND) -> Result<Self> {
        let ver = current_version_from_env();
        let heading_text = format!("Updates & about · ZeEx v{ver}");
        let heading = editor_header_label(root, UPDATES_HEADING, w!("Updates & about"))?;
        text(heading, &heading_text);
        let changelog_style = WS_TABSTOP
            | WS_VSCROLL
            | WS_BORDER
            | WINDOW_STYLE(u32::try_from(ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL).unwrap_or(0));
        Ok(Self {
            open: false,
            back: editor_button(root, UPDATES_BACK, w!("Back"))?,
            heading,
            check_btn: editor_button(root, UPDATES_CHECK, w!("Check for updates"))?,
            status: editor_label(
                root,
                UPDATES_STATUS,
                w!("Check GitHub Releases for newer stable versions of ZeEx."),
            )?,
            meta: editor_label(root, UPDATES_META, w!(""))?,
            changelog: control(root, w!("EDIT"), w!(""), UPDATES_CHANGELOG, changelog_style)?,
            primary_btn: editor_button(root, UPDATES_PRIMARY, w!("Download & install"))?,
            secondary_btn: editor_button(root, UPDATES_SECONDARY, w!("Later"))?,
            phase: UpdatesPhase::Idle,
            worker: UpdateWorker::new(),
        })
    }

    pub(super) const fn is_open(&self) -> bool {
        self.open
    }

    pub(super) fn open(&mut self) -> HWND {
        self.open = true;
        let ver = current_version_from_env();
        text(self.heading, &format!("Updates & about · ZeEx v{ver}"));
        self.sync_copy();
        self.check_btn
    }

    pub(super) fn close(&mut self) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        true
    }

    fn active_release(&self) -> Option<&AvailableRelease> {
        match &self.phase {
            UpdatesPhase::Available(rel)
            | UpdatesPhase::Downloading { release: rel, .. }
            | UpdatesPhase::ReadyToInstall { release: rel, .. } => Some(rel),
            _ => None,
        }
    }

    fn sync_copy(&self) {
        let busy = matches!(
            self.phase,
            UpdatesPhase::Checking | UpdatesPhase::Downloading { .. }
        );
        set_enabled(self.check_btn, !busy);
        let status_line = match &self.phase {
            UpdatesPhase::Idle => {
                "Check GitHub Releases for newer stable versions of ZeEx.".to_owned()
            }
            UpdatesPhase::Checking => "Checking for updates…".to_owned(),
            UpdatesPhase::UpToDate(msg) | UpdatesPhase::Error(msg) => msg.clone(),
            UpdatesPhase::Available(rel) => format!("Update available: ZeEx v{}", rel.version),
            UpdatesPhase::Downloading {
                release,
                downloaded_bytes,
                total_bytes,
            } => format_download_status(release, *downloaded_bytes, *total_bytes),
            UpdatesPhase::ReadyToInstall { release, .. } => {
                format!(
                    "ZeEx v{} verified (SHA-256) and ready to install.",
                    release.version
                )
            }
        };
        text(self.status, &status_line);

        if let Some(rel) = self.active_release() {
            let date = format_release_date(rel.published_at.as_deref());
            let size = format_asset_size(rel.asset.size_bytes);
            let meta = if date.is_empty() {
                format!("v{}  ·  {}  ·  {size}", rel.version, rel.asset.name)
            } else {
                format!(
                    "v{}  ·  {date}  ·  {}  ·  {size}",
                    rel.version, rel.asset.name
                )
            };
            text(self.meta, &meta);
            let plain = rel.changelog.render_plain();
            let display_notes = if plain.is_empty() {
                "No release notes provided.".to_owned()
            } else {
                plain.replace('\n', "\r\n")
            };
            text(self.changelog, &display_notes);
            match &self.phase {
                UpdatesPhase::Downloading { .. } => {
                    text(self.secondary_btn, "Cancel download");
                }
                UpdatesPhase::ReadyToInstall { .. } => {
                    text(self.primary_btn, "Install & relaunch");
                    text(self.secondary_btn, "Later");
                }
                _ => {
                    text(self.primary_btn, "Download & install");
                    text(self.secondary_btn, "Later");
                }
            }
        }
    }

    pub(super) fn start_check(&mut self) {
        if matches!(
            self.phase,
            UpdatesPhase::Checking | UpdatesPhase::Downloading { .. }
        ) {
            return;
        }
        self.phase = UpdatesPhase::Checking;
        self.sync_copy();
        self.worker
            .start_check(update_config_from_env(), current_version_from_env());
    }

    pub(super) fn start_download(&mut self) {
        let UpdatesPhase::Available(release) = &self.phase else {
            return;
        };
        let release = release.clone();
        let total = Some(release.asset.size_bytes);
        let staging = std::env::current_exe().map_or_else(
            |_| std::env::temp_dir().join("zeex-update-staging"),
            |exe| staging_dir_for(&exe),
        );
        self.phase = UpdatesPhase::Downloading {
            release: release.clone(),
            downloaded_bytes: 0,
            total_bytes: total,
        };
        self.sync_copy();
        self.worker
            .start_download(update_config_from_env(), release, staging);
    }

    pub(super) fn handle_secondary(&mut self) {
        match &self.phase {
            UpdatesPhase::Downloading { .. } => {
                self.worker.cancel_download();
            }
            UpdatesPhase::Available(_) | UpdatesPhase::ReadyToInstall { .. } => {
                self.phase = UpdatesPhase::Idle;
                self.sync_copy();
            }
            _ => {}
        }
    }

    pub(super) fn poll(&mut self) -> (bool, Option<VerifiedUpdateDownload>) {
        let mut changed = false;
        let mut auto_ready: Option<VerifiedUpdateDownload> = None;
        while let Some(event) = self.worker.try_recv() {
            changed = true;
            match event {
                UpdateWorkerEvent::CheckFinished(result) => self.apply_check_result(*result),
                UpdateWorkerEvent::DownloadProgress(progress) => {
                    self.apply_download_progress(progress);
                }
                UpdateWorkerEvent::DownloadVerified(verified) => {
                    if let Some(rel) = self.active_release().cloned() {
                        auto_ready = Some(verified.clone());
                        self.phase = UpdatesPhase::ReadyToInstall {
                            release: rel,
                            verified,
                        };
                    }
                }
                UpdateWorkerEvent::DownloadCancelled => {
                    if let Some(rel) = self.active_release().cloned() {
                        self.phase = UpdatesPhase::Available(rel);
                    } else {
                        self.phase = UpdatesPhase::Idle;
                    }
                }
                UpdateWorkerEvent::DownloadFailed(err) => {
                    self.phase = UpdatesPhase::Error(format!(
                        "Update download or verification failed: {err}"
                    ));
                }
            }
        }
        if changed {
            self.sync_copy();
        }
        (changed, auto_ready)
    }

    fn apply_check_result(&mut self, result: std::result::Result<UpdateCheckReport, String>) {
        match result {
            Ok(report) => {
                if report.status == UpdateStatus::UpdateAvailable
                    && let Some(release) = report.release
                {
                    self.phase = UpdatesPhase::Available(release);
                } else {
                    self.phase = UpdatesPhase::UpToDate(report.message);
                }
            }
            Err(err) => {
                self.phase = UpdatesPhase::Error(format!("Could not check for updates: {err}"));
            }
        }
    }

    fn apply_download_progress(&mut self, progress: UpdateDownloadProgress) {
        if let UpdatesPhase::Downloading {
            downloaded_bytes,
            total_bytes,
            ..
        } = &mut self.phase
        {
            *downloaded_bytes = progress.downloaded_bytes;
            if progress.total_bytes.is_some() {
                *total_bytes = progress.total_bytes;
            }
        }
    }

    pub(super) fn verified_download(&self) -> Option<&VerifiedUpdateDownload> {
        match &self.phase {
            UpdatesPhase::ReadyToInstall { verified, .. } => Some(verified),
            _ => None,
        }
    }

    pub(super) fn set_error(&mut self, message: String) {
        self.phase = UpdatesPhase::Error(message);
        self.sync_copy();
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
        let scale = i32::from(font_scale_pct.max(DEFAULT_FONT_SCALE_PCT));
        let line_h = scaled_line_height(dpi, font_scale_pct);
        let btn_h = scaled_control_height(dpi, font_scale_pct);
        let icon_btn = (btn_h + scale_dpi(4, dpi)).max(scale_dpi(36, dpi));
        let form = width
            .min(scale_dpi(660, dpi) * scale / 100)
            .max(scale_dpi(260, dpi).min(width));
        let left = pad + (width - form) / 2;
        let check_w = (button * 2).min((width - icon_btn - pad * 3).max(110));
        let heading_w = (width - icon_btn - pad * 2 - check_w).max(60);

        place(self.back, pad, pad, icon_btn, btn_h, visible);
        place(
            self.heading,
            pad + icon_btn + pad,
            pad,
            heading_w,
            btn_h,
            visible,
        );
        place(
            self.check_btn,
            pad + width - check_w,
            pad,
            check_w,
            btn_h,
            visible,
        );

        let mut y = pad + btn_h + pad;
        let status_h = line_h * 2;
        place(self.status, left, y, form, status_h, visible);
        y += status_h + pad / 2;

        let has_release = self.active_release().is_some();
        let downloading = matches!(self.phase, UpdatesPhase::Downloading { .. });
        place(
            self.meta,
            left,
            y,
            form,
            line_h + scale_dpi(4, dpi),
            visible && has_release,
        );
        y += line_h + pad;

        let bottom_bar_y = (rect.bottom - pad - btn_h).max(y + scale_dpi(80, dpi));
        let notes_h = (bottom_bar_y - y - pad).max(scale_dpi(80, dpi));
        place(
            self.changelog,
            left,
            y,
            form,
            notes_h,
            visible && has_release,
        );

        let action_w = ((form - pad) / 2)
            .min(scale_dpi(220, dpi) * scale / 100)
            .max(scale_dpi(120, dpi).min(form));
        place(
            self.primary_btn,
            left,
            bottom_bar_y,
            action_w,
            btn_h,
            visible && has_release && !downloading,
        );
        let sec_x = if downloading {
            left
        } else {
            left + action_w + pad
        };
        place(
            self.secondary_btn,
            sec_x,
            bottom_bar_y,
            action_w,
            btn_h,
            visible && has_release,
        );
    }
}

fn format_download_status(
    release: &AvailableRelease,
    downloaded: u64,
    total: Option<u64>,
) -> String {
    let done_str = format_asset_size(downloaded);
    if let Some(total_bytes) = total
        && total_bytes > 0
    {
        let pct = downloaded
            .saturating_mul(100)
            .checked_div(total_bytes)
            .unwrap_or(0)
            .min(100);
        format!(
            "Downloading ZeEx v{}… {pct}% ({done_str} / {})",
            release.version,
            format_asset_size(total_bytes)
        )
    } else {
        format!("Downloading ZeEx v{}… ({done_str})", release.version)
    }
}

impl App {
    pub(super) fn open_updates_panel(&mut self) {
        let focus_target = self.editors.updates.open();
        self.editors.updates.start_check();
        self.layout();
        focus_control(focus_target);
    }

    pub(in crate::win32) fn close_updates_panel(&mut self) -> bool {
        if !self.editors.updates.close() {
            return false;
        }
        self.layout();
        if self.editors.settings.is_open() {
            focus_control(self.editors.settings.updates_handle());
        } else {
            self.restore_list_focus();
        }
        true
    }

    pub(in crate::win32) fn poll_app_updates(&mut self) {
        let (changed, ready) = self.editors.updates.poll();
        if changed {
            self.layout();
        }
        if let Some(verified) = ready
            && !should_skip_relaunch()
        {
            self.install_verified_windows_update(&verified);
        }
    }

    fn install_verified_windows_update(&mut self, verified: &VerifiedUpdateDownload) {
        let current_exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(err) => {
                self.editors
                    .updates
                    .set_error(format!("Could not locate ZeEx.exe: {err}"));
                self.layout();
                return;
            }
        };
        if let Err(err) = apply_portable_exe_swap(&current_exe, &verified.path) {
            self.editors
                .updates
                .set_error(format!("Could not apply update: {err}"));
            self.layout();
            return;
        }
        if let Err(err) = relaunch_updated_exe(&current_exe) {
            self.editors.updates.set_error(format!(
                "Update placed, but automatic relaunch failed: {err}"
            ));
            self.layout();
            return;
        }
        self.persist_workspace_before_exit();
        unsafe {
            let _ = DestroyWindow(self.root);
        }
    }

    pub(super) fn updates_click(&mut self, id: usize) -> bool {
        match id {
            UPDATES_BACK => self.close_updates_panel(),
            UPDATES_CHECK => {
                self.editors.updates.start_check();
                self.layout();
                true
            }
            UPDATES_PRIMARY => {
                if let Some(verified) = self.editors.updates.verified_download().cloned() {
                    if !should_skip_relaunch() {
                        self.install_verified_windows_update(&verified);
                    }
                } else {
                    self.editors.updates.start_download();
                    self.layout();
                }
                true
            }
            UPDATES_SECONDARY => {
                self.editors.updates.handle_secondary();
                self.layout();
                true
            }
            _ => false,
        }
    }
}
