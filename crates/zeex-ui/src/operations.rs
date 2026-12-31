use serde::{Deserialize, Serialize};
use zeex_core::{
    ClipboardMode, ConflictOperation, ConflictPrompt, ConflictResolution, CoreCommand,
    FolderContextAction, SelectionContextAction, SessionAction, SessionId, SessionSnapshot,
    StorageEntryKind, TrashItemId, TrashItemMetadata, TrashReason, VolumeId,
};

use crate::{ActionIcon, ClipboardView};

pub const UNDO_BANNER_TIMEOUT_MS: u64 = 5_000;

#[must_use]
pub const fn is_undo_banner_expired(elapsed_ms: u64) -> bool {
    elapsed_ms >= UNDO_BANNER_TIMEOUT_MS
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ToolbarActionId {
    CreateFile,
    CreateFolder,
    Paste,
    CancelClipboard,
    Copy,
    Cut,
    Rename,
    Delete,
    SelectAll,
    ClearSelection,
    OpenTrash,
    EditText,
    ViewText,
    EditImage,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ToolbarControl {
    pub id: ToolbarActionId,
    pub label: String,
    pub icon: ActionIcon,
    pub destructive: bool,
}

impl ToolbarControl {
    fn new(id: ToolbarActionId, label: &str, icon: ActionIcon, destructive: bool) -> Self {
        Self {
            id,
            label: label.to_owned(),
            icon,
            destructive,
        }
    }
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ToolbarGroupKind {
    Create,
    Clipboard,
    FileActions,
    Selection,
}

impl ToolbarGroupKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Create => "Create",
            Self::Clipboard => "Clipboard",
            Self::FileActions => "File actions",
            Self::Selection => "Selection",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ToolbarGroup {
    pub kind: ToolbarGroupKind,
    pub controls: Vec<ToolbarControl>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FolderToolbar {
    pub selection_mode: bool,
    #[serde(default)]
    pub readonly: bool,
    pub selected_paths: Vec<String>,
    pub clipboard_count: usize,
    pub clipboard_mode: Option<ClipboardMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard: Option<ClipboardView>,
    #[serde(default)]
    pub primary_groups: Vec<ToolbarGroup>,
    pub primary: Vec<ToolbarControl>,
    pub danger: Option<ToolbarControl>,
    pub trash: ToolbarControl,
}

fn push_non_empty_group(
    groups: &mut Vec<ToolbarGroup>,
    kind: ToolbarGroupKind,
    controls: Vec<ToolbarControl>,
) {
    if !controls.is_empty() {
        groups.push(ToolbarGroup { kind, controls });
    }
}

fn selection_groups(
    actions: &[SelectionContextAction],
    selected_count: usize,
    total_entries: u32,
) -> (Vec<ToolbarGroup>, Option<ToolbarControl>) {
    let mut file_actions = Vec::new();
    let mut danger = None;
    for action in actions {
        match action {
            SelectionContextAction::Copy => file_actions.push(ToolbarControl::new(
                ToolbarActionId::Copy,
                "Copy",
                ActionIcon::Copy,
                false,
            )),
            SelectionContextAction::Cut => file_actions.push(ToolbarControl::new(
                ToolbarActionId::Cut,
                "Cut",
                ActionIcon::Scissors,
                false,
            )),
            SelectionContextAction::Rename => file_actions.push(ToolbarControl::new(
                ToolbarActionId::Rename,
                "Rename",
                ActionIcon::Pencil,
                false,
            )),
            SelectionContextAction::Delete => {
                danger = Some(ToolbarControl::new(
                    ToolbarActionId::Delete,
                    "Delete",
                    ActionIcon::Trash,
                    true,
                ));
            }
            SelectionContextAction::EditText => file_actions.push(ToolbarControl::new(
                ToolbarActionId::EditText,
                "Edit text",
                ActionIcon::FileText,
                false,
            )),
            SelectionContextAction::ViewText => file_actions.push(ToolbarControl::new(
                ToolbarActionId::ViewText,
                "View text",
                ActionIcon::FileText,
                false,
            )),
            SelectionContextAction::EditImage => file_actions.push(ToolbarControl::new(
                ToolbarActionId::EditImage,
                "View image",
                ActionIcon::Image,
                false,
            )),
            SelectionContextAction::Open => {}
        }
    }
    let mut selection = Vec::new();
    if usize::try_from(total_entries).is_ok_and(|total| selected_count < total) {
        selection.push(ToolbarControl::new(
            ToolbarActionId::SelectAll,
            "Select all",
            ActionIcon::SelectAll,
            false,
        ));
    }
    selection.push(ToolbarControl::new(
        ToolbarActionId::ClearSelection,
        "Clear selection",
        ActionIcon::Clear,
        false,
    ));
    let mut groups = Vec::with_capacity(2);
    push_non_empty_group(&mut groups, ToolbarGroupKind::FileActions, file_actions);
    push_non_empty_group(&mut groups, ToolbarGroupKind::Selection, selection);
    (groups, danger)
}

fn folder_groups(actions: &[FolderContextAction], total_entries: u32) -> Vec<ToolbarGroup> {
    let mut create = Vec::new();
    let mut clipboard = Vec::new();
    for action in actions {
        match action {
            FolderContextAction::CreateFile => create.push(ToolbarControl::new(
                ToolbarActionId::CreateFile,
                "Create file",
                ActionIcon::FilePlus,
                false,
            )),
            FolderContextAction::CreateDirectory => create.push(ToolbarControl::new(
                ToolbarActionId::CreateFolder,
                "Create folder",
                ActionIcon::FolderPlus,
                false,
            )),
            FolderContextAction::Paste => clipboard.push(ToolbarControl::new(
                ToolbarActionId::Paste,
                "Paste",
                ActionIcon::ClipboardPaste,
                false,
            )),
            FolderContextAction::CancelClipboard => clipboard.push(ToolbarControl::new(
                ToolbarActionId::CancelClipboard,
                "Cancel clipboard",
                ActionIcon::ClipboardX,
                false,
            )),
        }
    }
    let mut selection = Vec::new();
    if total_entries > 0 {
        selection.push(ToolbarControl::new(
            ToolbarActionId::SelectAll,
            "Select all",
            ActionIcon::SelectAll,
            false,
        ));
    }
    let mut groups = Vec::with_capacity(3);
    push_non_empty_group(&mut groups, ToolbarGroupKind::Create, create);
    push_non_empty_group(&mut groups, ToolbarGroupKind::Clipboard, clipboard);
    push_non_empty_group(&mut groups, ToolbarGroupKind::Selection, selection);
    groups
}

impl FolderToolbar {
    #[must_use]
    pub fn from_session(session: &SessionSnapshot, total_entries: u32) -> Option<Self> {
        let tab = session.active_tab()?;
        let selected_paths = tab.selection.selected_paths.clone();
        let selection_mode = !selected_paths.is_empty();
        let clipboard = ClipboardView::from_session(session);
        let (clipboard_count, clipboard_mode) = clipboard
            .as_ref()
            .map_or((0, None), |view| (view.count, Some(view.mode)));

        let (primary_groups, danger) = if selection_mode {
            selection_groups(
                &session.context_actions.selection_actions,
                selected_paths.len(),
                total_entries,
            )
        } else {
            (
                folder_groups(&session.context_actions.folder_actions, total_entries),
                None,
            )
        };
        let primary = primary_groups
            .iter()
            .flat_map(|group| group.controls.iter().cloned())
            .collect();

        Some(Self {
            selection_mode,
            readonly: tab.readonly,
            selected_paths,
            clipboard_count,
            clipboard_mode,
            clipboard,
            primary_groups,
            primary,
            danger,
            trash: ToolbarControl::new(
                ToolbarActionId::OpenTrash,
                "Trash",
                ActionIcon::Trash,
                false,
            ),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConflictDialogView {
    pub title: String,
    pub message: String,
    pub destination: String,
    pub suggested_rename: Option<String>,
    pub remaining_items: u64,
}

impl ConflictDialogView {
    #[must_use]
    pub fn from_core(prompt: &ConflictPrompt, remaining_items: u64) -> Self {
        let operation = match prompt.operation {
            ConflictOperation::Copy => "copy",
            ConflictOperation::Move => "move",
            ConflictOperation::Restore => "restore",
        };
        let target_name = entry_name(&prompt.destination_relative_path);
        let suggested = entry_name(&prompt.suggested_rename_relative_path);
        Self {
            title: "Name conflict".to_owned(),
            message: format!(
                "\"{target_name}\" already exists while trying to {operation} \"{}\". Choose Overwrite (moves existing to Trash), Skip, or Rename to \"{suggested}\".",
                entry_name(&prompt.source_relative_path)
            ),
            destination: prompt.destination_relative_path.clone(),
            suggested_rename: Some(suggested.to_owned()),
            remaining_items,
        }
    }

    #[must_use]
    pub fn from_upload(source: &str, destination: &str, remaining_items: u64) -> Self {
        let target_name = entry_name(destination);
        Self {
            title: "Upload name conflict".to_owned(),
            message: format!(
                "\"{target_name}\" already exists on the phone while uploading \"{}\". Choose Overwrite (moves existing to Trash), Skip, or Rename.",
                entry_name(source)
            ),
            destination: destination.to_owned(),
            suggested_rename: None,
            remaining_items,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TrashEntryView {
    pub id: TrashItemId,
    #[serde(default = "VolumeId::primary")]
    pub volume_id: VolumeId,
    pub name: String,
    pub original_path: String,
    pub folder: bool,
    pub reason_label: String,
    pub size_label: String,
    pub subtitle: String,
}

impl TrashEntryView {
    #[must_use]
    pub fn from_metadata(item: &TrashItemMetadata) -> Self {
        Self::from_metadata_with_volume_label(item, None)
    }

    #[must_use]
    pub fn from_metadata_with_volume_label(
        item: &TrashItemMetadata,
        volume_label: Option<&str>,
    ) -> Self {
        let reason_label = match item.reason {
            TrashReason::Deleted => "Deleted",
            TrashReason::OverwrittenByCopy
            | TrashReason::OverwrittenByMove
            | TrashReason::OverwrittenByRestore => "Overwritten",
        };
        let folder = item.kind == StorageEntryKind::Directory;
        let size_label = if folder {
            "Folder".to_owned()
        } else {
            format_byte_size(item.size_bytes)
        };
        let parent = parent_dir(&item.original_relative_path);
        let volume_name = volume_label.unwrap_or_else(|| {
            if item.volume_id.is_primary_id() {
                "Internal storage"
            } else {
                item.volume_id.as_str()
            }
        });
        let location = if parent.is_empty() {
            volume_name.to_owned()
        } else if item.volume_id.is_primary_id() {
            parent.to_owned()
        } else {
            format!("{volume_name} · {parent}")
        };
        let subtitle = format!("{reason_label} · {size_label} · {location}");
        Self {
            id: item.id.clone(),
            volume_id: item.volume_id.clone(),
            name: item.original_name.clone(),
            original_path: item.original_relative_path.clone(),
            folder,
            reason_label: reason_label.to_owned(),
            size_label,
            subtitle,
        }
    }
}

fn format_scaled(bytes: u64, unit: u64, suffix: &str) -> String {
    let tenths = bytes.saturating_mul(10).saturating_add(unit / 2) / unit;
    format!("{}.{} {suffix}", tenths / 10, tenths % 10)
}

#[must_use]
pub fn format_byte_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    if bytes >= GIB {
        format_scaled(bytes, GIB, "GB")
    } else if bytes >= MIB {
        format_scaled(bytes, MIB, "MB")
    } else if bytes >= KIB {
        format_scaled(bytes, KIB, "KB")
    } else {
        format!("{bytes} B")
    }
}

#[must_use]
pub fn join_child_path(parent: &str, name: &str) -> String {
    let trimmed_parent = parent.trim_matches('/');
    let trimmed_name = name.trim();
    if trimmed_parent.is_empty() {
        trimmed_name.to_owned()
    } else {
        format!("{trimmed_parent}/{trimmed_name}")
    }
}

#[must_use]
pub fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

#[must_use]
pub fn entry_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

#[must_use]
pub fn rename_selection_range(name: &str, kind: StorageEntryKind) -> (usize, usize) {
    let selected = match kind {
        StorageEntryKind::Directory | StorageEntryKind::Symlink => name,
        StorageEntryKind::File => name
            .rfind('.')
            .filter(|&dot| dot > 0 && dot + 1 < name.len())
            .and_then(|dot| name.get(..dot))
            .filter(|stem| !stem.bytes().all(|byte| byte == b'.'))
            .unwrap_or(name),
    };
    (0, selected.encode_utf16().count())
}

#[must_use]
pub fn create_file_command(session_id: &SessionId, dir: &str, name: &str) -> CoreCommand {
    CoreCommand::CreateFile {
        session_id: session_id.clone(),
        path: join_child_path(dir, name),
    }
}

#[must_use]
pub fn create_directory_command(session_id: &SessionId, dir: &str, name: &str) -> CoreCommand {
    CoreCommand::CreateDirectory {
        session_id: session_id.clone(),
        path: join_child_path(dir, name),
    }
}

#[must_use]
pub fn rename_command(session_id: &SessionId, from_path: &str, new_name: &str) -> CoreCommand {
    CoreCommand::RenameEntry {
        session_id: session_id.clone(),
        from_path: from_path.to_owned(),
        to_path: join_child_path(parent_dir(from_path), new_name),
    }
}

#[must_use]
pub fn copy_selected_command(session_id: &SessionId) -> CoreCommand {
    CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::CopySelected,
    }
}

#[must_use]
pub fn cut_selected_command(session_id: &SessionId) -> CoreCommand {
    CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::CutSelected,
    }
}

#[must_use]
pub fn paste_command(
    session_id: &SessionId,
    destination_dir: &str,
    conflict_resolution: Option<ConflictResolution>,
) -> CoreCommand {
    CoreCommand::PasteClipboard {
        session_id: session_id.clone(),
        destination_dir: destination_dir.to_owned(),
        conflict_resolution,
    }
}

#[must_use]
pub fn clear_clipboard_command(session_id: &SessionId) -> CoreCommand {
    CoreCommand::ClearClipboard {
        session_id: session_id.clone(),
    }
}

#[must_use]
pub fn move_to_trash_command(session_id: &SessionId, paths: Vec<String>) -> CoreCommand {
    CoreCommand::MoveToTrash {
        session_id: session_id.clone(),
        paths,
    }
}

#[must_use]
pub fn list_trash_command(session_id: &SessionId) -> CoreCommand {
    CoreCommand::ListTrash {
        session_id: session_id.clone(),
    }
}

#[must_use]
pub fn restore_from_trash_command(
    session_id: &SessionId,
    item_ids: Vec<TrashItemId>,
    conflict_resolution: Option<ConflictResolution>,
) -> CoreCommand {
    CoreCommand::RestoreFromTrash {
        session_id: session_id.clone(),
        item_ids,
        conflict_resolution,
    }
}

#[must_use]
pub fn delete_trash_item_command(session_id: &SessionId, item_id: TrashItemId) -> CoreCommand {
    CoreCommand::DeleteTrashItemPermanently {
        session_id: session_id.clone(),
        item_id,
    }
}

#[must_use]
pub fn empty_trash_command(session_id: &SessionId) -> CoreCommand {
    CoreCommand::EmptyTrash {
        session_id: session_id.clone(),
    }
}

#[must_use]
pub fn resolve_conflict_command(
    session_id: &SessionId,
    conflict_id: String,
    resolution: ConflictResolution,
) -> CoreCommand {
    CoreCommand::ResolveConflict {
        session_id: session_id.clone(),
        conflict_id,
        resolution,
    }
}

#[must_use]
pub fn cancel_conflict_command(session_id: &SessionId, conflict_id: String) -> CoreCommand {
    CoreCommand::CancelConflict {
        session_id: session_id.clone(),
        conflict_id,
    }
}
