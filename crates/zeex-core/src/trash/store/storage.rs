use std::collections::HashMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use cap_std::fs::Dir;

use crate::contracts::ZeexError;
use crate::fs::atomic::PublishMode;
use crate::fs::confined::{ensure_regular_subdir, inspect_regular_subdir, open_regular_file_read};
use crate::fs::error::map_io_error;
use crate::fs::lock::FileLock;
use crate::fs::path::StorageRoot;
use crate::fs::{INTERNAL_TRASH_DIR_NAME, STREAM_COPY_BUFFER_BYTES};
use crate::trash::types::{TrashItemId, TrashItemMetadata};

pub const TRASH_LOCK_FILE_NAME: &str = "trash.lock";
const TRASH_LOCK_REPORTED_PATH: &str = ".zeex-temp/trash.lock";
pub(super) const TRASH_ITEMS_SUBDIR: &str = "items";
pub(super) const TRASH_META_SUBDIR: &str = "meta";
const MAX_TRASH_ID_ATTEMPTS: usize = 64;
const MAX_TRASH_METADATA_BYTES: u64 = 1024 * 1024;

static TRASH_ITEM_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static TRASH_COORDINATORS: OnceLock<Mutex<HashMap<PathBuf, Weak<TrashStoreCoordinator>>>> =
    OnceLock::new();

#[derive(Debug, Default)]
pub(crate) struct TrashStoreCoordinator {
    state: Mutex<()>,
}

impl TrashStoreCoordinator {
    pub(crate) fn for_root(canonical_root: &Path) -> Arc<Self> {
        let registry = TRASH_COORDINATORS.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = match registry.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = guard.get(canonical_root).and_then(Weak::upgrade) {
            return existing;
        }
        let coordinator = Arc::new(Self::default());
        guard.insert(canonical_root.to_path_buf(), Arc::downgrade(&coordinator));
        coordinator
    }

    fn lock_state(&self) -> MutexGuard<'_, ()> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

#[derive(Debug)]
pub(super) struct TrashLockGuard<'a> {
    _lock: FileLock,
    _in_process_guard: MutexGuard<'a, ()>,
}

#[cfg(test)]
type LockHook = Box<dyn FnMut()>;

#[cfg(test)]
thread_local! {
    static BEFORE_TRASH_LOCK_HOOK: std::cell::RefCell<Option<LockHook>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
#[derive(Debug)]
pub(super) struct ScopedBeforeTrashLockHookGuard;

#[cfg(test)]
impl ScopedBeforeTrashLockHookGuard {
    pub(super) fn install<F>(hook: F) -> Self
    where
        F: FnMut() + 'static,
    {
        BEFORE_TRASH_LOCK_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(hook));
        });
        Self
    }
}

#[cfg(test)]
impl Drop for ScopedBeforeTrashLockHookGuard {
    fn drop(&mut self) {
        BEFORE_TRASH_LOCK_HOOK.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

#[cfg(test)]
fn notify_before_trash_lock() {
    BEFORE_TRASH_LOCK_HOOK.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(hook) = guard.as_mut() {
            hook();
        }
    });
}

#[derive(Debug)]
pub(super) struct TrashDirectories {
    pub(super) items_dir: Dir,
    pub(super) meta_dir: Dir,
}

impl TrashDirectories {
    pub(super) fn meta_file_name(id: &TrashItemId) -> String {
        format!("{}.json", id.as_str())
    }

    pub(super) fn item_segments(id: &TrashItemId) -> Vec<String> {
        vec![
            INTERNAL_TRASH_DIR_NAME.to_owned(),
            TRASH_ITEMS_SUBDIR.to_owned(),
            id.as_str().to_owned(),
        ]
    }
}

pub(super) fn owned_segments(segments: &[&str]) -> Vec<String> {
    segments
        .iter()
        .map(|segment| (*segment).to_owned())
        .collect()
}

pub(super) fn read_trash_metadata_file(
    meta_dir: &Dir,
    file_name: &str,
    expected_id: &str,
) -> Result<TrashItemMetadata, ZeexError> {
    let file = open_regular_file_read(meta_dir, file_name, expected_id)?;
    let mut raw_bytes = Vec::new();
    file.take(MAX_TRASH_METADATA_BYTES.saturating_add(1))
        .read_to_end(&mut raw_bytes)
        .map_err(|error| map_io_error(expected_id, &error))?;
    if u64::try_from(raw_bytes.len()).is_ok_and(|len| len > MAX_TRASH_METADATA_BYTES) {
        return Err(ZeexError::Internal {
            detail: format!("trash metadata file exceeds size limit for {expected_id}"),
        });
    }
    let metadata: TrashItemMetadata =
        serde_json::from_slice(&raw_bytes).map_err(|error| ZeexError::Internal {
            detail: format!("failed to parse trash metadata for {expected_id}: {error}"),
        })?;
    TrashItemId::validate_str(metadata.id.as_str())?;
    if metadata.id.as_str() != expected_id {
        return Err(ZeexError::Internal {
            detail: format!(
                "trash metadata identifier mismatch: expected {expected_id}, found {}",
                metadata.id
            ),
        });
    }
    Ok(metadata)
}

