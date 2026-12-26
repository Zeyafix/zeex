use std::fs;
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Value, json};
use zeex_core::{
    BreadcrumbSegment, ClientKind, ClipboardMode, CoreCommand, CoreRuntime, FolderContextAction,
    PathProtection, SelectionContextAction, SelectionState, SessionAction, SessionClipboard,
    SessionContextActions, SessionId, SessionSnapshot, StorageRoot, TabId, TabSnapshot, VolumeId,
    default_primary_volume_label,
};
use zeex_protocol::ApiEnvelope;
use zeex_ui::{
    AcceptOutcome, ActionIcon, FocusTarget, FolderSemantics, FolderToolbar, FolderWindow,
    LayoutConfig, PendingRequest, RecoveryAction, Row, RowFocusPart, RowGeometry,
    SelectionTransition, SemanticRole, ToolbarActionId, ToolbarGroupKind, VirtualFolder,
    format_tab_badge, stable_node_id, tabs_accessible_name, virtual_node_id,
};

use crate::Result;
use crate::memory::current_process_memory_kib;
use crate::scenarios::Scratch;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LayoutFixture {
    rows: Vec<Row>,
    focused_path: String,
    focused_part: RowFocusPart,
    cases: Vec<LayoutCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LayoutCase {
    id: String,
    viewport_width: u32,
    viewport_height: u32,
    font_scale_pct: u16,
    reduced_motion: bool,
    expected: ExpectedLayout,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectedLayout {
    row_height: u32,
    text_size: u16,
    secondary_text_size: u16,
    visible_rows: u32,
    transition_ms: u16,
    label_width: u32,
    toggle_x: i32,
    toggle_width: u32,
    safe_right_gutter: i32,
    focused_node_id: String,
    expected_node_count: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VirtualizationFixture {
    initial_range_start: u32,
    initial_range_end_exclusive: u32,
    visible_rows: u32,
    scroll_first: u32,
    focus_path: String,
    focus_part: RowFocusPart,
    insert_before_files: Vec<String>,
    keep_after_shrink_end_exclusive: u32,
    expected: ExpectedVirtualization,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectedVirtualization {
    initial_total: u32,
    max_materialized_rows: usize,
    stale_page_rejected: bool,
    focus_after_insert_path: String,
    focus_after_insert_index: u32,
    focus_after_insert_part: RowFocusPart,
    focus_after_rejected_path: String,
    shrunk_total: u32,
    focus_after_shrink_path: String,
    focus_after_shrink_index: u32,
    empty_total: u32,
    empty_has_focus: bool,
}

fn drive_virtual(
    runtime: &mut CoreRuntime,
    session: &SessionSnapshot,
    folder: &mut VirtualFolder,
    initial: PendingRequest,
) -> Result {
    let mut pending = Some(initial);
    let mut hops = 0_u32;
    while let Some(request) = pending.take() {
        hops += 1;
        if hops > 6 {
            return Err("virtual folder recovery exceeded step bound".into());
        }
        match runtime.execute(request.command.clone()) {
            Ok(event) => {
                match folder.accept_page(request.generation, &request.command, session, &event) {
                    AcceptOutcome::Accepted { follow_up, .. } => pending = follow_up,
                    AcceptOutcome::IgnoredStale => return Err("unexpected stale rejection".into()),
                }
            }
            Err(error) => match folder.handle_error(request.generation, session, &error) {
                Some(RecoveryAction::Retry(next)) => pending = Some(next),
                Some(RecoveryAction::Failed) | None => {
                    return Err(format!("unrecovered error: {error}").into());
                }
            },
        }
    }
    Ok(())
}

fn verify_layout_fixture() -> Result {
    let fixture: LayoutFixture = serde_yaml_ng::from_str(include_str!(
        "../../tests/fixtures/presentation/folder-layout-and-semantics.yaml"
    ))?;
    let total = u32::try_from(fixture.rows.len()).unwrap_or(0);
    let selected = fixture.rows.iter().filter(|row| row.selected).count();
    let window = FolderWindow {
        path: String::new(),
        selected,
        readonly: false,
        actions: SessionContextActions {
            folder_actions: Vec::new(),
            selection_actions: Vec::new(),
        },
        revision: "fixture-rev".into(),
        offset: 0,
        total,
        rows: fixture.rows,
    };
    let focus = FocusTarget {
        path: fixture.focused_path.clone(),
        fallback_index: window.index_of_path(&fixture.focused_path).unwrap_or(0),
        part: fixture.focused_part,
    };
    for case in fixture.cases {
        let config = LayoutConfig::new(
            case.viewport_width,
            case.viewport_height,
            case.font_scale_pct,
            case.reduced_motion,
        );
        let metrics = config.metrics();
        let geom = config.row_geometry(0);
        let semantics = FolderSemantics::from_window(&window, config, 0, Some(&focus));
        let expected = &case.expected;
        if metrics.row_height != expected.row_height
            || metrics.text_size != expected.text_size
            || metrics.secondary_text_size != expected.secondary_text_size
            || metrics.visible_rows != expected.visible_rows
            || metrics.transition_ms != expected.transition_ms
            || geom.label_rect.width != expected.label_width
            || geom
                .primary_label_rect
                .intersects(geom.secondary_label_rect)
            || geom.primary_label_rect.y < geom.row_rect.y
            || geom.secondary_label_rect.bottom() > geom.row_rect.bottom()
            || geom.toggle_rect.x != expected.toggle_x
            || geom.toggle_rect.width != expected.toggle_width
            || geom.row_rect.right() - geom.toggle_rect.right() != expected.safe_right_gutter
            || geom.activate_rect.intersects(geom.toggle_rect)
            || semantics.nodes.len() != expected.expected_node_count
            || semantics.focused_node_id.as_deref() != Some(expected.focused_node_id.as_str())
            || semantics.nodes.first().map(|node| node.name.as_str())
                != Some("Folder, Documents, 2 folders, 5 files")
        {
            return Err(
                format!("layout fixture case `{}` drifted from expectation", case.id).into(),
            );
        }
        if case.reduced_motion
            && (SelectionTransition::progress_permille(true, 0, true) != 1000
                || SelectionTransition::progress_permille(false, 0, true) != 0)
        {
            return Err(format!("reduced motion failed for case `{}`", case.id).into());
        }
        for [row_node, toggle_node] in semantics.nodes.as_chunks::<2>().0 {
            if row_node.role != SemanticRole::ListItem
                || toggle_node.role != SemanticRole::Toggle
                || row_node.stable_id == toggle_node.stable_id
                || row_node.virtual_id == toggle_node.virtual_id
                || row_node.bounds.intersects(toggle_node.bounds)
                || toggle_node.focus_order != row_node.focus_order + 1
            {
                return Err(format!("semantic pair invariant failed in case `{}`", case.id).into());
            }
        }
    }
    Ok(())
}

fn verify_shrink_and_empty(
    root: &Path,
    runtime: &mut CoreRuntime,
    session: &SessionSnapshot,
    folder: &mut VirtualFolder,
    fixture: &VirtualizationFixture,
    max_materialized: &mut usize,
) -> Result {
    for i in fixture.keep_after_shrink_end_exclusive..fixture.initial_range_end_exclusive {
        fs::remove_file(root.join(format!("file-{i:04}.txt")))?;
    }
    let after_shrink = folder
        .sync_session(session, fixture.visible_rows, true)
        .ok_or("missing shrink sync")?;
    drive_virtual(runtime, session, folder, after_shrink)?;
    *max_materialized = (*max_materialized).max(folder.window().map_or(0, |w| w.rows.len()));
    let shrunk_win = folder.window().ok_or("missing shrunk window")?;
    let shrunk_focus = folder.focus().ok_or("missing shrunk focus")?;
    if shrunk_win.total != fixture.expected.shrunk_total
        || shrunk_focus.path != fixture.expected.focus_after_shrink_path
        || shrunk_focus.fallback_index != fixture.expected.focus_after_shrink_index
    {
        return Err(format!(
            "shrink mismatch: total={}, focus={shrunk_focus:?}",
            shrunk_win.total
        )
        .into());
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            fs::remove_file(entry.path())?;
        }
    }
    let after_empty = folder
        .sync_session(session, fixture.visible_rows, true)
        .ok_or("missing empty sync")?;
    drive_virtual(runtime, session, folder, after_empty)?;
    if folder.window().map_or(u32::MAX, |w| w.total) != fixture.expected.empty_total
        || folder.focus().is_some() != fixture.expected.empty_has_focus
        || *max_materialized > fixture.expected.max_materialized_rows
    {
        return Err("empty or materialized row bound failed".into());
    }
    Ok(())
}

fn verify_virtualization_fixture() -> Result {
    let fixture: VirtualizationFixture = serde_yaml_ng::from_str(include_str!(
        "../../tests/fixtures/presentation/virtualization-focus.yaml"
    ))?;
    let scratch = Scratch::create()?;
    for i in fixture.initial_range_start..fixture.initial_range_end_exclusive {
        fs::write(scratch.0.join(format!("file-{i:04}.txt")), b"z")?;
    }
    let mut runtime = CoreRuntime::open(&scratch.0)?;
    let id = SessionId::new("fixture")?;
    let session = runtime
        .sessions_mut()
        .create_session(id.clone(), ClientKind::PcNative)?;
    let mut folder = VirtualFolder::new();
    let req0 = folder
        .sync_session(&session, fixture.visible_rows, false)
        .ok_or("missing initial request")?;
    drive_virtual(&mut runtime, &session, &mut folder, req0)?;
    let initial = folder.window().ok_or("missing initial window")?;
    let mut max_materialized = initial.rows.len();
    if initial.total != fixture.expected.initial_total {
        return Err("initial total mismatch".into());
    }

    let stale_req = folder
        .scroll_to(&session, 60, fixture.visible_rows)
        .ok_or("missing stale scroll request")?;
    let stale_event = runtime.execute(stale_req.command.clone())?;
    let scroll_req = folder
        .scroll_to(&session, fixture.scroll_first, fixture.visible_rows)
        .ok_or("missing scroll request")?;
    let stale_rejected = folder.accept_page(
        stale_req.generation,
        &stale_req.command,
        &session,
        &stale_event,
    ) == AcceptOutcome::IgnoredStale;
    if stale_rejected != fixture.expected.stale_page_rejected {
        return Err("stale page rejection expectation failed".into());
    }
    drive_virtual(&mut runtime, &session, &mut folder, scroll_req)?;
    max_materialized = max_materialized.max(folder.window().map_or(0, |w| w.rows.len()));
    if !folder.set_focus_by_path(&fixture.focus_path, fixture.focus_part) {
        return Err("failed to focus fixture path".into());
    }

    for name in &fixture.insert_before_files {
        fs::write(scratch.0.join(name), b"new")?;
    }
    let after_insert = folder
        .sync_session(&session, fixture.visible_rows, false)
        .ok_or("missing insert sync")?;
    drive_virtual(&mut runtime, &session, &mut folder, after_insert)?;
    max_materialized = max_materialized.max(folder.window().map_or(0, |w| w.rows.len()));
    let focus_insert = folder.focus().ok_or("missing focus after insert")?;
    if focus_insert.path != fixture.expected.focus_after_insert_path
        || focus_insert.fallback_index != fixture.expected.focus_after_insert_index
        || focus_insert.part != fixture.expected.focus_after_insert_part
    {
        return Err(format!("insert focus mismatch: {focus_insert:?}").into());
    }

    let _ = runtime.execute(CoreCommand::Session {
        session_id: id.clone(),
        action: SessionAction::NavigateTo {
            path: "missing-dir".into(),
        },
    });
    let refreshed = runtime.sessions().session_snapshot(&id)?;
    let after_reject = folder
        .sync_session(&refreshed, fixture.visible_rows, true)
        .ok_or("missing reject sync")?;
    drive_virtual(&mut runtime, &refreshed, &mut folder, after_reject)?;
    if folder.focus().map(|f| f.path.as_str())
        != Some(fixture.expected.focus_after_rejected_path.as_str())
    {
        return Err("rejected command altered focus".into());
    }
    verify_shrink_and_empty(
        &scratch.0,
        &mut runtime,
        &refreshed,
        &mut folder,
        &fixture,
        &mut max_materialized,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolbarAndIconsFixture {
    icon_count: usize,
    scissors_min_loop_span: u8,
    scissors_stroke_count: usize,
    tabs_stroke_count: usize,
    tab_badges: Vec<TabBadgeCase>,
    toolbar_cases: Vec<ToolbarFixtureCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TabBadgeCase {
    count: usize,
    badge: String,
    accessible_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolbarFixtureCase {
    id: String,
    selection_mode: bool,
    readonly: bool,
    total_entries: u32,
    selected_paths: Vec<String>,
    clipboard_count: usize,
    folder_actions: Vec<FolderContextAction>,
    selection_actions: Vec<SelectionContextAction>,
    expected_groups: Vec<ExpectedToolbarGroup>,
    expected_danger: Option<ToolbarActionId>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectedToolbarGroup {
    kind: ToolbarGroupKind,
    ids: Vec<ToolbarActionId>,
}

fn verify_icons_and_badges_fixture(fixture: &ToolbarAndIconsFixture) -> Result {
    if ActionIcon::ALL.len() != fixture.icon_count {
        return Err(format!(
            "icon count mismatch: expected {}, got {}",
            fixture.icon_count,
            ActionIcon::ALL.len()
        )
        .into());
    }
    let scissors = ActionIcon::Scissors.strokes();
    if scissors.len() != fixture.scissors_stroke_count || scissors == ActionIcon::Clear.strokes() {
        return Err("scissors icon silhouette drifted from expectation".into());
    }
    let loops = scissors
        .iter()
        .filter(|stroke| {
            if stroke.len() < 5 || stroke.first() != stroke.last() {
                return false;
            }
            let min_x = stroke.iter().map(|&(x, _)| x).min().unwrap_or(0);
            let max_x = stroke.iter().map(|&(x, _)| x).max().unwrap_or(0);
            let min_y = stroke.iter().map(|&(_, y)| y).min().unwrap_or(0);
            let max_y = stroke.iter().map(|&(_, y)| y).max().unwrap_or(0);
            max_x.saturating_sub(min_x) >= fixture.scissors_min_loop_span
                && max_y.saturating_sub(min_y) >= fixture.scissors_min_loop_span
        })
        .count();
    if loops != 2 {
        return Err("scissors icon must include two distinct finger loops".into());
    }
    if ActionIcon::Tabs.strokes().len() != fixture.tabs_stroke_count {
        return Err("tabs icon stroke count drifted from expectation".into());
    }
    for case in &fixture.tab_badges {
        if format_tab_badge(case.count) != case.badge
            || tabs_accessible_name(case.count) != case.accessible_name
        {
            return Err(format!("tab badge formatting drifted for count {}", case.count).into());
        }
    }
    Ok(())
}

fn verify_toolbar_and_icons_fixture() -> Result {
    let fixture: ToolbarAndIconsFixture = serde_yaml_ng::from_str(include_str!(
        "../../tests/fixtures/presentation/toolbar-and-icons.yaml"
    ))?;
    verify_icons_and_badges_fixture(&fixture)?;
    for case in fixture.toolbar_cases {
        let tab_id = TabId::new("tab-1")?;
        let clipboard = (case.clipboard_count > 0).then(|| SessionClipboard {
            mode: ClipboardMode::Copy,
            volume_id: None,
            entries: (0..case.clipboard_count)
                .map(|i| format!("item-{i}.txt"))
                .collect(),
        });
        let snapshot = SessionSnapshot {
            session_id: SessionId::new("fixture-session")?,
            client_kind: ClientKind::Android,
            active_tab_id: tab_id.clone(),
            tabs: vec![TabSnapshot {
                tab_id,
                volume_id: VolumeId::primary(),
                volume_label: default_primary_volume_label(),
                current_path: "Documents".into(),
                breadcrumbs: vec![BreadcrumbSegment {
                    name: "Documents".into(),
                    relative_path: "Documents".into(),
                }],
                selection: SelectionState {
                    selected_paths: case.selected_paths,
                },
                readonly: case.readonly,
                protection: PathProtection::None,
                active_view: zeex_core::TabActiveView::Folder,
            }],
            closed_tabs: Vec::new(),
            clipboard,
            context_actions: SessionContextActions {
                folder_actions: case.folder_actions,
                selection_actions: case.selection_actions,
            },
            pending_events_count: 0,
        };
        let toolbar = FolderToolbar::from_session(&snapshot, case.total_entries)
            .ok_or("missing toolbar for fixture case")?;
        if toolbar.selection_mode != case.selection_mode
            || toolbar.danger.as_ref().map(|d| d.id) != case.expected_danger
            || toolbar.primary_groups.len() != case.expected_groups.len()
        {
            return Err(format!("toolbar case `{}` drifted from expectation", case.id).into());
        }
        for (actual, expected) in toolbar.primary_groups.iter().zip(&case.expected_groups) {
            let actual_ids: Vec<ToolbarActionId> = actual.controls.iter().map(|c| c.id).collect();
            if actual.kind != expected.kind || actual_ids != expected.ids {
                return Err(format!("toolbar group mismatch in case `{}`", case.id).into());
            }
        }
    }
    Ok(())
}

pub(crate) fn verify_fixtures() -> Result {
    verify_layout_fixture()?;
    verify_virtualization_fixture()?;
    verify_toolbar_and_icons_fixture()?;
    Ok(())
}

struct StepMetrics {
    calls: u64,
    request_bytes: usize,
    response_bytes: usize,
    materialized_rows: usize,
    offset: u32,
    elapsed_us: u128,
}

fn measure_scroll_step(
    runtime: &mut CoreRuntime,
    session: &SessionSnapshot,
    folder: &mut VirtualFolder,
    geometry: RowGeometry,
    pending: Option<PendingRequest>,
) -> Result<StepMetrics> {
    let started = Instant::now();
    let mut calls = 0_u64;
    let mut request_bytes = 0_usize;
    let mut response_bytes = 0_usize;
    let mut current = pending;
    while let Some(request) = current.take() {
        calls += 1;
        request_bytes += serde_json::to_vec(&request.command)?.len();
        let event = runtime.execute(request.command.clone())?;
        let api_bytes = serde_json::to_vec(&ApiEnvelope::new(event.clone()))?.len();
        match folder.accept_page(request.generation, &request.command, session, &event) {
            AcceptOutcome::Accepted { follow_up, .. } => {
                let window = folder.window().ok_or("missing window")?;
                let payload = json!({
                    "path": window.path,
                    "revision": window.revision,
                    "total": window.total,
                    "offset": window.offset,
                    "selected": window.selected,
                    "actions": window.actions,
                    "geometry": geometry,
                    "focus": folder.focus(),
                    "rows": window.rows.iter().map(|row| json!({
                        "entry": row,
                        "actions": row.semantics(),
                        "rowId": {
                            "stableId": stable_node_id(&row.path, RowFocusPart::Row),
                            "virtualId": virtual_node_id(&row.path, RowFocusPart::Row),
                        },
                        "toggleId": {
                            "stableId": stable_node_id(&row.path, RowFocusPart::Toggle),
                            "virtualId": virtual_node_id(&row.path, RowFocusPart::Toggle),
                        },
                    })).collect::<Vec<_>>(),
                });
                let bridge_bytes = serde_json::to_vec(&payload)?.len();
                response_bytes += bridge_bytes.max(api_bytes);
                current = follow_up;
            }
            AcceptOutcome::IgnoredStale => return Err("unexpected stale page".into()),
        }
    }
    let window = folder.window().ok_or("missing window")?;
    Ok(StepMetrics {
        calls,
        request_bytes,
        response_bytes,
        materialized_rows: window.rows.len(),
        offset: window.offset,
        elapsed_us: started.elapsed().as_micros(),
    })
}

pub(crate) fn bench_virtualization(entries: usize, visible: u32, width: u32) -> Result {
    let scratch = Scratch::create()?;
    let root = StorageRoot::new(&scratch.0)?;
    root.create_directory("files")?;
    for i in 0..entries {
        fs::write(scratch.0.join(format!("files/{i:06}.txt")), b"z")?;
    }
    let mut runtime = CoreRuntime::from_storage_root(root);
    let session_id = SessionId::new("virt-bench")?;
    let _ = runtime.register_pc_session(session_id.clone())?;
    runtime.sessions_mut().navigate_to(&session_id, "files")?;
    let session = runtime.sessions().session_snapshot(&session_id)?;
    let geometry = LayoutConfig::new(width, visible.saturating_mul(48), 100, false).row_geometry(0);

    let mut folder = VirtualFolder::new();
    let total_u32 = u32::try_from(entries).unwrap_or(u32::MAX);
    let positions = [0_u32, total_u32 / 2, total_u32.saturating_sub(visible)];

    let mut bridge_calls = 0_u64;
    let mut total_request_bytes = 0_usize;
    let mut total_response_bytes = 0_usize;
    let mut max_materialized = 0_usize;
    let mut max_response_bytes = 0_usize;
    let mut steps: Vec<Value> = Vec::new();

    for (idx, &pos) in positions.iter().enumerate() {
        let pending = if idx == 0 {
            folder.sync_session(&session, visible, false)
        } else {
            folder.scroll_to(&session, pos, visible)
        };
        let step = measure_scroll_step(&mut runtime, &session, &mut folder, geometry, pending)?;
        bridge_calls += step.calls;
        total_request_bytes += step.request_bytes;
        total_response_bytes += step.response_bytes;
        max_materialized = max_materialized.max(step.materialized_rows);
        max_response_bytes = max_response_bytes.max(step.response_bytes);
        steps.push(json!({
            "position": pos,
            "offset": step.offset,
            "materialized_rows": step.materialized_rows,
            "bridge_calls": step.calls,
            "request_bytes": step.request_bytes,
            "response_bytes": step.response_bytes,
            "elapsed_us": step.elapsed_us,
        }));
    }

    let stats = runtime.sessions().directory_listing_stats();
    let (head, dirty) = if cfg!(target_os = "android") {
        (None, None)
    } else {
        (
            Some(crate::revision("HEAD")?),
            Some(!crate::git(&["status", "--porcelain"])?.is_empty()),
        )
    };
    let memory = current_process_memory_kib();
    let report = json!({
        "head": head,
        "dirty": dirty,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "profile": "release",
        "entries": entries,
        "visible_rows": visible,
        "viewport_width_dp": width,
        "max_materialized_rows": max_materialized,
        "core_indexes_built": stats.indexes_built,
        "core_rows_materialized_total": stats.rows_materialized,
        "bridge_calls": bridge_calls,
        "total_request_bytes": total_request_bytes,
        "total_response_bytes": total_response_bytes,
        "max_response_bytes": max_response_bytes,
        "peak_rss_kib": memory.peak_rss_kib,
        "current_rss_kib": memory.current_rss_kib,
        "steps": steps,
    });
    fs::create_dir_all("temp/reports")?;
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let path = format!("temp/reports/virtualization-{entries}-{timestamp}.json");
    let content = serde_json::to_string_pretty(&report)?;
    fs::write(&path, &content)?;
    println!("{path}\n{content}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use zeex_ui::Palette;

    fn extract_android_color(xml: &str, name: &str) -> Option<u32> {
        let needle = format!("name=\"{name}\">#");
        let start = xml.find(&needle)?.checked_add(needle.len())?;
        let hex = xml.get(start..start.checked_add(6)?)?;
        u32::from_str_radix(hex, 16).ok()
    }

    fn assert_palette_matches(xml: &str, palette: Palette) {
        for (name, expected) in [
            ("ink", palette.ink),
            ("surface", palette.surface),
            ("action", palette.action),
            ("folder", palette.folder),
            ("muted", palette.muted),
            ("selected", palette.selected),
            ("danger", palette.danger),
            ("divider", palette.divider),
        ] {
            assert_eq!(
                extract_android_color(xml, name),
                Some(expected),
                "Android theme token `{name}` drifted from zeex_ui::Palette"
            );
        }
    }

    #[test]
    fn independent_presentation_and_virtualization_fixtures_pass() -> super::Result {
        super::verify_fixtures()
    }

    #[test]
    fn android_theme_resources_match_shared_zeex_ui_palette() {
        let light_xml = include_str!("../../android/app/src/main/res/values/themes.xml");
        let dark_xml = include_str!("../../android/app/src/main/res/values-night/themes.xml");
        assert_palette_matches(light_xml, Palette::LIGHT);
        assert_palette_matches(dark_xml, Palette::DARK);
    }
}
