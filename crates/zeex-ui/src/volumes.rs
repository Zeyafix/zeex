use serde::{Deserialize, Serialize};
use zeex_core::{CoreCommand, SessionAction, SessionId, StorageVolumeInfo, VolumeId};

use crate::{ActionIcon, format_byte_size};

pub const HIGH_STORAGE_USAGE_PERMILLE: u16 = 900;

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StorageVolumeView {
    pub id: VolumeId,
    pub label: String,
    pub icon: ActionIcon,
    pub is_primary: bool,
    pub removable: bool,
    pub readonly: bool,
    pub active: bool,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
    pub usage_known: bool,
    pub usage_permille: u16,
    pub usage_percent: u8,
    pub high_usage: bool,
    pub used_label: String,
    pub free_label: String,
    pub total_label: String,
    pub usage_summary: String,
    pub compact_summary: String,
    pub accessible_label: String,
}

impl StorageVolumeView {
    #[must_use]
    pub fn from_info(info: &StorageVolumeInfo, active_volume_id: &VolumeId) -> Self {
        let active = info.volume_id == *active_volume_id;
        let icon = if info.removable {
            ActionIcon::SdCard
        } else {
            ActionIcon::HardDrive
        };
        let usage_known = info.total_bytes > 0;
        let used_clamped = info.used_bytes.min(info.total_bytes);
        let free_clamped = info.free_bytes.min(info.total_bytes);
        let usage_permille = if usage_known {
            let scaled = u128::from(used_clamped)
                .saturating_mul(1000)
                .saturating_add(u128::from(info.total_bytes) / 2)
                / u128::from(info.total_bytes);
            u16::try_from(scaled.min(1000)).unwrap_or(1000)
        } else {
            0
        };
        let usage_percent = u8::try_from((u32::from(usage_permille) + 5) / 10)
            .unwrap_or(100)
            .min(100);
        let high_usage = usage_known && usage_permille >= HIGH_STORAGE_USAGE_PERMILLE;
        let used_label = format_byte_size(used_clamped);
        let free_label = format_byte_size(free_clamped);
        let total_label = format_byte_size(info.total_bytes);
        let usage_summary = if usage_known {
            format!("{used_label} used · {free_label} free of {total_label}")
        } else {
            String::from("Storage usage unavailable")
        };
        let compact_summary = if usage_known {
            format!("{free_label} free")
        } else {
            String::new()
        };
        let mut accessibility_parts = vec![info.label.clone()];
        if active {
            accessibility_parts.push(String::from("active"));
        }
        if info.removable {
            accessibility_parts.push(String::from("removable"));
        }
        if info.readonly {
            accessibility_parts.push(String::from("read-only"));
        }
        if usage_known {
            accessibility_parts.push(format!(
                "{used_label} used, {free_label} free of {total_label}"
            ));
        }
        let accessible_label = accessibility_parts.join(", ");

        Self {
            id: info.volume_id.clone(),
            label: info.label.clone(),
            icon,
            is_primary: info.is_primary,
            removable: info.removable,
            readonly: info.readonly,
            active,
            total_bytes: info.total_bytes,
            used_bytes: used_clamped,
            free_bytes: free_clamped,
            usage_known,
            usage_permille,
            usage_percent,
            high_usage,
            used_label,
            free_label,
            total_label,
            usage_summary,
            compact_summary,
            accessible_label,
        }
    }

    #[must_use]
    pub fn from_list(volumes: &[StorageVolumeInfo], active_volume_id: &VolumeId) -> Vec<Self> {
        volumes
            .iter()
            .map(|info| Self::from_info(info, active_volume_id))
            .collect()
    }
}

#[must_use]
pub fn list_volumes_command(session_id: &SessionId) -> CoreCommand {
    CoreCommand::ListVolumes {
        session_id: session_id.clone(),
    }
}

#[must_use]
pub fn switch_volume_command(session_id: &SessionId, volume_id: VolumeId) -> CoreCommand {
    CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::SwitchVolume { volume_id },
    }
}
