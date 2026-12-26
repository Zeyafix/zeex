use std::fs::File;

use crate::ZeexError;

use super::confined::is_symlink_or_reparse_point;
use super::error::map_io_error;
use super::metadata::{child_path, visible_name};
use super::{StorageRoot, is_protected_internal_path, validate_entry_name};

pub const MAX_FOLDER_PLAN_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_TRANSFER_PATH_BYTES: usize = 4096;

#[derive(Debug)]
pub struct FolderEntry {
    pub path: Box<str>,
    pub file_size: Option<u64>,
}

#[derive(Debug)]
pub struct FolderPlan {
    root: StorageRoot,
    base: String,
    entries: Vec<FolderEntry>,
    name_bytes: usize,
}

impl FolderPlan {
    #[must_use]
    pub fn entries(&self) -> &[FolderEntry] {
        &self.entries
    }

    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        self.name_bytes + self.entries.capacity() * size_of::<FolderEntry>()
    }

    pub fn open_file(&self, entry: &FolderEntry) -> Result<File, ZeexError> {
        let path = child_path(&self.base, &entry.path);
        let (file, metadata) = self.root.open_regular_file_with_metadata(&path)?;
        if Some(metadata.len()) != entry.file_size {
            return Err(ZeexError::InvalidPath {
                path,
                reason: "file size changed during transfer".into(),
            });
        }
        Ok(file.into_std())
    }

    fn add_directory(
        &mut self,
        relative: &str,
        cancelled: &impl Fn() -> bool,
    ) -> Result<(), ZeexError> {
        let child;
        let path = if relative.is_empty() {
            self.base.as_str()
        } else {
            child = child_path(&self.base, relative);
            child.as_str()
        };
        let dir = self
            .root
            .open_confined_dir_for_relative(path, "expected a folder")?;
        let start = self.entries.len();
        for item in dir.entries().map_err(|e| map_io_error(path, &e))? {
            check_cancelled(cancelled)?;
            let item = item.map_err(|e| map_io_error(path, &e))?;
            let Some(name) = visible_name(item.file_name(), path)? else {
                continue;
            };
            if self.base.is_empty() && relative.is_empty() && is_protected_internal_path(&name) {
                continue;
            }
            validate_entry_name(&name)?;
            let child = child_path(relative, &name);
            let meta = dir
                .symlink_metadata(&name)
                .map_err(|e| map_io_error(path, &e))?;
            if is_symlink_or_reparse_point(&meta) || !(meta.is_dir() || meta.is_file()) {
                return Err(ZeexError::InvalidPath {
                    path: child_path(path, &name),
                    reason: "only regular files and folders can be transferred".into(),
                });
            }
            if child.len() > MAX_TRANSFER_PATH_BYTES {
                return Err(ZeexError::ResourceLimitExceeded {
                    resource: "transfer_path".into(),
                    limit_bytes: MAX_TRANSFER_PATH_BYTES as u64,
                    reason: "folder entry path is too long".into(),
                });
            }
            if self.entries.len() == self.entries.capacity() {
                self.entries
                    .reserve_exact(self.entries.len().clamp(64, 4096));
            }
            self.name_bytes += child.len() + 2 * size_of::<usize>();
            if self.memory_bytes() > MAX_FOLDER_PLAN_BYTES {
                return Err(ZeexError::ResourceLimitExceeded {
                    resource: "folder_plan".into(),
                    limit_bytes: MAX_FOLDER_PLAN_BYTES as u64,
                    reason: "folder exceeds the transfer metadata budget".into(),
                });
            }
            self.entries.push(FolderEntry {
                path: child.into_boxed_str(),
                file_size: meta.is_file().then(|| meta.len()),
            });
        }
        if let Some(children) = self.entries.get_mut(start..) {
            children.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        }
        Ok(())
    }
}

fn check_cancelled(cancelled: &impl Fn() -> bool) -> Result<(), ZeexError> {
    if cancelled() {
        return Err(ZeexError::Internal {
            detail: "folder transfer cancelled".into(),
        });
    }
    Ok(())
}

impl StorageRoot {
    pub fn plan_folder(
        &self,
        path: &str,
        cancelled: impl Fn() -> bool,
    ) -> Result<FolderPlan, ZeexError> {
        let mut plan = FolderPlan {
            root: self.clone(),
            base: self.validate_existing_directory(path)?,
            entries: Vec::new(),
            name_bytes: path.len(),
        };
        plan.add_directory("", &cancelled)?;
        let mut index = 0;
        while let Some(entry) = plan.entries.get(index) {
            check_cancelled(&cancelled)?;
            if entry.file_size.is_none() {
                let relative = entry.path.clone();
                plan.add_directory(&relative, &cancelled)?;
            }
            index += 1;
        }
        Ok(plan)
    }
}
