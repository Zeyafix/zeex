use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;

use zeex_client::update::{
    UpdateClient, UpdateClientConfig, UpdateClientError, UpdateDownloadProgress,
    VerifiedUpdateDownload,
};
#[cfg(windows)]
use zeex_core::{APP_VERSION, DEFAULT_RELEASES_URL};
use zeex_core::{AvailableRelease, UpdateCheckReport, UpdatePlatform};

const STAGING_DIR_NAME: &str = ".zeex-update-staging";
const BACKUP_SUFFIX: &str = ".old";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SwapOutcome {
    pub updated_exe: PathBuf,
    pub backup_exe: PathBuf,
}

#[derive(Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) enum UpdateWorkerEvent {
    CheckFinished(Box<Result<UpdateCheckReport, String>>),
    DownloadProgress(UpdateDownloadProgress),
    DownloadVerified(VerifiedUpdateDownload),
    DownloadCancelled,
    DownloadFailed(String),
}

pub(crate) fn backup_path_for(exe_path: &Path) -> PathBuf {
    let mut raw = exe_path.as_os_str().to_os_string();
    raw.push(BACKUP_SUFFIX);
    PathBuf::from(raw)
}

pub(crate) fn staging_dir_for(exe_path: &Path) -> PathBuf {
    if let Some(parent) = exe_path.parent()
        && !parent.as_os_str().is_empty()
    {
        return parent.join(STAGING_DIR_NAME);
    }
    std::env::temp_dir().join("zeex-update-staging")
}

pub(crate) fn cleanup_stale_update_artifacts(exe_path: &Path) {
    let backup = backup_path_for(exe_path);
    if backup.is_file() {
        let _ = fs::remove_file(&backup);
    }
    let staging = staging_dir_for(exe_path);
    if staging.is_dir() {
        let _ = fs::remove_dir_all(&staging);
    }
}

#[cfg(windows)]
pub(crate) fn cleanup_current_exe_artifacts() {
    #[cfg(not(test))]
    if let Ok(exe) = std::env::current_exe() {
        cleanup_stale_update_artifacts(&exe);
    }
}

fn validate_staged_pe_file(path: &Path) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|err| {
        format!(
            "could not read staged executable `{}`: {err}",
            path.display()
        )
    })?;
    if bytes.len() < 2 || bytes.get(..2) != Some(b"MZ") {
        return Err(String::from(
            "downloaded update is not a valid Windows PE executable",
        ));
    }
    Ok(())
}

fn move_or_copy_file(src: &Path, dst: &Path) -> Result<(), String> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    fs::copy(src, dst).map_err(|err| format!("could not place updated executable: {err}"))?;
    let _ = fs::remove_file(src);
    Ok(())
}

pub(crate) fn apply_portable_exe_swap(
    current_exe: &Path,
    verified_new_exe: &Path,
) -> Result<SwapOutcome, String> {
    apply_portable_exe_swap_with(current_exe, verified_new_exe, move_or_copy_file)
}

fn apply_portable_exe_swap_with(
    current_exe: &Path,
    verified_new_exe: &Path,
    place: impl FnOnce(&Path, &Path) -> Result<(), String>,
) -> Result<SwapOutcome, String> {
    validate_staged_pe_file(verified_new_exe)?;
    if !current_exe.is_file() {
        return Err(format!(
            "current executable not found at `{}`",
            current_exe.display()
        ));
    }
    let backup = backup_path_for(current_exe);
    if backup.exists() {
        let _ = fs::remove_file(&backup);
    }
    fs::rename(current_exe, &backup)
        .map_err(|err| format!("could not stage current executable backup: {err}"))?;
    if let Err(place_err) = place(verified_new_exe, current_exe) {
        let rollback_res = fs::rename(&backup, current_exe);
        let suffix = match rollback_res {
            Ok(()) => " (restored original executable)",
            Err(_) => " (rollback rename failed; original remains in .old backup)",
        };
        return Err(format!("{place_err}{suffix}"));
    }
    Ok(SwapOutcome {
        updated_exe: current_exe.to_path_buf(),
        backup_exe: backup,
    })
}

pub(crate) fn relaunch_updated_exe(exe_path: &Path) -> Result<(), String> {
    Command::new(exe_path)
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("could not relaunch `{}`: {err}", exe_path.display()))
}

#[cfg(windows)]
pub(crate) fn update_config_from_env() -> UpdateClientConfig {
    let releases_url = std::env::var("ZEEX_UPDATES_URL")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_RELEASES_URL.to_owned());
    let allow_local_http = std::env::var("ZEEX_UPDATES_ALLOW_LOCAL_HTTP")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    UpdateClientConfig {
        releases_url,
        allow_local_http,
        ..UpdateClientConfig::default()
    }
}

#[cfg(windows)]
pub(crate) fn current_version_from_env() -> String {
    std::env::var("ZEEX_UPDATES_CURRENT_VERSION")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| APP_VERSION.to_owned())
}

