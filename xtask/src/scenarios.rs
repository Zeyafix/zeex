use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::json;
use zeex_core::{
    BackActionOutcome, ClientKind, ClipboardMode, CoreCommand, CoreEvent, CoreRuntime,
    INTERNAL_TEMP_DIR_NAME, LOCAL_RUNTIME_STATE_FILE_NAME, SelectionContextAction, SessionAction,
    SessionId, SessionSnapshot, StorageRoot,
};

use crate::Result;
use crate::memory::current_process_memory_kib;

pub(crate) struct Scratch(pub(crate) PathBuf);

impl Scratch {
    pub(crate) fn create() -> Result<Self> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let temp = if cfg!(target_os = "android") {
            PathBuf::from("temp")
        } else {
            zeex_lint::default_repo_root().join("temp")
        };
        fs::create_dir_all(&temp)?;
        let id = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = temp.join(format!("impact-{}-{id}-{seq}", std::process::id()));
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
    back_navigates_up_with_selection: bool,
    restored_path: String,
    cut_cancelled_without_moving_file: bool,
    back_stops_at_root: bool,
}

fn session_state(
    runtime: &mut CoreRuntime,
    id: &SessionId,
    action: SessionAction,
) -> Result<SessionSnapshot> {
    let CoreEvent::SessionState { snapshot } = runtime.execute(CoreCommand::Session {
        session_id: id.clone(),
        action,
    })?
    else {
        return Err("expected session state".into());
    };
    Ok(snapshot)
}