pub(super) fn reserve_trash_item_id(
    _lock: &TrashLockGuard<'_>,
    dirs: &TrashDirectories,
) -> Result<(TrashItemId, u64), ZeexError> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = duration.as_secs();
    let nanos = duration.subsec_nanos();
    let pid = process::id();

    for _ in 0..MAX_TRASH_ID_ATTEMPTS {
        let sequence = TRASH_ITEM_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let raw_id = format!("trash-{secs:016x}-{nanos:08x}-{sequence:016x}-{pid:08x}");
        let id = TrashItemId::new(raw_id)?;
        let item_missing = matches!(
            dirs.items_dir.symlink_metadata(id.as_str()),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        );
        let meta_file_name = TrashDirectories::meta_file_name(&id);
        let meta_missing = matches!(
            dirs.meta_dir.symlink_metadata(&meta_file_name),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        );
        if item_missing && meta_missing {
            return Ok((id, secs));
        }
    }

    Err(ZeexError::Internal {
        detail: String::from("exhausted attempts to allocate unique trash item identifier"),
    })
}

impl StorageRoot {
    pub(super) fn acquire_trash_lock(&self) -> Result<TrashLockGuard<'_>, ZeexError> {
        #[cfg(test)]
        notify_before_trash_lock();

        let in_process_guard = self.trash_coordinator().lock_state();
        let temp_dir = self.ensure_internal_temp_dir_handle()?;
        Ok(TrashLockGuard {
            _lock: FileLock::acquire(&temp_dir, TRASH_LOCK_FILE_NAME, TRASH_LOCK_REPORTED_PATH)?,
            _in_process_guard: in_process_guard,
        })
    }

    pub(super) fn ensure_trash_directories(&self) -> Result<TrashDirectories, ZeexError> {
        let trash_root = ensure_regular_subdir(
            self.root_dir(),
            INTERNAL_TRASH_DIR_NAME,
            INTERNAL_TRASH_DIR_NAME,
            "internal trash path is not a regular directory",
        )?;
        let items_reported = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_ITEMS_SUBDIR}");
        let meta_reported = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_META_SUBDIR}");
        let items_dir = ensure_regular_subdir(
            &trash_root,
            TRASH_ITEMS_SUBDIR,
            &items_reported,
            "internal trash path is not a regular directory",
        )?;
        let meta_dir = ensure_regular_subdir(
            &trash_root,
            TRASH_META_SUBDIR,
            &meta_reported,
            "internal trash path is not a regular directory",
        )?;
        Ok(TrashDirectories {
            items_dir,
            meta_dir,
        })
    }

    pub(super) fn existing_trash_directories(&self) -> Result<Option<TrashDirectories>, ZeexError> {
        let Some(trash_root) = inspect_regular_subdir(
            self.root_dir(),
            INTERNAL_TRASH_DIR_NAME,
            INTERNAL_TRASH_DIR_NAME,
            "internal trash path is not a regular directory",
        )?
        else {
            return Ok(None);
        };
        let items_reported = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_ITEMS_SUBDIR}");
        let meta_reported = format!("{INTERNAL_TRASH_DIR_NAME}/{TRASH_META_SUBDIR}");
        let Some(items_dir) = inspect_regular_subdir(
            &trash_root,
            TRASH_ITEMS_SUBDIR,
            &items_reported,
            "internal trash path is not a regular directory",
        )?
        else {
            return Ok(None);
        };
        let Some(meta_dir) = inspect_regular_subdir(
            &trash_root,
            TRASH_META_SUBDIR,
            &meta_reported,
            "internal trash path is not a regular directory",
        )?
        else {
            return Ok(None);
        };
        Ok(Some(TrashDirectories {
            items_dir,
            meta_dir,
        }))
    }

    pub(super) fn write_trash_metadata_atomically(
        &self,
        meta_dir: &Dir,
        meta_file_name: &str,
        metadata: &TrashItemMetadata,
    ) -> Result<(), ZeexError> {
        let encoded = serde_json::to_vec_pretty(metadata).map_err(|error| ZeexError::Internal {
            detail: format!("failed to serialize trash metadata: {error}"),
        })?;
        let mut cursor = encoded.as_slice();
        let mut buffer = vec![0_u8; STREAM_COPY_BUFFER_BYTES];
        let _ = self.atomic_write_into_dir(
            meta_dir,
            meta_file_name,
            metadata.id.as_str(),
            &mut cursor,
            &mut buffer,
            PublishMode::CreateNewOnly,
        )?;
        Ok(())
    }
}
