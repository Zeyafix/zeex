use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::fs::{STAGING_COORD_LOCK_FILE_NAME, TEXT_SAVE_LOCK_FILE_NAME};

pub(crate) type TestResult = Result<(), Box<dyn Error>>;
static TEST_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub(crate) struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    pub(crate) fn create(name: &str) -> Result<Self, Box<dyn Error>> {
        let root = repo_root()?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let sequence = TEST_DIR_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = root.join("temp").join(format!(
            "zeex-fs-{name}-{}-{nanos}-{sequence}",
            process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn repo_root() -> Result<PathBuf, Box<dyn Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("failed to resolve workspace root")?;
    Ok(root.to_path_buf())
}

pub(crate) fn count_non_lock_temp_entries(dir: &Path) -> Result<usize, Box<dyn Error>> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut count = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == STAGING_COORD_LOCK_FILE_NAME
            || name == TEXT_SAVE_LOCK_FILE_NAME
            || name == zeex_core::TRASH_LOCK_FILE_NAME
        {
            continue;
        }
        count += 1;
    }
    Ok(count)
}

#[cfg(windows)]
pub(crate) fn create_windows_junction(
    link_path: &Path,
    target_path: &Path,
) -> Result<(), Box<dyn Error>> {
    let output = process::Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(link_path)
        .arg(target_path)
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("failed to create NTFS junction: {stderr}").into());
    }
    Ok(())
}

pub(crate) fn create_escape_dir_link(
    link_path: &Path,
    target_dir: &Path,
) -> Result<(), Box<dyn Error>> {
    #[cfg(windows)]
    {
        create_windows_junction(link_path, target_dir)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(target_dir, link_path)?;
        Ok(())
    }
}

pub(crate) struct RemoveEscapeLinkOnDrop(pub(crate) PathBuf);

impl Drop for RemoveEscapeLinkOnDrop {
    fn drop(&mut self) {
        if fs::remove_dir(&self.0).is_err() {
            let _ = fs::remove_file(&self.0);
        }
    }
}