fn session(case: &Scenario, client: ClientKind) -> Result<Outcome> {
    let scratch = Scratch::create()?;
    let root = StorageRoot::new(&scratch.0)?;
    root.create_directory(&case.folder)?;
    root.create_file(&case.file)?;
    let id = SessionId::new("impact")?;
    let mut runtime = CoreRuntime::from_storage_root(root);
    runtime.sessions_mut().create_session(id.clone(), client)?;
    let CoreEvent::TabOpened { tab_id, .. } = runtime.execute(CoreCommand::OpenTab {
        session_id: id.clone(),
        path: case.folder.clone(),
    })?
    else {
        return Err("expected opened tab".into());
    };
    let selected = session_state(
        &mut runtime,
        &id,
        SessionAction::SelectOnly {
            path: case.file.clone(),
        },
    )?;
    let cut = session_state(&mut runtime, &id, SessionAction::CutSelected)?;
    runtime.execute(CoreCommand::ClearClipboard {
        session_id: id.clone(),
    })?;
    let cancelled = cut
        .clipboard
        .is_some_and(|c| c.mode == ClipboardMode::Cut && c.entries == [case.file.as_str()])
        && session_state(&mut runtime, &id, SessionAction::GetSnapshot)?
            .clipboard
            .is_none()
        && runtime.root().open_file(&case.file).is_ok();
    let back = || CoreCommand::Session {
        session_id: id.clone(),
        action: SessionAction::Back,
    };
    let navigated_up_with_selection = matches!(runtime.execute(back())?,
        CoreEvent::BackHandled { outcome: BackActionOutcome::NavigatedUp { path }, snapshot }
        if path.is_empty()
            && snapshot.active_tab().is_some_and(|t| t.current_path.is_empty() && t.selection.is_empty()));
    let _ = session_state(
        &mut runtime,
        &id,
        SessionAction::NavigateTo {
            path: case.folder.clone(),
        },
    )?;
    runtime.execute(CoreCommand::CloseTab {
        session_id: id.clone(),
        tab_id,
    })?;
    let closed = session_state(&mut runtime, &id, SessionAction::GetSnapshot)?;
    let restored = session_state(&mut runtime, &id, SessionAction::ReopenLastClosedTab)?;
    let reached_root = matches!(runtime.execute(back())?, CoreEvent::BackHandled {
        outcome: BackActionOutcome::NavigatedUp { path }, .. } if path.is_empty())
        && matches!(
            runtime.execute(back())?,
            CoreEvent::BackHandled {
                outcome: BackActionOutcome::AtRoot,
                ..
            }
        );
    Ok(Outcome {
        tabs_open: selected.tabs.len(),
        tabs_closed: closed.tabs.len(),
        tabs_restored: restored.tabs.len(),
        selection_actions: selected.context_actions.selection_actions,
        back_navigates_up_with_selection: navigated_up_with_selection,
        restored_path: restored
            .active_tab()
            .ok_or("missing restored tab")?
            .current_path
            .clone(),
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
    crate::presentation::verify_fixtures()?;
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
    let mut runtime = CoreRuntime::from_storage_root(root);
    let id = SessionId::new("range")?;
    let tab = runtime.register_pc_session(id.clone())?.active_tab_id;
    runtime.sessions_mut().navigate_to(&id, "files")?;
    let mut revision = None;
    let mut returned = 0;
    let mut path_bytes = 0;
    let offsets = [0, 112, 32];
    for offset in offsets {
        let CoreEvent::DirectoryRangeListed { page, .. } =
            runtime.execute(CoreCommand::ListDirectoryRange {
                session_id: id.clone(),
                tab_id: tab.clone(),
                path: "files".into(),
                range: zeex_core::DirectoryRange {
                    offset,
                    limit: 16,
                    revision,
                },
            })?
        else {
            return Err("expected directory page".into());
        };
        let start = offset as usize;
        if entries.get(start..start + 16) != Some(page.entries.as_slice()) {
            return Err("range does not match complete directory".into());
        }
        revision = Some(page.revision);
        returned += page.entries.len();
        path_bytes += page
            .entries
            .iter()
            .map(|e| e.relative_path.len())
            .sum::<usize>();
    }
    let stats = runtime.sessions().directory_listing_stats();
    Ok(serde_yaml_ng::to_string(&json!({
        "directory_ranges_128": {
            "calls": offsets.len(), "rows_requested": offsets.len() * 16,
            "indexes_built": stats.indexes_built, "names_indexed": stats.names_indexed,
            "rows_materialized": stats.rows_materialized,
            "rows_returned": returned, "relative_path_bytes": path_bytes,
        },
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
            "directory_indexes": zeex_core::MAX_DIRECTORY_INDEX_BYTES,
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

#[derive(Eq, PartialEq)]
struct OrderedEntry {
    name: String,
    is_dir: bool,
}

impl Ord for OrderedEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .is_dir
            .cmp(&self.is_dir)
            .then_with(|| {
                self.name
                    .chars()
                    .flat_map(char::to_lowercase)
                    .cmp(other.name.chars().flat_map(char::to_lowercase))
            })
            .then_with(|| self.name.cmp(&other.name))
    }
}

impl PartialOrd for OrderedEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn mixed_directory(
    scratch: &Scratch,
    count: usize,
    keep_expected: usize,
) -> Result<(StorageRoot, Vec<(String, bool)>)> {
    let root = StorageRoot::new(&scratch.0)?;
    root.create_directory("files")?;
    let prefixes = [
        "alpha",
        "Report_Mix",
        "Фото",
        "Документ",
        "東京_file",
        "Äpfel",
        "äpfel",
        "straße",
    ];
    let mut heap = std::collections::BinaryHeap::with_capacity(keep_expected.saturating_add(1));
    for i in 0..count {
        let prefix = prefixes
            .get(i % prefixes.len())
            .copied()
            .ok_or("missing prefix")?;
        let is_dir = i % 20 == 0;
        let name = if is_dir {
            format!("{prefix}_{i:05}_dir")
        } else {
            format!("{prefix}_{i:05}.txt")
        };
        let target = scratch.0.join("files").join(&name);
        if is_dir {
            fs::create_dir(target)?;
        } else {
            fs::write(target, b"zeex")?;
        }
        if keep_expected > 0 {
            let item = OrderedEntry { name, is_dir };
            if heap.len() < keep_expected {
                heap.push(item);
            } else if let Some(worst) = heap.peek()
                && item < *worst
            {
                let _ = heap.pop();
                heap.push(item);
            }
        }
    }
    let expected = heap
        .into_sorted_vec()
        .into_iter()
        .map(|entry| (entry.name, entry.is_dir))
        .collect();
    Ok((root, expected))
}

pub(crate) fn bench_listing(count: usize, rows: Option<u32>, samples: u32, mixed: bool) -> Result {
    let scratch = Scratch::create()?;
    let keep_expected = rows.map_or(count, |n| n as usize).min(count);
    let (root, expected_order) = if mixed {
        let (root, expected) = mixed_directory(&scratch, count, keep_expected)?;
        (root, Some(expected))
    } else {
        (directory(&scratch, count)?, None)
    };
    let (head, dirty) = if cfg!(target_os = "android") {
        (None, None)
    } else {
        (
            Some(crate::revision("HEAD")?),
            Some(!crate::git(&["status", "--porcelain"])?.is_empty()),
        )
    };
    fs::create_dir_all("temp/reports")?;
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let kind = if mixed { "mixed" } else { "ascii" };
    for sample in 1..=samples {
        let mut report = measure_listing(root.clone(), count, rows, expected_order.as_deref())?;
        let fields = report
            .as_object_mut()
            .ok_or("missing listing measurements")?;
        fields.insert("head".into(), json!(head));
        fields.insert("dirty".into(), json!(dirty));
        fields.insert("sample".into(), json!(sample));
        fields.insert("dataset".into(), json!(kind));
        let path = format!("temp/reports/listing-{kind}-{count}-{timestamp}-{sample}.json");
        let content = serde_json::to_string_pretty(&report)?;
        fs::write(&path, &content)?;
        println!("{path}\n{content}");
    }
    Ok(())
}

fn measure_listing(
    root: StorageRoot,
    count: usize,
    rows: Option<u32>,
    expected_order: Option<&[(String, bool)]>,
) -> Result<serde_json::Value> {
    use zeex_protocol::ApiEnvelope;
    let mut runtime = CoreRuntime::from_storage_root(root);
    let session_id = SessionId::new("listing-bench")?;
    let tab_id = runtime
        .register_pc_session(session_id.clone())?
        .active_tab_id;
    runtime.sessions_mut().navigate_to(&session_id, "files")?;
    let command = if let Some(limit) = rows {
        CoreCommand::ListDirectoryRange {
            session_id,
            tab_id,
            path: "files".into(),
            range: zeex_core::DirectoryRange {
                offset: 0,
                limit,
                revision: None,
            },
        }
    } else {
        CoreCommand::ListDirectory {
            session_id,
            tab_id,
            path: "files".into(),
        }
    };
    let request_bytes = serde_json::to_vec(&command)?.len();
    let start = Instant::now();
    let event = runtime.execute(command)?;
    let listed = start.elapsed();
    let response = serde_json::to_vec(&ApiEnvelope::new(event))?;
    let encoded = start.elapsed();
    let event = serde_json::from_slice::<ApiEnvelope<CoreEvent>>(&response)?.data;
    let decoded = start.elapsed();
    let entries = match event {
        CoreEvent::DirectoryListed { entries, .. } if rows.is_none() => entries,
        CoreEvent::DirectoryRangeListed { page, .. }
            if rows.is_some() && page.total as usize == count =>
        {
            page.entries
        }
        _ => return Err("unexpected directory response".into()),
    };
    let requested = rows.map_or(count, |n| n as usize);
    let expected = requested.min(count);
    if entries.len() != expected {
        return Err("invalid listing length".into());
    }
    if let Some(order) = expected_order {
        for (actual, (expected_name, expected_dir)) in
            entries.iter().zip(order.iter().take(expected))
        {
            let actual_dir = actual.kind == zeex_core::StorageEntryKind::Directory;
            if actual.name != *expected_name || actual_dir != *expected_dir {
                return Err(format!(
                    "unexpected mixed entry: got ({}, {actual_dir}), expected ({expected_name}, {expected_dir})",
                    actual.name
                )
                .into());
            }
        }
    } else if entries.first().is_none_or(|e| e.name != "00000.txt")
        || entries
            .last()
            .is_none_or(|e| e.name != format!("{:05}.txt", expected - 1))
    {
        return Err("invalid listing".into());
    }
    let memory = current_process_memory_kib();
    let stats = runtime.sessions().directory_listing_stats();
    let phases = rows.map(|_| stats.last_read);
    Ok(json!({
        "peak_rss_kib": memory.peak_rss_kib,
        "current_rss_kib": memory.current_rss_kib,
        "os": std::env::consts::OS, "arch": std::env::consts::ARCH, "profile": "release",
        "command": if rows.is_some() { "list_directory_range" } else { "list_directory" },
        "files": count, "calls": 1, "rows_requested": requested,
        "rows_materialized": if rows.is_some() { stats.rows_materialized } else { entries.len() as u64 },
        "rows_returned": entries.len(),
        "request_json_bytes": request_bytes, "response_json_bytes": response.len(),
        "command_us": listed.as_micros(),
        "enumeration_us": phases.map(|p| p.enumeration.as_micros()),
        "sort_us": phases.map(|p| p.sort.as_micros()),
        "metadata_us": phases.map(|p| p.metadata.as_micros()),
        "serialize_us": encoded.saturating_sub(listed).as_micros(),
        "deserialize_us": decoded.saturating_sub(encoded).as_micros(),
        "first_rows_after_local_json_roundtrip_us": decoded.as_micros(),
    }))
}

fn populate_nested_tree(
    dir: &std::path::Path,
    depth: usize,
    files_per_dir: usize,
) -> Result<usize> {
    fs::create_dir_all(dir)?;
    let mut created = 0_usize;
    for index in 0..files_per_dir {
        fs::write(
            dir.join(format!("leaf_{index:02}.txt")),
            b"zeex-trash-bench",
        )?;
        created += 1;
    }
    if depth > 0 {
        for branch in 0..3 {
            created +=
                populate_nested_tree(&dir.join(format!("sub_{branch}")), depth - 1, files_per_dir)?;
        }
    }
    Ok(created)
}

fn measure_empty_trash_many_files(file_count: usize, samples: usize) -> Result<Timing> {
    let mut samples_us = Vec::with_capacity(samples);
    for _ in 0..samples {
        let scratch = Scratch::create()?;
        let root = StorageRoot::new(&scratch.0)?;
        let mut names = Vec::with_capacity(file_count);
        for index in 0..file_count {
            let name = format!("item_{index:05}.txt");
            fs::write(scratch.0.join(&name), b"zeex-trash-file")?;
            names.push(name);
        }
        let mut runtime = CoreRuntime::from_storage_root(root);
        let session_id = SessionId::new("empty-trash-bench")?;
        runtime
            .sessions_mut()
            .create_session(session_id.clone(), ClientKind::Cli)?;
        let _ = runtime.execute(CoreCommand::MoveToTrash {
            session_id: session_id.clone(),
            paths: names,
        })?;
        let start = Instant::now();
        let event = runtime.execute(CoreCommand::EmptyTrash { session_id })?;
        let elapsed = start.elapsed().as_micros();
        if !matches!(event, CoreEvent::TrashEmptied { removed_count, .. } if removed_count == file_count as u64)
        {
            return Err("unexpected empty trash count for many-files dataset".into());
        }
        samples_us.push(elapsed);
    }
    let mut sorted = samples_us.clone();
    sorted.sort_unstable();
    let median_us = *sorted.get(sorted.len() / 2).ok_or("no timing samples")?;
    Ok(Timing {
        samples_us,
        median_us,
    })
}

fn measure_empty_trash_nested_trees(tree_count: usize, samples: usize) -> Result<(Timing, usize)> {
    let mut samples_us = Vec::with_capacity(samples);
    let mut files_per_run = 0_usize;
    for _ in 0..samples {
        let scratch = Scratch::create()?;
        let root = StorageRoot::new(&scratch.0)?;
        let mut tree_names = Vec::with_capacity(tree_count);
        let mut total_files = 0_usize;
        for index in 0..tree_count {
            let name = format!("tree_{index:02}");
            total_files += populate_nested_tree(&scratch.0.join(&name), 3, 5)?;
            tree_names.push(name);
        }
        files_per_run = total_files;
        let mut runtime = CoreRuntime::from_storage_root(root);
        let session_id = SessionId::new("empty-trash-tree-bench")?;
        runtime
            .sessions_mut()
            .create_session(session_id.clone(), ClientKind::Cli)?;
        let _ = runtime.execute(CoreCommand::MoveToTrash {
            session_id: session_id.clone(),
            paths: tree_names,
        })?;
        let start = Instant::now();
        let event = runtime.execute(CoreCommand::EmptyTrash { session_id })?;
        let elapsed = start.elapsed().as_micros();
        if !matches!(event, CoreEvent::TrashEmptied { removed_count, .. } if removed_count == tree_count as u64)
        {
            return Err("unexpected empty trash count for nested-trees dataset".into());
        }
        samples_us.push(elapsed);
    }
    let mut sorted = samples_us.clone();
    sorted.sort_unstable();
    let median_us = *sorted.get(sorted.len() / 2).ok_or("no timing samples")?;
    Ok((
        Timing {
            samples_us,
            median_us,
        },
        files_per_run,
    ))
}

pub(crate) fn bench_empty_trash(
    label: &str,
    file_count: usize,
    tree_count: usize,
    samples: usize,
) -> Result {
    let many_files = measure_empty_trash_many_files(file_count, samples)?;
    let (nested_trees, nested_files_total) = measure_empty_trash_nested_trees(tree_count, samples)?;
    let report = json!({
        "label": label,
        "head": crate::revision("HEAD")?,
        "dirty": !crate::git(&["status", "--porcelain"])?.is_empty(),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "profile": "release",
        "samples": samples,
        "many_files_count": file_count,
        "many_files": many_files,
        "nested_trees_count": tree_count,
        "nested_trees_depth": 3,
        "nested_trees_total_files": nested_files_total,
        "nested_trees": nested_trees,
    });
    fs::create_dir_all("temp/reports")?;
    let path = format!("temp/reports/empty-trash-{label}.json");
    let content = serde_json::to_string_pretty(&report)?;
    fs::write(&path, &content)?;
    println!("{path}\n{content}");
    Ok(())
}
