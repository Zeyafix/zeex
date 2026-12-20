use std::fs;
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::json;
use zeex_core::{
    BackActionOutcome, ClientKind, CoreRuntime, INTERNAL_TEMP_DIR_NAME,
    LOCAL_RUNTIME_STATE_FILE_NAME, SelectionContextAction, SessionId, SessionManager, StorageRoot,
};

use crate::Result;

pub(crate) struct Scratch(pub(crate) PathBuf);

impl Scratch {
    pub(crate) fn create() -> Result<Self> {
        let temp = zeex_lint::default_repo_root().join("temp");
        fs::create_dir_all(&temp)?;
        let id = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = temp.join(format!("impact-{}-{id}", std::process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    folder: String,
    file: String,
    expected: Outcome,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Outcome {
    tabs_open: usize,
    tabs_closed: usize,
    tabs_restored: usize,
    selection_actions: Vec<SelectionContextAction>,
    back_clears_selection_first: bool,
    restored_path: String,
    cut_cancelled_without_moving_file: bool,
    back_stops_at_root: bool,
}

fn session(case: &Scenario, client: ClientKind) -> Result<Outcome> {
    let scratch = Scratch::create()?;
    let root = StorageRoot::new(&scratch.0)?;
    root.create_directory(&case.folder)?;
    root.create_file(&case.file)?;
    let id = SessionId::new("impact")?;
    let mut manager = SessionManager::new(root);
    manager.create_session(id.clone(), client)?;
    let tab = manager.open_tab(&id, &case.folder)?;
    manager.select_only(&id, &case.file)?;
    let selected = manager.session_snapshot(&id)?;
    manager.cut_selected(&id)?;
    manager.clear_clipboard(&id)?;
    let cancelled = manager.session_snapshot(&id)?.clipboard.is_none()
        && manager.root().open_file(&case.file).is_ok();
    let cleared = manager.handle_back_action(&id)? == BackActionOutcome::SelectionCleared
        && manager
            .session_snapshot(&id)?
            .active_tab()
            .is_some_and(|t| t.current_path == case.folder && t.selection.is_empty());
    let closed = manager.close_tab(&id, &tab.tab_id)?;
    let restored = manager.reopen_last_closed_tab(&id)?;
    let tabs_restored = manager.session_snapshot(&id)?.tabs.len();
    let reached_root = matches!(manager.handle_back_action(&id)?, BackActionOutcome::NavigatedUp { path } if path.is_empty())
        && manager.handle_back_action(&id)? == BackActionOutcome::AtRoot;
    Ok(Outcome {
        tabs_open: selected.tabs.len(),
        tabs_closed: closed.tabs.len(),
        tabs_restored,
        selection_actions: selected.context_actions.selection_actions,
        back_clears_selection_first: cleared,
        restored_path: restored.current_path,
        cut_cancelled_without_moving_file: cancelled,
        back_stops_at_root: reached_root,
    })
}

fn verify_pc_migration() -> Result {
    let scratch = Scratch::create()?;
    fs::create_dir(scratch.0.join("notes"))?;
    fs::write(scratch.0.join("notes/draft.txt"), b"draft")?;
    let state_dir = scratch.0.join(INTERNAL_TEMP_DIR_NAME);
    fs::create_dir(&state_dir)?;
    let path = state_dir.join(LOCAL_RUNTIME_STATE_FILE_NAME);
    let legacy = include_str!("../../tests/fixtures/sessions/pc-web-v1.json");
    fs::write(&path, legacy)?;
    let runtime = CoreRuntime::open_persisted(&scratch.0)?;
    let id = SessionId::new("pc")?;
    let snapshot = runtime.sessions().session_snapshot(&id)?;
    if snapshot.client_kind != ClientKind::PcNative {
        return Err("legacy PC session did not migrate to the native client".into());
    }
    runtime.save_persisted_state()?;
    let mut expected: serde_json::Value = serde_json::from_str(legacy)?;
    let kind = expected
        .pointer_mut("/sessions/sessions/pc/clientKind")
        .ok_or("missing PC client kind")?;
    if kind != "pc_web" {
        return Err("migration fixture must contain a legacy PC session".into());
    }
    *kind = json!("pc_native");
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    if saved != expected {
        return Err("PC migration must change only the client kind".into());
    }
    let reopened = CoreRuntime::open_persisted(&scratch.0)?;
    if reopened.sessions().session_snapshot(&id)? != snapshot {
        return Err("PC session changed after reopening migrated state".into());
    }
    Ok(())
}

fn verify_clients() -> Result {
    verify_pc_migration()?;
    let case: Scenario = serde_yaml_ng::from_str(include_str!(
        "../../tests/fixtures/sessions/back-and-restore.yaml"
    ))?;
    for client in [ClientKind::Android, ClientKind::PcNative, ClientKind::Cli] {
        let actual = session(&case, client)?;
        if actual != case.expected {
            return Err(format!(
                "{client:?} session: expected {:?}, observed {actual:?}",
                case.expected
            )
            .into());
        }
    }
    Ok(())
}

fn directory(scratch: &Scratch, count: usize) -> Result<StorageRoot> {
    let root = StorageRoot::new(&scratch.0)?;
    root.create_directory("files")?;
    for i in 0..count {
        fs::write(scratch.0.join(format!("files/{i:05}.txt")), b"zeex")?;
    }
    Ok(root)
}

pub(crate) fn exercise() -> Result<String> {
    verify_clients()?;
    let scratch = Scratch::create()?;
    let root = directory(&scratch, 128)?;
    let entries = root.list_directory("files")?;
    let payload = vec![42_u8; 1_048_593];
    fs::write(scratch.0.join("source"), &payload)?;
    let report = root.copy_entry("source", "copy")?;
    if entries.len() != 128
        || fs::read(scratch.0.join("copy"))? != payload
        || report.bytes_copied != payload.len() as u64
        || report.files_copied != 1
    {
        return Err("incomplete listing or copy".into());
    }
    Ok(serde_yaml_ng::to_string(&json!({
        "directory_128": {
            "entries_returned": entries.len(),
            "relative_path_bytes": entries.iter().map(|e| e.relative_path.len()).sum::<usize>(),
        },
        "stream_copy": {
            "configured_buffer_bytes": zeex_core::STREAM_COPY_BUFFER_BYTES,
            "files_copied": report.files_copied,
            "bytes_copied": report.bytes_copied,
        },
        "configured_limits_bytes": {
            "preview_cache": zeex_core::DEFAULT_PREVIEW_CACHE_MAX_BYTES,
            "open_text": zeex_core::MAX_OPEN_TEXT_MEMORY_BYTES,
            "png_rotation": zeex_core::MAX_PNG_ROTATION_RGBA_BYTES,
        }
    }))?)
}

#[derive(Serialize)]
struct Timing {
    samples_us: Vec<u128>,
    median_us: u128,
}

fn measure(mut run: impl FnMut() -> Result) -> Result<Timing> {
    run()?;
    let mut samples_us = Vec::new();
    for _ in 0..7 {
        let start = Instant::now();
        run()?;
        samples_us.push(start.elapsed().as_micros());
    }
    let mut sorted = samples_us.clone();
    sorted.sort_unstable();
    let median_us = *sorted.get(sorted.len() / 2).ok_or("no timing samples")?;
    Ok(Timing {
        samples_us,
        median_us,
    })
}

pub(crate) fn bench() -> Result {
    let scratch = Scratch::create()?;
    let root = directory(&scratch, 10_000)?;
    let listing = measure(|| {
        if root.list_directory("files")?.len() != 10_000 {
            return Err("incomplete directory listing".into());
        }
        Ok(())
    })?;
    let size = 8 * 1024 * 1024;
    fs::write(scratch.0.join("source"), vec![1_u8; size])?;
    let mut run = 0;
    let copy = measure(|| {
        run += 1;
        if root
            .copy_entry("source", &format!("copy-{run}"))?
            .bytes_copied
            != size as u64
        {
            return Err("incomplete copy".into());
        }
        Ok(())
    })?;
    let report = json!({
        "head": crate::revision("HEAD")?,
        "dirty": !crate::git(&["status", "--porcelain"])?.is_empty(),
        "os": std::env::consts::OS, "arch": std::env::consts::ARCH,
        "profile": "release", "warmup_runs": 1,
        "list_10000": listing, "copy_8_mib": copy,
    });
    fs::create_dir_all("temp/reports")?;
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let path = format!("temp/reports/bench-{timestamp}.json");
    let content = serde_json::to_string_pretty(&report)?;
    fs::write(&path, &content)?;
    println!("{path}\n{content}");
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn back_cut_and_reopen_have_the_same_effect_for_every_session_kind() -> super::Result {
        super::verify_clients()
    }
}
