use serde::{Deserialize, Serialize};
use zeex_core::{ClipboardMode, CoreCommand, SessionId, SessionSnapshot, VolumeId};

use crate::{entry_name, parent_dir};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardEntryView {
    pub path: String,
    pub name: String,
    pub source_dir: String,
    pub location_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardView {
    pub mode: ClipboardMode,
    pub volume_id: VolumeId,
    pub volume_label: String,
    pub count: usize,
    pub summary: String,
    pub accessible_summary: String,
    pub entries: Vec<ClipboardEntryView>,
}

impl ClipboardView {
    #[must_use]
    pub fn from_session(session: &SessionSnapshot) -> Option<Self> {
        let clip = session.clipboard.as_ref().filter(|c| !c.is_empty())?;
        let primary = VolumeId::primary();
        let volume_id = clip.effective_volume_id(&primary);
        let volume_label = session
            .tabs
            .iter()
            .find(|tab| tab.volume_id == volume_id)
            .map_or_else(
                || {
                    if volume_id.is_primary_id() {
                        String::from("Internal storage")
                    } else {
                        volume_id.as_str().to_owned()
                    }
                },
                |tab| tab.volume_label.clone(),
            );
        let entries: Vec<ClipboardEntryView> = clip
            .entries
            .iter()
            .map(|path| {
                let name = entry_name(path).to_owned();
                let source_dir = parent_dir(path).to_owned();
                let location_label = if source_dir.is_empty() {
                    volume_label.clone()
                } else if volume_id.is_primary_id() {
                    source_dir.clone()
                } else {
                    format!("{volume_label} · {source_dir}")
                };
                ClipboardEntryView {
                    path: path.clone(),
                    name,
                    source_dir,
                    location_label,
                }
            })
            .collect();
        let count = entries.len();
        let mode_verb = match clip.mode {
            ClipboardMode::Copy => "Copied",
            ClipboardMode::Cut => "Cut",
        };
        let summary = format_clipboard_summary(mode_verb, &entries);
        let mode_phrase = match clip.mode {
            ClipboardMode::Copy => "copy mode",
            ClipboardMode::Cut => "cut mode",
        };
        let accessible_summary = format!("Clipboard, {mode_phrase}, {summary}. View queued items");
        Some(Self {
            mode: clip.mode,
            volume_id,
            volume_label,
            count,
            summary,
            accessible_summary,
            entries,
        })
    }

    #[must_use]
    pub fn panel_title(&self) -> String {
        let mode_label = match self.mode {
            ClipboardMode::Copy => "Copied",
            ClipboardMode::Cut => "Cut",
        };
        if self.count == 1 {
            format!("{mode_label} · 1 item")
        } else {
            format!("{mode_label} · {} items", self.count)
        }
    }
}

fn format_clipboard_summary(mode_verb: &str, entries: &[ClipboardEntryView]) -> String {
    match entries {
        [] => String::new(),
        [only] => format!("{mode_verb}: {}", only.name),
        [first, second] => format!("{mode_verb} 2 items: {}, {}", first.name, second.name),
        [first, rest @ ..] => format!(
            "{mode_verb} {} items: {} and {} more",
            entries.len(),
            first.name,
            rest.len()
        ),
    }
}

#[must_use]
pub fn get_clipboard_command(session_id: &SessionId) -> CoreCommand {
    CoreCommand::GetClipboard {
        session_id: session_id.clone(),
    }
}

#[must_use]
pub fn remove_clipboard_entry_command(session_id: &SessionId, path: &str) -> CoreCommand {
    CoreCommand::RemoveClipboardEntry {
        session_id: session_id.clone(),
        path: path.to_owned(),
    }
}
