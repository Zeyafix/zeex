use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::{CoreCommand, CoreRuntime, SessionId};

pub(crate) type TestResult = Result<(), Box<dyn Error>>;
static RUNTIME_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    pub(crate) fn create(label: &str) -> Result<Self, Box<dyn Error>> {
        let root = repo_root()?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let seq = RUNTIME_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = root.join("temp").join(format!(
            "zeex-runtime-{label}-{}-{nanos}-{seq}",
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
    if cfg!(target_os = "android") {
        return Ok(PathBuf::from("."));
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("failed to resolve workspace root")?;
    Ok(root.to_path_buf())
}

pub(crate) fn write_file(runtime: &CoreRuntime, relative: &str, content: &[u8]) -> TestResult {
    let target = runtime.root().resolve_non_root(relative)?;
    runtime.root().atomic_write_bytes(&target, content)?;
    Ok(())
}

pub(crate) fn read_file(runtime: &CoreRuntime, relative: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let target = runtime.root().resolve_non_root(relative)?;
    Ok(fs::read(target.resolved_path())?)
}

pub(crate) fn setup_src_dst(runtime: &mut CoreRuntime, session_id: &SessionId) -> TestResult {
    for dir in ["src", "dst"] {
        runtime.execute(CoreCommand::CreateDirectory {
            session_id: session_id.clone(),
            path: String::from(dir),
        })?;
    }
    Ok(())
}
