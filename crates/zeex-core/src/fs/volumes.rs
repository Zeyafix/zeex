use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contracts::ZeexError;
use crate::fs::metadata::cmp_case_insensitive_then_exact;
use crate::fs::path::StorageRoot;

pub const PRIMARY_VOLUME_ID: &str = "primary";
pub const DEFAULT_PRIMARY_VOLUME_LABEL: &str = "Internal storage";
const MAX_VOLUME_ID_LEN: usize = 128;

#[must_use]
pub fn default_primary_volume_label() -> String {
    String::from(DEFAULT_PRIMARY_VOLUME_LABEL)
}

#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub struct VolumeId(String);

impl VolumeId {
    pub fn new(value: impl Into<String>) -> Result<Self, ZeexError> {
        let candidate = value.into();
        Self::validate_str(&candidate)?;
        Ok(Self(candidate))
    }

    pub(crate) fn validate_str(value: &str) -> Result<(), ZeexError> {
        if value.trim().is_empty() {
            return Err(ZeexError::InvalidIdentifier {
                field: String::from("volumeId"),
                reason: String::from("identifier must not be empty"),
            });
        }
        if value.len() > MAX_VOLUME_ID_LEN {
            return Err(ZeexError::InvalidIdentifier {
                field: String::from("volumeId"),
                reason: String::from("identifier exceeds maximum length"),
            });
        }
        if !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(ZeexError::InvalidIdentifier {
                field: String::from("volumeId"),
                reason: String::from(
                    "identifier may only contain ASCII alphanumeric characters, hyphens, and underscores",
                ),
            });
        }
        Ok(())
    }

    #[must_use]
    pub fn primary() -> Self {
        Self(String::from(PRIMARY_VOLUME_ID))
    }

    #[must_use]
    pub fn is_primary_id(&self) -> bool {
        self.0 == PRIMARY_VOLUME_ID
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl Default for VolumeId {
    fn default() -> Self {
        Self::primary()
    }
}

impl fmt::Display for VolumeId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct VolumeCapacity {
    pub total_bytes: u64,
    pub free_bytes: u64,
}

impl VolumeCapacity {
    #[must_use]
    pub const fn new(total_bytes: u64, free_bytes: u64) -> Self {
        let clamped_free = if free_bytes > total_bytes {
            total_bytes
        } else {
            free_bytes
        };
        Self {
            total_bytes,
            free_bytes: clamped_free,
        }
    }

    #[must_use]
    pub const fn used_bytes(self) -> u64 {
        self.total_bytes.saturating_sub(self.free_bytes)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StorageVolumeInfo {
    pub volume_id: VolumeId,
    pub label: String,
    pub is_primary: bool,
    pub removable: bool,
    pub readonly: bool,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountedVolumeSpec {
    pub volume_id: VolumeId,
    pub label: String,
    pub root_path: PathBuf,
    pub is_primary: bool,
    pub removable: bool,
    pub capacity: Option<VolumeCapacity>,
}

impl MountedVolumeSpec {
    #[must_use]
    pub fn primary(root_path: impl Into<PathBuf>) -> Self {
        Self {
            volume_id: VolumeId::primary(),
            label: default_primary_volume_label(),
            root_path: root_path.into(),
            is_primary: true,
            removable: false,
            capacity: None,
        }
    }
}

#[cfg(any(target_os = "android", target_os = "linux"))]
fn query_os_capacity(root: &StorageRoot) -> Option<VolumeCapacity> {
    let stat = rustix::fs::fstatvfs(root.root_dir()).ok()?;
    let block_size = u64::try_from(stat.f_frsize).unwrap_or(0);
    let total_blocks = u64::try_from(stat.f_blocks).unwrap_or(0);
    let avail_blocks = u64::try_from(stat.f_bavail).unwrap_or(0);
    let total_bytes = total_blocks.saturating_mul(block_size);
    let free_bytes = avail_blocks.saturating_mul(block_size);
    Some(VolumeCapacity::new(total_bytes, free_bytes))
}

#[cfg(not(any(target_os = "android", target_os = "linux")))]
const fn query_os_capacity(_root: &StorageRoot) -> Option<VolumeCapacity> {
    None
}

#[derive(Debug, Clone)]
pub(crate) struct MountedVolume {
    pub(crate) id: VolumeId,
    pub(crate) label: String,
    pub(crate) root: StorageRoot,
    pub(crate) is_primary: bool,
    pub(crate) removable: bool,
    pub(crate) capacity_override: Option<VolumeCapacity>,
}

impl MountedVolume {
    pub(crate) fn info(&self) -> StorageVolumeInfo {
        let capacity = self
            .capacity_override
            .or_else(|| query_os_capacity(&self.root))
            .unwrap_or_default();
        let clamped = VolumeCapacity::new(capacity.total_bytes, capacity.free_bytes);
        StorageVolumeInfo {
            volume_id: self.id.clone(),
            label: self.label.clone(),
            is_primary: self.is_primary,
            removable: self.removable,
            readonly: self.root.is_path_read_only(""),
            total_bytes: clamped.total_bytes,
            used_bytes: clamped.used_bytes(),
            free_bytes: clamped.free_bytes,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeSyncDiff {
    pub removed_ids: Vec<VolumeId>,
    pub changed: bool,
}

#[derive(Debug, Clone)]
pub struct VolumeRegistry {
    primary: MountedVolume,
    secondary: BTreeMap<VolumeId, MountedVolume>,
}

fn normalize_label(raw: &str, id: &VolumeId, is_primary: bool) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        if is_primary {
            default_primary_volume_label()
        } else {
            id.as_str().to_owned()
        }
    } else {
        trimmed.to_owned()
    }
}

impl VolumeRegistry {
    #[must_use]
    pub fn single_root(root: StorageRoot) -> Self {
        Self {
            primary: MountedVolume {
                id: VolumeId::primary(),
                label: default_primary_volume_label(),
                root,
                is_primary: true,
                removable: false,
                capacity_override: None,
            },
            secondary: BTreeMap::new(),
        }
    }

    pub fn from_specs(specs: Vec<MountedVolumeSpec>) -> Result<Self, ZeexError> {
        if specs.is_empty() {
            return Err(ZeexError::InvalidIdentifier {
                field: String::from("volumes"),
                reason: String::from("at least one mounted storage volume is required"),
            });
        }
        let mut seen = BTreeSet::new();
        let mut parsed = Vec::with_capacity(specs.len());
        let mut chosen_primary_index: Option<usize> = None;
        for (index, spec) in specs.into_iter().enumerate() {
            VolumeId::validate_str(spec.volume_id.as_str())?;
            if !seen.insert(spec.volume_id.clone()) {
                return Err(ZeexError::AlreadyExists {
                    path: spec.volume_id.to_string(),
                });
            }
            let root = StorageRoot::new(&spec.root_path)?;
            if spec.is_primary && chosen_primary_index.is_none() {
                chosen_primary_index = Some(index);
            }
            let label = normalize_label(&spec.label, &spec.volume_id, spec.is_primary);
            parsed.push(MountedVolume {
                id: spec.volume_id,
                label,
                root,
                is_primary: spec.is_primary,
                removable: spec.removable,
                capacity_override: spec.capacity,
            });
        }
        let primary_index = chosen_primary_index.unwrap_or(0);
        let mut primary = parsed.remove(primary_index);
        primary.is_primary = true;
        let mut secondary = BTreeMap::new();
        for mut volume in parsed {
            volume.is_primary = false;
            secondary.insert(volume.id.clone(), volume);
        }
        Ok(Self { primary, secondary })
    }

    #[must_use]
    pub const fn primary_id(&self) -> &VolumeId {
        &self.primary.id
    }

    #[must_use]
    pub const fn primary_root(&self) -> &StorageRoot {
        &self.primary.root
    }

    #[must_use]
    pub fn persisted_volume_id(&self, volume_id: &VolumeId) -> Option<VolumeId> {
        if *volume_id == self.primary.id {
            None
        } else {
            Some(volume_id.clone())
        }
    }

    #[must_use]
    pub fn resolve_volume_id(&self, volume_id: Option<&VolumeId>) -> VolumeId {
        volume_id
            .cloned()
            .unwrap_or_else(|| self.primary.id.clone())
    }

    fn get_volume(&self, volume_id: &VolumeId) -> Option<&MountedVolume> {
        if self.primary.id == *volume_id {
            Some(&self.primary)
        } else {
            self.secondary.get(volume_id)
        }
    }

    pub fn require_root(&self, volume_id: &VolumeId) -> Result<&StorageRoot, ZeexError> {
        self.get_volume(volume_id)
            .map(|volume| &volume.root)
            .ok_or_else(|| ZeexError::NotFound {
                path: volume_id.to_string(),
            })
    }

    #[must_use]
    pub fn label_for(&self, volume_id: &VolumeId) -> String {
        self.get_volume(volume_id)
            .map_or_else(|| volume_id.as_str().to_owned(), |v| v.label.clone())
    }

    #[must_use]
    pub fn contains(&self, volume_id: &VolumeId) -> bool {
        self.get_volume(volume_id).is_some()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        1 + self.secondary.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        false
    }

    #[must_use]
    pub fn volume_ids(&self) -> Vec<VolumeId> {
        self.list_infos()
            .into_iter()
            .map(|info| info.volume_id)
            .collect()
    }

    #[must_use]
    pub fn find_by_root(&self, root: &StorageRoot) -> Option<&VolumeId> {
        if &self.primary.root == root {
            return Some(&self.primary.id);
        }
        self.secondary
            .iter()
            .find(|(_, volume)| &volume.root == root)
            .map(|(id, _)| id)
    }

    #[must_use]
    pub fn list_infos(&self) -> Vec<StorageVolumeInfo> {
        let mut infos = Vec::with_capacity(self.len());
        infos.push(self.primary.info());
        infos.extend(self.secondary.values().map(MountedVolume::info));
        infos.sort_by(|left, right| {
            right
                .is_primary
                .cmp(&left.is_primary)
                .then_with(|| cmp_case_insensitive_then_exact(&left.label, &right.label))
                .then_with(|| left.volume_id.cmp(&right.volume_id))
        });
        infos
    }

    pub fn sync_specs(
        &mut self,
        specs: Vec<MountedVolumeSpec>,
    ) -> Result<VolumeSyncDiff, ZeexError> {
        let next = Self::from_specs(specs)?;
        let prev_infos = self.list_infos();
        let next_ids: BTreeSet<VolumeId> = std::iter::once(next.primary.id.clone())
            .chain(next.secondary.keys().cloned())
            .collect();
        let removed_ids: Vec<VolumeId> = std::iter::once(&self.primary.id)
            .chain(self.secondary.keys())
            .filter(|id| !next_ids.contains(*id))
            .cloned()
            .collect();
        let next_infos = next.list_infos();
        let changed = !removed_ids.is_empty() || prev_infos != next_infos;
        self.primary = next.primary;
        self.secondary = next.secondary;
        Ok(VolumeSyncDiff {
            removed_ids,
            changed,
        })
    }
}
