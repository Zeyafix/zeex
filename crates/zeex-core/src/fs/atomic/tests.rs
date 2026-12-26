use std::env;
use std::error::Error;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::cleanup::ScopedBeforeOrphanLockUnlinkHookGuard;
use super::publish::TEXT_SAVE_LOCK_REPORTED_PATH;
use super::staging::{
    ScopedAfterStageLockCreatedHookGuard, ScopedBeforeStagingCoordLockHookGuard,
    staging_lock_file_name,
};
use crate::contracts::ZeexError;
use crate::fs::confined::sync_dir_handle;
use crate::fs::lock::FileLock;
use crate::fs::path::StorageRoot;
use crate::fs::{INTERNAL_TEMP_DIR_NAME, STAGING_COORD_LOCK_FILE_NAME, TEXT_SAVE_LOCK_FILE_NAME};

type TestResult = Result<(), Box<dyn Error>>;
static ATOMIC_UNIT_SEQ: AtomicU64 = AtomicU64::new(0);
const ENV_STAGE_CHILD_ROOT: &str = "ZEEX_TEST_CROSS_PROC_STAGE_ROOT";
const ENV_STAGE_CHILD_READY: &str = "ZEEX_TEST_CROSS_PROC_STAGE_READY";
const ENV_STAGE_CHILD_RELEASE: &str = "ZEEX_TEST_CROSS_PROC_STAGE_RELEASE";
const ENV_HANDOFF_ROOT: &str = "ZEEX_TEST_HANDOFF_ROOT";
const ENV_HANDOFF_INIT: &str = "ZEEX_TEST_HANDOFF_INIT";
const ENV_HANDOFF_GO: &str = "ZEEX_TEST_HANDOFF_GO";
const ENV_HANDOFF_ENTERING: &str = "ZEEX_TEST_HANDOFF_ENTERING";
const ENV_HANDOFF_PAUSED: &str = "ZEEX_TEST_HANDOFF_PAUSED";
const ENV_HANDOFF_RESUME: &str = "ZEEX_TEST_HANDOFF_RESUME";
const ENV_HANDOFF_DONE: &str = "ZEEX_TEST_HANDOFF_DONE";
const ENV_HANDOFF_PUBLISH: &str = "ZEEX_TEST_HANDOFF_PUBLISH";

struct AtomicUnitTempDir {
    path: PathBuf,
}

impl AtomicUnitTempDir {
    fn create(label: &str) -> Result<Self, Box<dyn Error>> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let seq = ATOMIC_UNIT_SEQ.fetch_add(1, Ordering::Relaxed);
        let temp = if cfg!(target_os = "android") {
            PathBuf::from("temp")
        } else {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../temp")
        };
        let path = temp.join(format!(
            "zeex-atomic-unit-{label}-{}-{nanos}-{seq}",
            process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for AtomicUnitTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn count_non_coord_temp_entries(dir: &Path) -> Result<usize, Box<dyn Error>> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut count = 0_usize;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() == STAGING_COORD_LOCK_FILE_NAME {
            continue;
        }
        count = count.saturating_add(1);
    }
    Ok(count)
}

fn write_signal_file(path: &Path, content: &str) -> Result<(), Box<dyn Error>> {
    let tmp_path = path.with_extension(format!("tmp-{}", process::id()));
    fs::write(&tmp_path, content.as_bytes())?;
    fs::rename(&tmp_path, path)?;
    Ok(())
}

fn wait_for_file(path: &Path, timeout: Duration) -> Result<(), Box<dyn Error>> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.is_file() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err(format!("timed out waiting for signal file {}", path.display()).into())
}