#[cfg(windows)]
pub(crate) fn should_skip_relaunch() -> bool {
    std::env::var("ZEEX_UPDATES_NO_RELAUNCH")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

pub(crate) struct UpdateWorker {
    tx: mpsc::Sender<UpdateWorkerEvent>,
    rx: mpsc::Receiver<UpdateWorkerEvent>,
    cancel: Arc<AtomicBool>,
}

impl UpdateWorker {
    pub(crate) fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    #[cfg(windows)]
    pub(crate) fn try_recv(&self) -> Option<UpdateWorkerEvent> {
        self.rx.try_recv().ok()
    }

    #[cfg(windows)]
    pub(crate) fn cancel_download(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub(crate) fn start_check(&self, config: UpdateClientConfig, current_version: String) {
        let tx = self.tx.clone();
        thread::spawn(move || {
            let outcome = run_check_blocking(config, &current_version);
            let _ = tx.send(UpdateWorkerEvent::CheckFinished(Box::new(outcome)));
        });
    }

    pub(crate) fn start_download(
        &self,
        config: UpdateClientConfig,
        release: AvailableRelease,
        staging_dir: PathBuf,
    ) {
        self.cancel.store(false, Ordering::SeqCst);
        let cancel = Arc::clone(&self.cancel);
        let tx = self.tx.clone();
        thread::spawn(move || {
            run_download_blocking(config, &release, &staging_dir, &cancel, &tx);
        });
    }
}

fn run_check_blocking(
    config: UpdateClientConfig,
    current_version: &str,
) -> Result<UpdateCheckReport, String> {
    let client = UpdateClient::new(config).map_err(|err| err.to_string())?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| err.to_string())?;
    rt.block_on(client.check_for_update(current_version, UpdatePlatform::WindowsX64))
        .map_err(|err| err.to_string())
}

fn run_download_blocking(
    config: UpdateClientConfig,
    release: &AvailableRelease,
    staging_dir: &Path,
    cancel: &AtomicBool,
    tx: &mpsc::Sender<UpdateWorkerEvent>,
) {
    let client = match UpdateClient::new(config) {
        Ok(client) => client,
        Err(err) => {
            let _ = tx.send(UpdateWorkerEvent::DownloadFailed(err.to_string()));
            return;
        }
    };
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            let _ = tx.send(UpdateWorkerEvent::DownloadFailed(err.to_string()));
            return;
        }
    };
    let res = rt.block_on(
        client.download_and_verify(release, staging_dir, cancel, |progress| {
            let _ = tx.send(UpdateWorkerEvent::DownloadProgress(progress));
        }),
    );
    match res {
        Ok(verified) => {
            let _ = tx.send(UpdateWorkerEvent::DownloadVerified(verified));
        }
        Err(UpdateClientError::Cancelled) => {
            let _ = tx.send(UpdateWorkerEvent::DownloadCancelled);
        }
        Err(err) => {
            let _ = tx.send(UpdateWorkerEvent::DownloadFailed(err.to_string()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch_dir(label: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "zeex-win-updater-{label}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn portable_exe_swap_replaces_binary_rolls_back_on_error_and_cleans_up()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = scratch_dir("swap")?;
        let current = dir.join("ZeEx.exe");
        let staging = staging_dir_for(&current);
        fs::create_dir_all(&staging)?;
        let staged = staging.join("ZeEx-0.2.0-windows-x64.exe");

        fs::write(&current, b"MZ-old-portable-binary")?;
        fs::write(&staged, b"MZ-new-portable-binary")?;

        let outcome = apply_portable_exe_swap(&current, &staged)?;
        assert_eq!(fs::read(&outcome.updated_exe)?, b"MZ-new-portable-binary");
        assert_eq!(fs::read(&outcome.backup_exe)?, b"MZ-old-portable-binary");

        let bad_staged = staging.join("corrupt.exe");
        fs::write(&bad_staged, b"not-a-pe")?;
        assert!(apply_portable_exe_swap(&current, &bad_staged).is_err());
        assert_eq!(fs::read(&current)?, b"MZ-new-portable-binary");

        let rollback_candidate = staging.join("rollback.exe");
        fs::write(&rollback_candidate, b"MZ-rollback-candidate")?;
        let rollback_err = apply_portable_exe_swap_with(&current, &rollback_candidate, |_, _| {
            Err(String::from("simulated placement failure"))
        });
        assert!(
            rollback_err
                .as_ref()
                .is_err_and(|msg| msg.contains("restored original executable"))
        );
        assert_eq!(fs::read(&current)?, b"MZ-new-portable-binary");
        assert!(!outcome.backup_exe.exists());

        cleanup_stale_update_artifacts(&current);
        assert!(!staging.exists());

        assert!(relaunch_updated_exe(&dir.join("missing-binary.exe")).is_err());

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn update_worker_reports_check_and_download_events() -> Result<(), Box<dyn std::error::Error>> {
        let worker = UpdateWorker::new();
        worker.start_check(
            UpdateClientConfig {
                releases_url: String::from("http://127.0.0.1:1/unreachable"),
                allow_local_http: true,
                max_redirects: 1,
            },
            String::from("0.1.0"),
        );
        let event = worker.rx.recv_timeout(std::time::Duration::from_secs(5))?;
        assert!(matches!(
            event,
            UpdateWorkerEvent::CheckFinished(ref boxed) if boxed.is_err()
        ));

        let dir = scratch_dir("worker-dl")?;
        let dummy = zeex_core::AvailableRelease {
            version: String::from("0.2.0"),
            tag_name: String::from("v0.2.0"),
            published_at: None,
            html_url: None,
            asset: zeex_core::ReleaseAssetInfo {
                name: String::from("ZeEx-0.2.0-windows-x64.exe"),
                download_url: String::from("http://127.0.0.1:1/asset.exe"),
                size_bytes: 16,
                sha256_name: String::from("ZeEx-0.2.0-windows-x64.exe.sha256"),
                sha256_url: String::from("http://127.0.0.1:1/asset.exe.sha256"),
            },
            changelog: zeex_core::StructuredChangelog::default(),
        };
        worker.start_download(
            UpdateClientConfig {
                releases_url: String::from("http://127.0.0.1:1/latest"),
                allow_local_http: true,
                max_redirects: 1,
            },
            dummy,
            dir.clone(),
        );
        let dl_event = worker.rx.recv_timeout(std::time::Duration::from_secs(5))?;
        assert!(matches!(dl_event, UpdateWorkerEvent::DownloadFailed(_)));
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