fn wait_for_signal_with_child(
    child: &mut Child,
    signal_path: &Path,
    label: &str,
    timeout: Duration,
) -> Result<(), Box<dyn Error>> {
    let deadline = Instant::now() + timeout;
    while !signal_path.is_file() {
        if let Some(status) = child.try_wait()? {
            return Err(format!("{label} exited early with {status}").into());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("timed out waiting for {label} signal").into());
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

fn wait_child_success(child: Child, label: &str) -> Result<(), Box<dyn Error>> {
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(format!(
            "{label} failed with {}: stdout={}, stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(())
}

fn spawn_unit_helper(test_name: &str, envs: &[(&str, &Path)]) -> Result<Child, Box<dyn Error>> {
    let current_exe = env::current_exe()?;
    let mut command = Command::new(current_exe);
    command
        .arg("--exact")
        .arg(test_name)
        .arg("--nocapture")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in envs {
        command.env(key, value);
    }
    Ok(command.spawn()?)
}

#[test]
fn cross_process_staging_lock_child_helper() -> TestResult {
    let Some(root_raw) = env::var_os(ENV_STAGE_CHILD_ROOT) else {
        return Ok(());
    };
    let ready_path = PathBuf::from(
        env::var_os(ENV_STAGE_CHILD_READY).ok_or("missing stage child ready file env")?,
    );
    let release_path = PathBuf::from(
        env::var_os(ENV_STAGE_CHILD_RELEASE).ok_or("missing stage child release file env")?,
    );

    let root = StorageRoot::new(PathBuf::from(root_raw))?;
    let mut transfer = root.stage_new_file("download.bin")?;
    transfer.append(b"partial download")?;
    let stage_guard = root.create_unique_staging_dir()?;
    let stage_dir = stage_guard.open_dir()?;
    stage_dir.create_dir("nested")?;
    let nested_dir = stage_dir.open_dir("nested")?;
    let mut payload = nested_dir.create("payload.bin")?;
    payload.write_all(b"cross-process-staged-bytes")?;
    payload.sync_all()?;
    drop(payload);
    drop(nested_dir);
    drop(stage_dir);

    write_signal_file(&ready_path, stage_guard.dir_name())?;

    wait_for_file(&release_path, Duration::from_secs(15))?;
    std::mem::forget(transfer);
    std::mem::forget(stage_guard);
    Ok(())
}

#[test]
fn cross_process_staging_lock_protects_live_stage_and_cleans_after_owner_exits() -> TestResult {
    let temp = AtomicUnitTempDir::create("cross-proc-staging-lock")?;
    let storage_dir = temp.path().join("storage");
    fs::create_dir_all(&storage_dir)?;
    let ready_file = temp.path().join("stage-ready.txt");
    let release_file = temp.path().join("stage-release.txt");

    let mut child = spawn_unit_helper(
        "fs::atomic::tests::cross_process_staging_lock_child_helper",
        &[
            (ENV_STAGE_CHILD_ROOT, &storage_dir),
            (ENV_STAGE_CHILD_READY, &ready_file),
            (ENV_STAGE_CHILD_RELEASE, &release_file),
        ],
    )?;

    wait_for_signal_with_child(
        &mut child,
        &ready_file,
        "stage child",
        Duration::from_secs(15),
    )?;

    let stage_name = fs::read_to_string(&ready_file)?;
    let stage_abs = storage_dir.join(INTERNAL_TEMP_DIR_NAME).join(&stage_name);
    let stage_lock_abs = storage_dir
        .join(INTERNAL_TEMP_DIR_NAME)
        .join(staging_lock_file_name(&stage_name));
    assert!(stage_abs.join("nested").join("payload.bin").is_file());
    assert!(stage_lock_abs.is_file());

    let other_root = StorageRoot::new(&storage_dir)?;
    assert_eq!(other_root.cleanup_stale_staging()?, 0);
    assert_eq!(
        count_non_coord_temp_entries(&other_root.internal_temp_dir())?,
        4
    );
    assert_eq!(
        fs::read(stage_abs.join("nested").join("payload.bin"))?,
        b"cross-process-staged-bytes"
    );
    assert!(stage_lock_abs.is_file());

    write_signal_file(&release_file, "exit-without-publishing")?;
    wait_child_success(child, "stage child")?;

    assert!(stage_abs.is_dir());
    assert!(stage_lock_abs.is_file());

    let reopened = StorageRoot::new(&storage_dir)?;
    assert_eq!(reopened.cleanup_stale_staging()?, 0);
    assert!(!storage_dir.join("download.bin").exists());
    assert!(!stage_abs.exists());
    assert!(!stage_lock_abs.exists());
    assert!(
        other_root
            .internal_temp_dir()
            .join(STAGING_COORD_LOCK_FILE_NAME)
            .is_file()
    );
    assert_eq!(
        count_non_coord_temp_entries(&other_root.internal_temp_dir())?,
        0
    );
    Ok(())
}

#[test]
fn cross_process_handoff_creator_helper() -> TestResult {
    let Some(root_raw) = env::var_os(ENV_HANDOFF_ROOT) else {
        return Ok(());
    };
    let init_path = PathBuf::from(env::var_os(ENV_HANDOFF_INIT).ok_or("missing creator init env")?);
    let go_path = PathBuf::from(env::var_os(ENV_HANDOFF_GO).ok_or("missing creator go env")?);
    let done_path = PathBuf::from(env::var_os(ENV_HANDOFF_DONE).ok_or("missing creator done env")?);
    let publish_path =
        PathBuf::from(env::var_os(ENV_HANDOFF_PUBLISH).ok_or("missing creator publish env")?);
    let entering_path = env::var_os(ENV_HANDOFF_ENTERING).map(PathBuf::from);
    let paused_path = env::var_os(ENV_HANDOFF_PAUSED).map(PathBuf::from);
    let resume_path = env::var_os(ENV_HANDOFF_RESUME).map(PathBuf::from);

    let root = StorageRoot::new(PathBuf::from(root_raw))?;
    write_signal_file(&init_path, "ready")?;
    wait_for_file(&go_path, Duration::from_secs(15))?;

    let entering_guard = entering_path.map(|signal_path| {
        ScopedBeforeStagingCoordLockHookGuard::install(move || {
            let _ = write_signal_file(&signal_path, "entering");
        })
    });
    let pause_guard = match (paused_path, resume_path) {
        (Some(pause_signal), Some(resume_signal)) => Some(
            ScopedAfterStageLockCreatedHookGuard::install(move |dir_name| {
                let _ = write_signal_file(&pause_signal, dir_name);
                let _ = wait_for_file(&resume_signal, Duration::from_secs(15));
            }),
        ),
        _ => None,
    };

    let mut stage_guard = root.create_unique_staging_dir()?;
    drop(pause_guard);
    drop(entering_guard);

    let stage_dir = stage_guard.open_dir()?;
    stage_dir.create_dir("nested")?;
    let nested_dir = stage_dir.open_dir("nested")?;
    let mut payload = nested_dir.create("payload.bin")?;
    payload.write_all(b"handoff-protected-payload")?;
    payload.flush()?;
    payload.sync_all()?;
    drop(payload);
    sync_dir_handle(&nested_dir, "published_dir/nested")?;
    drop(nested_dir);
    sync_dir_handle(&stage_dir, "published_dir")?;
    drop(stage_dir);

    write_signal_file(&done_path, stage_guard.dir_name())?;
    wait_for_file(&publish_path, Duration::from_secs(15))?;

    let verify_dir = stage_guard.open_dir()?;
    let verify_nested = verify_dir.open_dir("nested")?;
    let mut verify_file = verify_nested.open("payload.bin")?;
    let mut verify_bytes = Vec::new();
    verify_file.read_to_end(&mut verify_bytes)?;
    assert_eq!(verify_bytes, b"handoff-protected-payload");
    drop(verify_file);
    drop(verify_nested);
    drop(verify_dir);

    stage_guard
        .temp_dir()
        .rename(stage_guard.dir_name(), root.root_dir(), "published_dir")?;
    stage_guard.disarm();
    sync_dir_handle(root.root_dir(), "published_dir")?;
    sync_dir_handle(stage_guard.temp_dir(), INTERNAL_TEMP_DIR_NAME)?;
    drop(stage_guard);
    Ok(())
}

#[test]
fn cross_process_handoff_cleaner_helper() -> TestResult {
    let Some(root_raw) = env::var_os(ENV_HANDOFF_ROOT) else {
        return Ok(());
    };
    let init_path = PathBuf::from(env::var_os(ENV_HANDOFF_INIT).ok_or("missing cleaner init env")?);
    let go_path = PathBuf::from(env::var_os(ENV_HANDOFF_GO).ok_or("missing cleaner go env")?);
    let done_path = PathBuf::from(env::var_os(ENV_HANDOFF_DONE).ok_or("missing cleaner done env")?);
    let entering_path = env::var_os(ENV_HANDOFF_ENTERING).map(PathBuf::from);
    let paused_path = env::var_os(ENV_HANDOFF_PAUSED).map(PathBuf::from);
    let resume_path = env::var_os(ENV_HANDOFF_RESUME).map(PathBuf::from);

    let root = StorageRoot::new(PathBuf::from(root_raw))?;
    write_signal_file(&init_path, "ready")?;
    wait_for_file(&go_path, Duration::from_secs(15))?;

    let entering_guard = entering_path.map(|signal_path| {
        ScopedBeforeStagingCoordLockHookGuard::install(move || {
            let _ = write_signal_file(&signal_path, "entering");
        })
    });
    let pause_guard = match (paused_path, resume_path) {
        (Some(pause_signal), Some(resume_signal)) => Some(
            ScopedBeforeOrphanLockUnlinkHookGuard::install(move |lock_name| {
                let _ = write_signal_file(&pause_signal, lock_name);
                let _ = wait_for_file(&resume_signal, Duration::from_secs(15));
            }),
        ),
        _ => None,
    };

    let removed = root.cleanup_stale_staging()?;
    drop(pause_guard);
    drop(entering_guard);
    write_signal_file(&done_path, &removed.to_string())?;
    Ok(())
}

#[test]
fn cross_process_handoff_verify_cleaner_helper() -> TestResult {
    let Some(root_raw) = env::var_os(ENV_HANDOFF_ROOT) else {
        return Ok(());
    };
    let root = StorageRoot::new(PathBuf::from(root_raw))?;
    assert_eq!(root.cleanup_stale_staging()?, 0);
    Ok(())
}

fn verify_cleaner_c_and_finish_publish(
    storage_dir: &Path,
    stage_name: &str,
    publish_signal: &Path,
    creator_a: Child,
) -> TestResult {
    let internal_temp = storage_dir.join(INTERNAL_TEMP_DIR_NAME);
    let stage_abs = internal_temp.join(stage_name);
    let stage_lock_abs = internal_temp.join(staging_lock_file_name(stage_name));
    assert!(stage_lock_abs.is_file());
    assert_eq!(
        fs::read(stage_abs.join("nested").join("payload.bin"))?,
        b"handoff-protected-payload"
    );

    let cleaner_c = spawn_unit_helper(
        "fs::atomic::tests::cross_process_handoff_verify_cleaner_helper",
        &[(ENV_HANDOFF_ROOT, storage_dir)],
    )?;
    wait_child_success(cleaner_c, "cleaner C")?;

    assert!(stage_lock_abs.is_file());
    assert_eq!(
        fs::read(stage_abs.join("nested").join("payload.bin"))?,
        b"handoff-protected-payload"
    );

    write_signal_file(publish_signal, "publish")?;
    wait_child_success(creator_a, "creator A")?;

    assert_eq!(
        fs::read(
            storage_dir
                .join("published_dir")
                .join("nested")
                .join("payload.bin")
        )?,
        b"handoff-protected-payload"
    );
    assert!(!stage_abs.exists());
    assert!(!stage_lock_abs.exists());
    assert!(internal_temp.join(STAGING_COORD_LOCK_FILE_NAME).is_file());
    assert_eq!(count_non_coord_temp_entries(&internal_temp)?, 0);
    Ok(())
}

#[test]
fn cross_process_creator_lock_handoff_prevents_cleaner_unlink_and_preserves_live_publish()
-> TestResult {
    let temp = AtomicUnitTempDir::create("cross-proc-creator-handoff")?;
    let storage_dir = temp.path().join("storage");
    fs::create_dir_all(&storage_dir)?;
    let timeout = Duration::from_secs(15);

    let a_init = temp.path().join("a-init.txt");
    let a_go = temp.path().join("a-go.txt");
    let a_paused = temp.path().join("a-lock-created.txt");
    let a_resume = temp.path().join("a-resume.txt");
    let a_staged = temp.path().join("a-staged.txt");
    let a_publish = temp.path().join("a-publish.txt");
    let b_init = temp.path().join("b-init.txt");
    let b_go = temp.path().join("b-go.txt");
    let b_entering = temp.path().join("b-entering.txt");
    let b_done = temp.path().join("b-done.txt");

    let mut creator_a = spawn_unit_helper(
        "fs::atomic::tests::cross_process_handoff_creator_helper",
        &[
            (ENV_HANDOFF_ROOT, &storage_dir),
            (ENV_HANDOFF_INIT, &a_init),
            (ENV_HANDOFF_GO, &a_go),
            (ENV_HANDOFF_PAUSED, &a_paused),
            (ENV_HANDOFF_RESUME, &a_resume),
            (ENV_HANDOFF_DONE, &a_staged),
            (ENV_HANDOFF_PUBLISH, &a_publish),
        ],
    )?;
    let mut cleaner_b = spawn_unit_helper(
        "fs::atomic::tests::cross_process_handoff_cleaner_helper",
        &[
            (ENV_HANDOFF_ROOT, &storage_dir),
            (ENV_HANDOFF_INIT, &b_init),
            (ENV_HANDOFF_GO, &b_go),
            (ENV_HANDOFF_ENTERING, &b_entering),
            (ENV_HANDOFF_DONE, &b_done),
        ],
    )?;

    wait_for_signal_with_child(&mut creator_a, &a_init, "creator A", timeout)?;
    wait_for_signal_with_child(&mut cleaner_b, &b_init, "cleaner B", timeout)?;

    let internal_temp = storage_dir.join(INTERNAL_TEMP_DIR_NAME);
    fs::create_dir_all(&internal_temp)?;
    let unrelated_orphan = internal_temp.join("stage-0-unrelated-orphan.lock");
    fs::write(&unrelated_orphan, b"")?;

    write_signal_file(&a_go, "create")?;
    wait_for_signal_with_child(&mut creator_a, &a_paused, "creator A lock", timeout)?;

    let stage_name = fs::read_to_string(&a_paused)?;
    let stage_abs = internal_temp.join(&stage_name);
    let stage_lock_abs = internal_temp.join(staging_lock_file_name(&stage_name));
    assert!(stage_lock_abs.is_file());
    assert!(!stage_abs.exists());

    write_signal_file(&b_go, "clean")?;
    wait_for_signal_with_child(&mut cleaner_b, &b_entering, "cleaner B entry", timeout)?;
    assert!(!b_done.exists());
    assert!(stage_lock_abs.is_file());

    write_signal_file(&a_resume, "resume")?;
    wait_for_signal_with_child(&mut creator_a, &a_staged, "creator A staged", timeout)?;
    wait_for_signal_with_child(&mut cleaner_b, &b_done, "cleaner B done", timeout)?;
    wait_child_success(cleaner_b, "cleaner B")?;

    assert_eq!(fs::read_to_string(&b_done)?, "0");
    assert!(!unrelated_orphan.exists());
    verify_cleaner_c_and_finish_publish(&storage_dir, &stage_name, &a_publish, creator_a)
}

#[test]
fn cross_process_orphan_lock_unlink_blocks_concurrent_creator_until_retired() -> TestResult {
    let temp = AtomicUnitTempDir::create("cross-proc-orphan-unlink")?;
    let storage_dir = temp.path().join("storage");
    fs::create_dir_all(&storage_dir)?;
    let timeout = Duration::from_secs(15);

    let a_init = temp.path().join("a-init.txt");
    let a_go = temp.path().join("a-go.txt");
    let a_entering = temp.path().join("a-entering.txt");
    let a_staged = temp.path().join("a-staged.txt");
    let a_publish = temp.path().join("a-publish.txt");
    let b_init = temp.path().join("b-init.txt");
    let b_go = temp.path().join("b-go.txt");
    let b_before_unlink = temp.path().join("b-before-unlink.txt");
    let b_resume_unlink = temp.path().join("b-resume-unlink.txt");
    let b_done = temp.path().join("b-done.txt");

    let mut creator_a = spawn_unit_helper(
        "fs::atomic::tests::cross_process_handoff_creator_helper",
        &[
            (ENV_HANDOFF_ROOT, &storage_dir),
            (ENV_HANDOFF_INIT, &a_init),
            (ENV_HANDOFF_GO, &a_go),
            (ENV_HANDOFF_ENTERING, &a_entering),
            (ENV_HANDOFF_DONE, &a_staged),
            (ENV_HANDOFF_PUBLISH, &a_publish),
        ],
    )?;
    let mut cleaner_b = spawn_unit_helper(
        "fs::atomic::tests::cross_process_handoff_cleaner_helper",
        &[
            (ENV_HANDOFF_ROOT, &storage_dir),
            (ENV_HANDOFF_INIT, &b_init),
            (ENV_HANDOFF_GO, &b_go),
            (ENV_HANDOFF_PAUSED, &b_before_unlink),
            (ENV_HANDOFF_RESUME, &b_resume_unlink),
            (ENV_HANDOFF_DONE, &b_done),
        ],
    )?;

    wait_for_signal_with_child(&mut creator_a, &a_init, "creator A", timeout)?;
    wait_for_signal_with_child(&mut cleaner_b, &b_init, "cleaner B", timeout)?;

    let internal_temp = storage_dir.join(INTERNAL_TEMP_DIR_NAME);
    fs::create_dir_all(&internal_temp)?;
    let orphan_lock_name = "stage-0-orphan-window.lock";
    let orphan_lock_path = internal_temp.join(orphan_lock_name);
    fs::write(&orphan_lock_path, b"")?;

    write_signal_file(&b_go, "clean")?;
    wait_for_signal_with_child(&mut cleaner_b, &b_before_unlink, "cleaner B pause", timeout)?;
    assert_eq!(fs::read_to_string(&b_before_unlink)?, orphan_lock_name);
    assert!(orphan_lock_path.is_file());

    write_signal_file(&a_go, "create")?;
    wait_for_signal_with_child(&mut creator_a, &a_entering, "creator A entry", timeout)?;
    assert!(!a_staged.exists());
    assert!(orphan_lock_path.is_file());

    write_signal_file(&b_resume_unlink, "resume")?;
    wait_for_signal_with_child(&mut cleaner_b, &b_done, "cleaner B done", timeout)?;
    wait_child_success(cleaner_b, "cleaner B")?;
    wait_for_signal_with_child(&mut creator_a, &a_staged, "creator A staged", timeout)?;

    assert!(!orphan_lock_path.exists());
    let stage_name = fs::read_to_string(&a_staged)?;
    verify_cleaner_c_and_finish_publish(&storage_dir, &stage_name, &a_publish, creator_a)
}

#[test]
fn runtime_exclusion_survives_other_opens_and_releases_with_its_owner() -> TestResult {
    let temp = AtomicUnitTempDir::create("runtime-exclusion")?;
    let first = crate::CoreRuntime::try_open_exclusive(temp.path())?
        .ok_or("first runtime could not acquire its lock")?;
    let other = StorageRoot::new(temp.path())?;
    drop(fs::File::open(
        other.internal_temp_dir().join("local-runtime.lock"),
    )?);
    assert!(crate::CoreRuntime::try_open_exclusive(temp.path())?.is_none());
    let stage = other.create_unique_staging_dir()?;
    assert!(crate::CoreRuntime::try_open_exclusive(temp.path())?.is_none());
    drop(first);
    assert!(crate::CoreRuntime::try_open_exclusive(temp.path())?.is_some());
    assert!(stage.open_dir().is_ok());
    Ok(())
}

#[test]
fn lock_contention_and_invalid_lock_entries_are_distinct() -> TestResult {
    let temp = AtomicUnitTempDir::create("lock-contention")?;
    let root = StorageRoot::new(temp.path())?;
    let dir = root.ensure_internal_temp_dir_handle()?;
    let name = TEXT_SAVE_LOCK_FILE_NAME;
    let path = TEXT_SAVE_LOCK_REPORTED_PATH;
    let owner = FileLock::acquire(&dir, name, path)?;
    assert!(FileLock::try_acquire(&dir, name, path, false)?.is_none());
    drop(owner);
    assert!(FileLock::try_acquire(&dir, name, path, false)?.is_some());
    dir.remove_file(name)?;
    assert!(FileLock::try_acquire(&dir, name, path, false)?.is_none());
    dir.create_dir(name)?;
    assert!(matches!(
        FileLock::try_acquire(&dir, name, path, true),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        FileLock::acquire(&dir, name, path),
        Err(ZeexError::InvalidPath { .. })
    ));
    Ok(())
}

#[test]
fn staging_coord_lock_rejects_non_file_tampering() -> TestResult {
    let temp = AtomicUnitTempDir::create("staging-coord-tamper")?;
    let storage_dir = temp.path().join("storage");
    let coord_as_dir = storage_dir
        .join(INTERNAL_TEMP_DIR_NAME)
        .join(STAGING_COORD_LOCK_FILE_NAME);
    fs::create_dir_all(&coord_as_dir)?;

    let root = StorageRoot::new(&storage_dir)?;
    assert!(matches!(
        root.create_unique_staging_dir(),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        root.cleanup_stale_staging(),
        Err(ZeexError::InvalidPath { .. })
    ));
    Ok(())
}

#[test]
fn interrupted_staged_file_and_prepared_entry_drop_cleans_temp_without_publishing() -> TestResult {
    let temp = AtomicUnitTempDir::create("interrupted-stage-drop")?;
    let root = StorageRoot::new(temp.path())?;

    let mut aborted = root.stage_new_file("aborted.bin")?;
    aborted.append(b"partial-bytes")?;
    drop(aborted);
    assert!(!temp.path().join("aborted.bin").exists());
    assert_eq!(count_non_coord_temp_entries(&root.internal_temp_dir())?, 0);

    let mut prepared_aborted = root.stage_upload("prepared-aborted.bin")?;
    prepared_aborted.append(b"prepared-but-unpublished")?;
    let prepared = prepared_aborted.prepare()?;
    drop(prepared);
    assert!(!temp.path().join("prepared-aborted.bin").exists());
    assert_eq!(count_non_coord_temp_entries(&root.internal_temp_dir())?, 0);

    let mut committed = root.stage_new_file("committed.bin")?;
    committed.append(b"final-bytes")?;
    committed.prepare()?.publish_new()?;
    assert_eq!(fs::read(temp.path().join("committed.bin"))?, b"final-bytes");
    assert!(matches!(
        root.stage_new_file("committed.bin"),
        Err(ZeexError::AlreadyExists { .. })
    ));
    assert_eq!(count_non_coord_temp_entries(&root.internal_temp_dir())?, 0);
    Ok(())
}

#[test]
fn staging_dir_creation_sync_failure_rolls_back_lock_and_active_registration() -> TestResult {
    use crate::fs::confined::ScopedDirSyncFaultGuard;
    use std::io;

    let temp = AtomicUnitTempDir::create("staging-create-sync-fail")?;
    let root = StorageRoot::new(temp.path())?;
    let _ = root.ensure_internal_temp_dir_handle()?;

    let mut fail_once = true;
    let fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
        if fail_once && reported_path == INTERNAL_TEMP_DIR_NAME {
            fail_once = false;
            return Some(io::Error::other("simulated temp dir sync failure"));
        }
        None
    });

    assert!(matches!(
        root.create_unique_staging_dir(),
        Err(ZeexError::Internal { .. })
    ));
    drop(fault);

    assert_eq!(count_non_coord_temp_entries(&root.internal_temp_dir())?, 0);
    let stage = root.create_unique_staging_dir()?;
    assert!(stage.open_dir().is_ok());
    drop(stage);
    assert_eq!(root.cleanup_stale_staging()?, 0);
    assert_eq!(count_non_coord_temp_entries(&root.internal_temp_dir())?, 0);
    Ok(())
}

#[test]
fn cross_volume_move_cleans_failed_stage_and_rolls_back_overwrite_on_dest_sync_failure()
-> TestResult {
    use crate::contracts::{ConflictPolicy, ConflictResolution};
    use crate::fs::confined::ScopedDirSyncFaultGuard;
    use crate::fs::cross_volume::move_entries_across_volumes;
    use crate::trash::{ConflictActionInput, TransferItem};
    use std::io;

    let temp = AtomicUnitTempDir::create("cross-vol-stage-rollback")?;
    let source_dir = temp.path().join("source");
    let dest_dir = temp.path().join("dest");
    fs::create_dir_all(&source_dir)?;
    fs::create_dir_all(&dest_dir)?;

    let source_root = StorageRoot::new(&source_dir)?;
    let dest_root = StorageRoot::new(&dest_dir)?;

    fs::create_dir_all(source_dir.join("failed_tree/nested"))?;
    fs::write(
        source_dir.join("failed_tree/nested/data.bin"),
        b"must-stay-on-source",
    )?;
    let stage_sync_fault = ScopedDirSyncFaultGuard::install(|reported_path| {
        if reported_path == "failed_tree/nested" {
            Some(io::Error::other("simulated dest stage sync failure"))
        } else {
            None
        }
    });
    let failed_stage = move_entries_across_volumes(
        &source_root,
        &dest_root,
        &[TransferItem::new("failed_tree", "failed_tree")],
        ConflictActionInput::Prompt,
    );
    drop(stage_sync_fault);
    assert!(matches!(failed_stage, Err(ZeexError::Internal { .. })));
    assert!(!dest_dir.join("failed_tree").exists());
    assert_eq!(
        fs::read(source_dir.join("failed_tree/nested/data.bin"))?,
        b"must-stay-on-source"
    );
    assert_eq!(
        count_non_coord_temp_entries(&dest_root.internal_temp_dir())?,
        0
    );

    fs::create_dir_all(source_dir.join("bundle/sub"))?;
    fs::write(source_dir.join("bundle/sub/new.txt"), b"incoming-bundle")?;
    fs::create_dir_all(dest_dir.join("bundle"))?;
    fs::write(dest_dir.join("bundle/old.txt"), b"original-dest-bundle")?;
    let overwrite_sync_fault = ScopedDirSyncFaultGuard::install(|reported_path| {
        if reported_path == "bundle/sub" {
            Some(io::Error::other("simulated overwrite stage sync failure"))
        } else {
            None
        }
    });
    let overwrite_failed = move_entries_across_volumes(
        &source_root,
        &dest_root,
        &[TransferItem::new("bundle", "bundle")],
        ConflictActionInput::Single(ConflictResolution {
            policy: ConflictPolicy::Overwrite,
            apply_to_all: false,
        }),
    );
    drop(overwrite_sync_fault);
    assert!(matches!(overwrite_failed, Err(ZeexError::Internal { .. })));
    assert_eq!(
        fs::read(dest_dir.join("bundle/old.txt"))?,
        b"original-dest-bundle"
    );
    assert_eq!(dest_root.list_trash()?, Vec::new());
    assert_eq!(
        fs::read(source_dir.join("bundle/sub/new.txt"))?,
        b"incoming-bundle"
    );
    Ok(())
}

#[test]
fn cross_volume_move_publishes_file_and_directory_before_source_removal() -> TestResult {
    use crate::fs::confined::{ScopedDirSyncFaultGuard, ScopedRemoveEntryFaultGuard};
    use crate::fs::cross_volume::move_entries_across_volumes;
    use crate::trash::{ConflictActionInput, TransferItem};
    use std::io;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let temp = AtomicUnitTempDir::create("cross-vol-publish-order")?;
    let source_dir = temp.path().join("source");
    let dest_dir = temp.path().join("dest");
    fs::create_dir_all(&source_dir)?;
    fs::create_dir_all(&dest_dir)?;

    let source_root = StorageRoot::new(&source_dir)?;
    let dest_root = StorageRoot::new(&dest_dir)?;

    fs::write(
        source_dir.join("publish_first.bin"),
        b"file-published-bytes",
    )?;
    let observed_published_before_removal = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&observed_published_before_removal);
    let dest_file = dest_dir.join("publish_first.bin");
    let src_file = source_dir.join("publish_first.bin");
    let file_sync_fault = ScopedDirSyncFaultGuard::install(move |reported_path| {
        if reported_path == "publish_first.bin" {
            if dest_file.is_file() && src_file.is_file() {
                flag.store(true, Ordering::SeqCst);
            }
            Some(io::Error::other("simulated dest file sync failure"))
        } else {
            None
        }
    });
    let file_move_err = move_entries_across_volumes(
        &source_root,
        &dest_root,
        &[TransferItem::new("publish_first.bin", "publish_first.bin")],
        ConflictActionInput::Prompt,
    );
    drop(file_sync_fault);
    assert!(matches!(file_move_err, Err(ZeexError::Internal { .. })));
    assert!(observed_published_before_removal.load(Ordering::SeqCst));
    assert_eq!(
        fs::read(dest_dir.join("publish_first.bin"))?,
        b"file-published-bytes"
    );
    assert_eq!(
        fs::read(source_dir.join("publish_first.bin"))?,
        b"file-published-bytes"
    );

    fs::create_dir_all(source_dir.join("dir_publish_first/nested"))?;
    fs::write(
        source_dir.join("dir_publish_first/nested/item.txt"),
        b"dir-published-bytes",
    )?;
    let dir_remove_fault = ScopedRemoveEntryFaultGuard::install(|entry_name| {
        if entry_name == "item.txt" {
            Some(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "simulated source dir removal failure",
            ))
        } else {
            None
        }
    });
    let dir_move_err = move_entries_across_volumes(
        &source_root,
        &dest_root,
        &[TransferItem::new("dir_publish_first", "dir_publish_first")],
        ConflictActionInput::Prompt,
    );
    drop(dir_remove_fault);
    assert!(dir_move_err.is_err());
    assert_eq!(
        fs::read(dest_dir.join("dir_publish_first/nested/item.txt"))?,
        b"dir-published-bytes"
    );
    assert_eq!(
        fs::read(source_dir.join("dir_publish_first/nested/item.txt"))?,
        b"dir-published-bytes"
    );
    Ok(())
}
