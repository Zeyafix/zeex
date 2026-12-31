use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::fs::{INTERNAL_TEMP_DIR_NAME, INTERNAL_TRASH_DIR_NAME, StorageRoot};
use zeex_core::session::{
    BackActionOutcome, BreadcrumbSegment, ClientKind, ClipboardMode, EventRead,
    FolderContextAction, FsChangeKind, MAX_CLOSED_TABS, MAX_QUEUED_EVENTS, NavigateUpOutcome,
    SelectionContextAction, SessionEvent, SessionManager, SessionSnapshot,
};
use zeex_core::trash::{
    BatchTransferOutcome, ConflictActionInput, RestoreOutcome, TransferEntryOutcome,
};
use zeex_core::{
    ConflictPolicy, ConflictResolution, ContextAction, CoreCommand, CoreEvent, CoreRuntime,
    SessionAction, SessionId, TabId, ZeexError,
};

type TestResult = Result<(), Box<dyn Error>>;
static TEST_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn create(name: &str) -> Result<Self, Box<dyn Error>> {
        let root = repo_root()?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let sequence = TEST_DIR_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = root.join("temp").join(format!(
            "zeex-session-{name}-{}-{nanos}-{sequence}",
            process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn repo_root() -> Result<PathBuf, Box<dyn Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("failed to resolve workspace root")?;
    Ok(root.to_path_buf())
}

fn write_storage_file(root: &StorageRoot, relative_path: &str, bytes: &[u8]) -> TestResult {
    let target = root.resolve_non_root(relative_path)?;
    root.atomic_write_bytes(&target, bytes)?;
    Ok(())
}

fn read_storage_file(root: &StorageRoot, relative_path: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let target = root.resolve_non_root(relative_path)?;
    Ok(fs::read(target.resolved_path())?)
}

fn resolution(policy: ConflictPolicy, apply_to_all: bool) -> ConflictResolution {
    ConflictResolution {
        policy,
        apply_to_all,
    }
}

fn assert_snapshot_active_state(
    snapshot: &SessionSnapshot,
    expected_tabs: usize,
    expected_path: &str,
    expected_selected: &[&str],
    expected_clipboard_mode: Option<ClipboardMode>,
) {
    assert_eq!(snapshot.tabs.len(), expected_tabs);
    assert_eq!(
        snapshot.active_tab().map(|tab| tab.current_path.as_str()),
        Some(expected_path)
    );
    let expected_vec: Vec<String> = expected_selected
        .iter()
        .map(|item| (*item).to_owned())
        .collect();
    assert_eq!(
        snapshot
            .active_tab()
            .map(|tab| tab.selection.selected_paths.clone()),
        Some(expected_vec)
    );
    assert_eq!(
        snapshot.clipboard.as_ref().map(|clip| clip.mode),
        expected_clipboard_mode
    );
}

fn assert_single_selection_actions(
    actions: &[SelectionContextAction],
    expected_editor: Option<SelectionContextAction>,
) {
    for base in [
        SelectionContextAction::Open,
        SelectionContextAction::Copy,
        SelectionContextAction::Cut,
        SelectionContextAction::Rename,
        SelectionContextAction::Delete,
    ] {
        assert!(actions.contains(&base));
    }
    assert_eq!(
        actions.contains(&SelectionContextAction::EditText),
        expected_editor == Some(SelectionContextAction::EditText)
    );
    assert_eq!(
        actions.contains(&SelectionContextAction::EditImage),
        expected_editor == Some(SelectionContextAction::EditImage)
    );
}

fn primary_tab_healed(tab_id: TabId, previous_path: &str, current_path: &str) -> SessionEvent {
    SessionEvent::TabPathHealed {
        tab_id,
        previous_path: previous_path.to_owned(),
        current_path: current_path.to_owned(),
        previous_volume_id: None,
        current_volume_id: None,
    }
}

fn assert_fs_and_heal_events(
    events: &[SessionEvent],
    expected_kind: FsChangeKind,
    expected_tab_id: &TabId,
    expected_previous: &str,
    expected_current: &str,
) {
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events.first(),
        Some(SessionEvent::FsChanged(change)) if change.kind == expected_kind
    ));
    assert_eq!(
        events.get(1),
        Some(&primary_tab_healed(
            expected_tab_id.clone(),
            expected_previous,
            expected_current,
        ))
    );
}

fn assert_tab_path_and_empty_selection(
    snapshot: &SessionSnapshot,
    tab_id: &TabId,
    expected_path: &str,
) -> TestResult {
    let tab = snapshot
        .tabs
        .iter()
        .find(|entry| entry.tab_id == *tab_id)
        .ok_or("expected tab to exist in snapshot")?;
    assert_eq!(tab.current_path, expected_path);
    assert_eq!(tab.selection.selected_paths, Vec::<String>::new());
    Ok(())
}

fn verify_cut_overwrite_and_restore(
    manager: &mut SessionManager,
    session_id: &SessionId,
    observer_id: &SessionId,
) -> TestResult {
    let _ = manager.navigate_to(session_id, "src")?;
    let _ = manager.select_only(session_id, "src/beta.txt")?;
    let _ = manager.cut_selected(session_id)?;
    let _ = manager.navigate_to(session_id, "dst")?;

    let cut_pending = manager.paste_into_active_tab(session_id, ConflictActionInput::Prompt)?;
    assert!(matches!(
        cut_pending,
        BatchTransferOutcome::PendingConflict { .. }
    ));
    assert_eq!(
        read_storage_file(manager.root(), "src/beta.txt")?,
        b"beta-new"
    );
    assert!(manager.session_snapshot(session_id)?.clipboard.is_some());

    let cut_completed = manager.paste_into_active_tab(
        session_id,
        ConflictActionInput::Single(resolution(ConflictPolicy::Overwrite, false)),
    )?;
    let BatchTransferOutcome::Completed(cut_report) = cut_completed else {
        return Err("expected Completed after resolving cut conflict with Overwrite".into());
    };
    assert!(manager.session_snapshot(session_id)?.clipboard.is_none());
    assert!(matches!(
        manager.root().entry_metadata("src/beta.txt"),
        Err(ZeexError::NotFound { .. })
    ));
    assert_eq!(
        read_storage_file(manager.root(), "dst/beta.txt")?,
        b"beta-new"
    );

    let Some(TransferEntryOutcome::Moved {
        overwritten_trash_item_id: Some(trash_id),
        ..
    }) = cut_report.entries.first()
    else {
        return Err("expected overwritten trash item id from cut overwrite".into());
    };

    let observer_events = manager.drain_events(observer_id)?;
    assert!(observer_events.iter().any(|event| matches!(
        event,
        SessionEvent::FsChanged(change) if change.kind == FsChangeKind::Moved
    )));

    let restored = manager.restore_from_trash(
        session_id,
        trash_id,
        Some(resolution(ConflictPolicy::Rename, false)),
    )?;
    let RestoreOutcome::Restored {
        restored_relative_path,
        ..
    } = restored
    else {
        return Err("expected Restored outcome for overwritten beta.txt".into());
    };
    assert_eq!(
        read_storage_file(manager.root(), &restored_relative_path)?,
        b"beta-existing"
    );
    Ok(())
}

fn session_command(id: &SessionId, action: SessionAction) -> CoreCommand {
    CoreCommand::Session {
        session_id: id.clone(),
        action,
    }
}

fn state_after(
    runtime: &mut CoreRuntime,
    id: &SessionId,
    action: SessionAction,
) -> Result<SessionSnapshot, Box<dyn Error>> {
    let CoreEvent::SessionState { snapshot } = runtime.execute(session_command(id, action))? else {
        return Err("expected session snapshot".into());
    };
    assert_eq!(snapshot.session_id, *id);
    Ok(snapshot)
}

fn drain(runtime: &mut CoreRuntime, id: &SessionId) -> Result<Vec<SessionEvent>, Box<dyn Error>> {
    let response = runtime.execute(CoreCommand::DrainSessionEvents {
        session_id: id.clone(),
    })?;
    let encoded = serde_json::to_vec(&response)?;
    let CoreEvent::SessionEvents { session_id, events } = serde_json::from_slice(&encoded)? else {
        return Err("expected session events".into());
    };
    assert_eq!(session_id, *id);
    Ok(events)
}

#[test]
fn command_navigation_preserves_tab_selection_and_rejects_foreign_tabs_and_paths() -> TestResult {
    let temp = TempTestDir::create("command-navigation")?;
    fs::create_dir_all(temp.path().join("docs/nested"))?;
    fs::write(temp.path().join("docs/nested/a.txt"), b"a")?;
    let mut rt = CoreRuntime::open(temp.path())?;
    let id = SessionId::new("cli")?;
    let other = SessionId::new("pc")?;
    let foreign = rt.register_pc_session(other.clone())?;
    let root = state_after(&mut rt, &id, SessionAction::GetSnapshot)?;
    rt.execute(CoreCommand::OpenTab {
        session_id: id.clone(),
        path: "docs/nested".into(),
    })?;
    let selected = state_after(
        &mut rt,
        &id,
        SessionAction::ToggleSelection {
            path: "docs/nested/a.txt".into(),
        },
    )?;
    assert_eq!(
        selected
            .active_tab()
            .ok_or("missing tab")?
            .breadcrumbs
            .len(),
        3
    );
    assert_single_selection_actions(
        &selected.context_actions.selection_actions,
        Some(SelectionContextAction::EditText),
    );
    for invalid in [
        SessionAction::SwitchTab {
            tab_id: foreign.active_tab_id.clone(),
        },
        SessionAction::NavigateTo {
            path: "../escape".into(),
        },
        SessionAction::NavigateToBreadcrumb { index: 3 },
        SessionAction::SelectMany {
            paths: vec!["docs/nested/a.txt".into(), "docs".into()],
        },
    ] {
        assert!(rt.execute(session_command(&id, invalid)).is_err());
        assert_eq!(
            state_after(&mut rt, &id, SessionAction::GetSnapshot)?,
            selected
        );
    }
    assert_eq!(
        state_after(&mut rt, &id, SessionAction::SwitchPreviousTab)?.active_tab_id,
        root.active_tab_id
    );
    assert_eq!(
        state_after(&mut rt, &id, SessionAction::SwitchNextTab)?,
        selected
    );
    let mut switch = |tab_id| state_after(&mut rt, &id, SessionAction::SwitchTab { tab_id });
    assert_snapshot_active_state(&switch(root.active_tab_id)?, 2, "", &[], None);
    assert_eq!(switch(selected.active_tab_id.clone())?, selected);
    let docs = state_after(
        &mut rt,
        &id,
        SessionAction::NavigateToBreadcrumb { index: 1 },
    )?;
    assert_snapshot_active_state(&docs, 2, "docs", &[], None);
    for expected in [
        NavigateUpOutcome::Navigated {
            path: String::new(),
        },
        NavigateUpOutcome::AtRoot,
    ] {
        let CoreEvent::NavigateUpHandled { outcome, snapshot } =
            rt.execute(session_command(&id, SessionAction::NavigateUp))?
        else {
            return Err("missing navigation outcome".into());
        };
        assert_eq!(outcome, expected);
        assert_snapshot_active_state(&snapshot, 2, "", &[], None);
    }
    assert_eq!(
        state_after(&mut rt, &other, SessionAction::GetSnapshot)?,
        foreign
    );
    Ok(())
}

#[test]
fn selection_commands_recompute_actions_without_sharing_clipboard_or_selection() -> TestResult {
    let temp = TempTestDir::create("command-selection")?;
    for name in ["a.txt", "b.txt", "c.txt"] {
        fs::write(temp.path().join(name), b"draft")?;
    }
    let mut rt = CoreRuntime::open(temp.path())?;
    let id = SessionId::new("cli")?;
    let pc = SessionId::new("pc")?;
    let initial = rt.register_pc_session(pc.clone())?;
    let all = state_after(&mut rt, &id, SessionAction::SelectAll)?;
    assert_snapshot_active_state(&all, 1, "", &["a.txt", "b.txt", "c.txt"], None);
    let many = state_after(
        &mut rt,
        &id,
        SessionAction::SelectMany {
            paths: vec!["c.txt".into(), "b.txt".into(), "c.txt".into()],
        },
    )?;
    assert_snapshot_active_state(&many, 1, "", &["b.txt", "c.txt"], None);
    assert!(
        !many
            .context_actions
            .selection_actions
            .contains(&SelectionContextAction::Rename)
    );
    let single = state_after(
        &mut rt,
        &id,
        SessionAction::ToggleSelection {
            path: "c.txt".into(),
        },
    )?;
    assert_single_selection_actions(
        &single.context_actions.selection_actions,
        Some(SelectionContextAction::EditText),
    );
    let copied = state_after(&mut rt, &id, SessionAction::CopySelected)?;
    assert!(
        copied
            .context_actions
            .folder_actions
            .contains(&FolderContextAction::CancelClipboard)
    );
    let cleared = state_after(&mut rt, &id, SessionAction::ClearSelection)?;
    assert_snapshot_active_state(&cleared, 1, "", &[], Some(ClipboardMode::Copy));
    assert_eq!(
        state_after(&mut rt, &pc, SessionAction::GetSnapshot)?,
        initial
    );
    rt.execute(CoreCommand::ClearClipboard {
        session_id: id.clone(),
    })?;
    let reset = state_after(&mut rt, &id, SessionAction::GetSnapshot)?;
    assert!(
        !reset
            .context_actions
            .folder_actions
            .contains(&FolderContextAction::CancelClipboard)
    );
    Ok(())
}

#[test]
fn session_events_share_changed_folders_but_only_heal_the_affected_clients_tab() -> TestResult {
    let temp = TempTestDir::create("command-events")?;
    fs::create_dir_all(temp.path().join("docs/old"))?;
    let mut rt = CoreRuntime::open(temp.path())?;
    let id = SessionId::new("actor")?;
    let pc = SessionId::new("observer")?;
    let tab = rt.register_pc_session(pc.clone())?.active_tab_id;
    for (path, command, kind, healed, parent) in [
        (
            "docs/old",
            CoreCommand::RenameEntry {
                session_id: id.clone(),
                from_path: "docs/old".into(),
                to_path: "docs/new".into(),
            },
            FsChangeKind::Renamed,
            "docs",
            "docs",
        ),
        (
            "docs/new",
            CoreCommand::MoveToTrash {
                session_id: id.clone(),
                paths: vec!["docs".into()],
            },
            FsChangeKind::MovedToTrash,
            "",
            "",
        ),
    ] {
        state_after(
            &mut rt,
            &pc,
            SessionAction::NavigateTo { path: path.into() },
        )?;
        rt.execute(command)?;
        let snapshot = state_after(&mut rt, &pc, SessionAction::GetSnapshot)?;
        assert_snapshot_active_state(&snapshot, 1, healed, &[], None);
        assert_eq!(snapshot.pending_events_count, 2);
        let changes = drain(&mut rt, &pc)?;
        assert_fs_and_heal_events(&changes, kind, &tab, path, healed);
        assert_eq!(drain(&mut rt, &pc)?, Vec::<SessionEvent>::new());
        let actor_events = drain(&mut rt, &id)?;
        assert_eq!(actor_events.len(), 1);
        assert_eq!(changes.first(), actor_events.first());
        assert!(
            matches!(actor_events.first(), Some(SessionEvent::FsChanged(change))
            if change.origin_session_id == id && change.parent_directories == [parent])
        );
    }
    Ok(())
}

#[test]
fn sessions_isolate_tabs_selection_and_clipboard_across_android_pc_and_cli() -> TestResult {
    let temp = TempTestDir::create("isolate-clients")?;
    let root = StorageRoot::new(temp.path())?;
    root.create_directory("docs")?;
    root.create_directory("photos")?;
    root.create_directory("scripts")?;
    write_storage_file(&root, "docs/note.txt", b"android-note")?;
    write_storage_file(&root, "photos/pic.png", b"png-bytes")?;
    write_storage_file(&root, "scripts/run.sh", b"echo ok")?;

    let mut manager = SessionManager::new(root);
    let android_id = SessionId::new("android-main")?;
    let pc_id = SessionId::new("pc-1")?;
    let cli_id = SessionId::new("cli-agent-1")?;

    let android_init = manager.create_session(android_id.clone(), ClientKind::Android)?;
    let pc_init = manager.create_session(pc_id.clone(), ClientKind::PcNative)?;
    let cli_init = manager.create_session(cli_id.clone(), ClientKind::Cli)?;

    assert_eq!(android_init.client_kind, ClientKind::Android);
    assert_eq!(pc_init.client_kind, ClientKind::PcNative);
    assert_eq!(cli_init.client_kind, ClientKind::Cli);
    assert_eq!(
        manager.list_session_ids(),
        vec![android_id.clone(), cli_id.clone(), pc_id.clone()]
    );

    let android_docs_tab = manager.open_tab(&android_id, "docs")?;
    assert_eq!(android_docs_tab.current_path, "docs");
    let _ = manager.toggle_selection(&android_id, "docs/note.txt")?;
    let android_clip = manager.copy_selected(&android_id)?;
    assert_eq!(android_clip.entries, vec![String::from("docs/note.txt")]);

    let _ = manager.navigate_to(&pc_id, "photos")?;
    let _ = manager.select_only(&pc_id, "photos/pic.png")?;
    let pc_clip = manager.cut_selected(&pc_id)?;
    assert_eq!(pc_clip.entries, vec![String::from("photos/pic.png")]);

    let _ = manager.navigate_to(&cli_id, "scripts")?;
    let _ = manager.select_all(&cli_id)?;

    assert_snapshot_active_state(
        &manager.session_snapshot(&android_id)?,
        2,
        "docs",
        &["docs/note.txt"],
        Some(ClipboardMode::Copy),
    );
    assert_snapshot_active_state(
        &manager.session_snapshot(&pc_id)?,
        1,
        "photos",
        &["photos/pic.png"],
        Some(ClipboardMode::Cut),
    );
    assert_snapshot_active_state(
        &manager.session_snapshot(&cli_id)?,
        1,
        "scripts",
        &["scripts/run.sh"],
        None,
    );

    manager.destroy_session(&pc_id)?;
    assert!(matches!(
        manager.session_snapshot(&pc_id),
        Err(ZeexError::NotFound { .. })
    ));
    assert_eq!(
        manager.list_session_ids(),
        vec![android_id.clone(), cli_id.clone()]
    );
    assert_snapshot_active_state(
        &manager.session_snapshot(&android_id)?,
        2,
        "docs",
        &["docs/note.txt"],
        Some(ClipboardMode::Copy),
    );
    assert_snapshot_active_state(
        &manager.session_snapshot(&cli_id)?,
        1,
        "scripts",
        &["scripts/run.sh"],
        None,
    );

    Ok(())
}

fn crumb(name: &str, relative_path: &str) -> BreadcrumbSegment {
    BreadcrumbSegment {
        name: name.to_owned(),
        relative_path: relative_path.to_owned(),
    }
}

#[test]
fn tabs_support_open_switch_breadcrumbs_close_last_tab_and_reversible_reopen() -> TestResult {
    let temp = TempTestDir::create("tabs-breadcrumbs-reopen")?;
    let root = StorageRoot::new(temp.path())?;
    root.create_directory("work")?;
    root.create_directory("work/2026")?;
    root.create_directory("work/2026/specs")?;
    root.create_directory("media")?;
    write_storage_file(&root, "work/2026/specs/plan.txt", b"plan")?;

    let mut manager = SessionManager::new(root);
    let session_id = SessionId::new("android-tabs")?;
    let initial = manager.create_session(session_id.clone(), ClientKind::Android)?;
    let root_tab_id = initial.active_tab_id.clone();

    let work_tab = manager.open_tab(&session_id, "work/2026/specs")?;
    assert_eq!(
        work_tab.breadcrumbs,
        vec![
            crumb("/", ""),
            crumb("work", "work"),
            crumb("2026", "work/2026"),
            crumb("specs", "work/2026/specs"),
        ]
    );
    assert!(
        work_tab
            .breadcrumbs
            .first()
            .is_some_and(BreadcrumbSegment::is_root)
    );

    let media_tab = manager.open_tab(&session_id, "media")?;

    let switched_next = manager.switch_next_tab(&session_id)?;
    assert_eq!(switched_next.tab_id, root_tab_id);
    let switched_prev = manager.switch_previous_tab(&session_id)?;
    assert_eq!(switched_prev.tab_id, media_tab.tab_id);
    let switched_direct = manager.switch_tab(&session_id, &work_tab.tab_id)?;
    assert_eq!(switched_direct.tab_id, work_tab.tab_id);

    let _ = manager.select_only(&session_id, "work/2026/specs/plan.txt")?;
    let crumb_nav = manager.navigate_to_breadcrumb(&session_id, 1)?;
    assert_eq!(crumb_nav.current_path, "work");
    assert_eq!(crumb_nav.selection.selected_paths, Vec::<String>::new());
    assert_eq!(crumb_nav.breadcrumbs.len(), 2);

    assert!(matches!(
        manager.navigate_to_breadcrumb(&session_id, 99),
        Err(ZeexError::InvalidPath { .. })
    ));

    let after_close_root = manager.close_tab(&session_id, &root_tab_id)?;
    assert_eq!(after_close_root.tabs.len(), 2);
    assert_eq!(after_close_root.active_tab_id, work_tab.tab_id);
    assert_eq!(after_close_root.closed_tabs.len(), 1);

    let after_close_media = manager.close_tab(&session_id, &media_tab.tab_id)?;
    assert_eq!(after_close_media.tabs.len(), 1);
    assert_eq!(after_close_media.active_tab_id, work_tab.tab_id);

    let after_close_last = manager.close_tab(&session_id, &work_tab.tab_id)?;
    assert_eq!(after_close_last.tabs.len(), 1);
    assert_ne!(after_close_last.active_tab_id, work_tab.tab_id);
    assert_eq!(
        after_close_last
            .active_tab()
            .map(|tab| tab.current_path.as_str()),
        Some("")
    );
    assert_eq!(after_close_last.closed_tabs.len(), 3);

    let reopened_work = manager.reopen_last_closed_tab(&session_id)?;
    assert_eq!(reopened_work.current_path, "work");
    assert_eq!(
        manager.session_snapshot(&session_id)?.active_tab_id,
        reopened_work.tab_id
    );

    let _ = manager.navigate_to(&session_id, "")?;
    let _ = manager.select_only(&session_id, "media")?;
    let _ = manager.delete_selected_to_trash(&session_id)?;
    let _ = manager.drain_events(&session_id)?;

    let reopened_deleted_media = manager.reopen_last_closed_tab(&session_id)?;
    assert_eq!(reopened_deleted_media.current_path, "");
    let events = manager.drain_events(&session_id)?;
    assert_eq!(
        events,
        vec![primary_tab_healed(
            reopened_deleted_media.tab_id,
            "media",
            ""
        )]
    );
    assert_eq!(
        manager.reopen_last_closed_tab(&session_id)?.current_path,
        ""
    );
    assert!(matches!(
        manager.reopen_last_closed_tab(&session_id),
        Err(ZeexError::NotFound { .. })
    ));

    Ok(())
}

#[test]
fn back_action_navigates_up_with_selection_and_stops_at_root() -> TestResult {
    let temp = TempTestDir::create("back-action-ux")?;
    let root = StorageRoot::new(temp.path())?;
    root.create_directory("a")?;
    root.create_directory("a/b")?;
    write_storage_file(&root, "a/b/doc.txt", b"hello")?;
    write_storage_file(&root, "root.txt", b"root")?;

    let mut manager = SessionManager::new(root);
    let session_id = SessionId::new("android-back")?;
    let _ = manager.create_session(session_id.clone(), ClientKind::Android)?;

    let _ = manager.navigate_to(&session_id, "a/b")?;
    let selection = manager.toggle_selection(&session_id, "a/b/doc.txt")?;
    assert_eq!(selection.len(), 1);
    assert!(selection.contains("a/b/doc.txt"));

    let step_1 = manager.handle_back_action(&session_id)?;
    assert_eq!(
        step_1,
        BackActionOutcome::NavigatedUp {
            path: String::from("a"),
        }
    );
    let snap_after_first = manager.session_snapshot(&session_id)?;
    assert_eq!(
        snap_after_first
            .active_tab()
            .map(|tab| tab.current_path.as_str()),
        Some("a")
    );
    assert!(
        snap_after_first
            .active_tab()
            .is_some_and(|tab| tab.selection.is_empty())
    );

    let _ = manager.navigate_to(&session_id, "a/b")?;
    let _ = manager.select_only(&session_id, "a/b/doc.txt")?;
    let cleared = manager.clear_selection(&session_id)?;
    assert!(cleared.is_empty());
    assert_eq!(
        manager
            .session_snapshot(&session_id)?
            .active_tab()
            .map(|tab| tab.current_path.as_str()),
        Some("a/b")
    );

    let step_2 = manager.handle_back_action(&session_id)?;
    assert_eq!(
        step_2,
        BackActionOutcome::NavigatedUp {
            path: String::from("a"),
        }
    );

    let step_3 = manager.handle_back_action(&session_id)?;
    assert_eq!(
        step_3,
        BackActionOutcome::NavigatedUp {
            path: String::new(),
        }
    );

    let step_4 = manager.handle_back_action(&session_id)?;
    assert_eq!(step_4, BackActionOutcome::AtRoot);
    assert_eq!(manager.navigate_up(&session_id)?, NavigateUpOutcome::AtRoot);

    let _ = manager.select_only(&session_id, "root.txt")?;
    assert_eq!(
        manager.handle_back_action(&session_id)?,
        BackActionOutcome::AtRoot
    );
    assert_eq!(
        manager
            .session_snapshot(&session_id)?
            .active_tab()
            .map(|tab| tab.selection.selected_paths.clone()),
        Some(vec![String::from("root.txt")])
    );
    assert!(manager.clear_selection(&session_id)?.is_empty());

    Ok(())
}

#[test]
fn context_actions_compute_rename_and_editors_only_for_single_matching_selection() -> TestResult {
    let temp = TempTestDir::create("context-actions")?;
    let root = StorageRoot::new(temp.path())?;
    root.create_directory("folder.txt")?;
    write_storage_file(&root, "notes.txt", b"hello")?;
    write_storage_file(&root, "README.TXT", b"upper")?;
    write_storage_file(&root, "photo.png", b"png")?;
    write_storage_file(&root, "camera.JPEG", b"jpeg")?;
    write_storage_file(&root, "thumb.jpg", b"jpg")?;
    write_storage_file(&root, "archive.bin", b"bin")?;

    let mut manager = SessionManager::new(root);
    let session_id = SessionId::new("pc-context")?;
    let _ = manager.create_session(session_id.clone(), ClientKind::PcNative)?;

    let empty_actions = manager.context_actions(&session_id)?;
    assert_eq!(
        empty_actions.folder_actions,
        vec![
            FolderContextAction::CreateFile,
            FolderContextAction::CreateDirectory,
        ]
    );
    assert_eq!(
        empty_actions.selection_actions,
        Vec::<SelectionContextAction>::new()
    );

    for (entry, expected_editor) in [
        ("notes.txt", Some(SelectionContextAction::EditText)),
        ("README.TXT", Some(SelectionContextAction::EditText)),
        ("photo.png", Some(SelectionContextAction::EditImage)),
        ("camera.JPEG", Some(SelectionContextAction::EditImage)),
        ("thumb.jpg", Some(SelectionContextAction::EditImage)),
        ("archive.bin", None),
        ("folder.txt", None),
    ] {
        let _ = manager.select_only(&session_id, entry)?;
        let actions = manager.context_actions(&session_id)?;
        assert_single_selection_actions(&actions.selection_actions, expected_editor);
    }

    let _ = manager.select_many(&session_id, ["notes.txt", "README.TXT"])?;
    assert_eq!(
        manager.context_actions(&session_id)?.selection_actions,
        vec![
            SelectionContextAction::Copy,
            SelectionContextAction::Cut,
            SelectionContextAction::Delete,
        ]
    );

    assert!(matches!(
        manager.rename_selected_in_active_tab(&session_id, "renamed.txt"),
        Err(ZeexError::UnsupportedAction {
            action: ContextAction::Rename,
        })
    ));

    let _ = manager.copy_selected(&session_id)?;
    assert_eq!(
        manager.context_actions(&session_id)?.folder_actions,
        vec![
            FolderContextAction::CreateFile,
            FolderContextAction::CreateDirectory,
            FolderContextAction::Paste,
            FolderContextAction::CancelClipboard,
        ]
    );

    manager.clear_clipboard(&session_id)?;
    assert_eq!(
        manager.context_actions(&session_id)?.folder_actions,
        vec![
            FolderContextAction::CreateFile,
            FolderContextAction::CreateDirectory,
        ]
    );

    let _ = manager.clear_selection(&session_id)?;
    assert_eq!(
        manager.context_actions(&session_id)?.selection_actions,
        Vec::<SelectionContextAction>::new()
    );

    Ok(())
}

#[test]
fn clipboard_copy_cut_cancel_and_paste_with_conflicts_keep_operations_reversible() -> TestResult {
    let temp = TempTestDir::create("clipboard-conflicts")?;
    let root = StorageRoot::new(temp.path())?;
    root.create_directory("src")?;
    root.create_directory("dst")?;
    write_storage_file(&root, "src/alpha.txt", b"alpha-new")?;
    write_storage_file(&root, "src/beta.txt", b"beta-new")?;
    write_storage_file(&root, "dst/beta.txt", b"beta-existing")?;

    let mut manager = SessionManager::new(root);
    let session_id = SessionId::new("cli-clipboard")?;
    let observer_id = SessionId::new("pc-observer")?;
    let _ = manager.create_session(session_id.clone(), ClientKind::Cli)?;
    let _ = manager.create_session(observer_id.clone(), ClientKind::PcNative)?;

    let _ = manager.navigate_to(&session_id, "src")?;
    let _ = manager.select_only(&session_id, "src/alpha.txt")?;
    let cut_preview = manager.cut_selected(&session_id)?;
    assert_eq!(cut_preview.mode, ClipboardMode::Cut);
    assert!(manager.root().entry_metadata("src/alpha.txt").is_ok());

    manager.clear_clipboard(&session_id)?;
    assert!(manager.session_snapshot(&session_id)?.clipboard.is_none());
    assert_eq!(
        read_storage_file(manager.root(), "src/alpha.txt")?,
        b"alpha-new"
    );

    let _ = manager.select_many(&session_id, ["src/alpha.txt", "src/beta.txt"])?;
    let copy_clip = manager.copy_selected(&session_id)?;
    assert_eq!(copy_clip.len(), 2);

    let _ = manager.navigate_to(&session_id, "dst")?;
    let copy_pending = manager.paste_into_active_tab(&session_id, ConflictActionInput::Prompt)?;
    let BatchTransferOutcome::PendingConflict {
        completed,
        conflict,
        remaining,
    } = copy_pending
    else {
        return Err("expected PendingConflict during copy paste".into());
    };
    assert_eq!(completed.len(), 1);
    assert_eq!(conflict.destination_relative_path, "dst/beta.txt");
    assert_eq!(remaining.len(), 1);
    assert_eq!(
        read_storage_file(manager.root(), "dst/alpha.txt")?,
        b"alpha-new"
    );
    assert_eq!(
        read_storage_file(manager.root(), "dst/beta.txt")?,
        b"beta-existing"
    );
    assert_eq!(
        manager
            .session_snapshot(&session_id)?
            .clipboard
            .as_ref()
            .map(|clip| clip.entries.clone()),
        Some(vec![String::from("src/beta.txt")])
    );

    let copy_resumed = manager.paste_into_active_tab(
        &session_id,
        ConflictActionInput::Single(resolution(ConflictPolicy::Rename, false)),
    )?;
    let BatchTransferOutcome::Completed(copy_report) = copy_resumed else {
        return Err("expected Completed after resolving copy conflict with Rename".into());
    };
    assert_eq!(copy_report.entries.len(), 1);
    assert_eq!(
        read_storage_file(manager.root(), "dst/beta (1).txt")?,
        b"beta-new"
    );
    assert_eq!(
        read_storage_file(manager.root(), "src/beta.txt")?,
        b"beta-new"
    );
    assert!(manager.session_snapshot(&session_id)?.clipboard.is_some());

    let _ = manager.drain_events(&observer_id)?;
    verify_cut_overwrite_and_restore(&mut manager, &session_id, &observer_id)?;

    Ok(())
}

#[test]
fn filesystem_mutations_broadcast_events_and_heal_deleted_tab_directories_in_other_sessions()
-> TestResult {
    let temp = TempTestDir::create("events-and-tab-healing")?;
    let root = StorageRoot::new(temp.path())?;
    root.create_directory("projects")?;
    root.create_directory("projects/alpha")?;
    root.create_directory("projects/alpha/nested")?;
    root.create_directory("keep")?;
    write_storage_file(&root, "projects/alpha/nested/task.txt", b"task")?;

    let mut manager = SessionManager::new(root);
    let android_id = SessionId::new("android")?;
    let pc_id = SessionId::new("pc")?;
    let _ = manager.create_session(android_id.clone(), ClientKind::Android)?;
    let _ = manager.create_session(pc_id.clone(), ClientKind::PcNative)?;

    let pc_nested_tab = manager.open_tab(&pc_id, "projects/alpha/nested")?;
    let _ = manager.select_only(&pc_id, "projects/alpha/nested/task.txt")?;
    let pc_stable_tab = manager.open_tab(&pc_id, "keep")?;

    let created_file = manager.create_file_in_active_tab(&android_id, "inbox.txt")?;
    assert_eq!(created_file.relative_path, "inbox.txt");
    let created_dir = manager.create_directory_in_active_tab(&android_id, "archive")?;
    assert_eq!(created_dir.relative_path, "archive");

    let pc_creation_events = manager.drain_events(&pc_id)?;
    assert_eq!(pc_creation_events.len(), 2);
    assert!(pc_creation_events.iter().all(|event| matches!(
        event,
        SessionEvent::FsChanged(change)
            if change.kind == FsChangeKind::Created && change.origin_session_id == android_id
    )));

    let _ = manager.navigate_to(&android_id, "projects")?;
    let _ = manager.select_only(&android_id, "projects/alpha")?;
    let renamed = manager.rename_selected_in_active_tab(&android_id, "beta")?;
    assert_eq!(renamed.relative_path, "projects/beta");

    let pc_after_rename = manager.session_snapshot(&pc_id)?;
    assert_tab_path_and_empty_selection(&pc_after_rename, &pc_nested_tab.tab_id, "projects")?;
    assert_tab_path_and_empty_selection(&pc_after_rename, &pc_stable_tab.tab_id, "keep")?;
    assert_fs_and_heal_events(
        &manager.drain_events(&pc_id)?,
        FsChangeKind::Renamed,
        &pc_nested_tab.tab_id,
        "projects/alpha/nested",
        "projects",
    );

    let _ = manager.switch_tab(&pc_id, &pc_nested_tab.tab_id)?;
    let _ = manager.navigate_to(&pc_id, "projects/beta/nested")?;
    let _ = manager.select_only(&pc_id, "projects/beta/nested/task.txt")?;

    let _ = manager.navigate_to(&android_id, "")?;
    let _ = manager.select_only(&android_id, "projects")?;
    let trashed = manager.delete_selected_to_trash(&android_id)?;
    assert_eq!(trashed.len(), 1);
    let trashed_projects = trashed.first().ok_or("expected trashed projects entry")?;

    let pc_after_delete = manager.session_snapshot(&pc_id)?;
    assert_tab_path_and_empty_selection(&pc_after_delete, &pc_nested_tab.tab_id, "")?;
    assert_fs_and_heal_events(
        &manager.drain_events(&pc_id)?,
        FsChangeKind::MovedToTrash,
        &pc_nested_tab.tab_id,
        "projects/beta/nested",
        "",
    );

    let restore_outcome = manager.restore_from_trash(&android_id, &trashed_projects.id, None)?;
    assert!(matches!(
        restore_outcome,
        RestoreOutcome::Restored {
            ref restored_relative_path,
            ..
        } if restored_relative_path == "projects"
    ));

    let pc_restore_events = manager.drain_events(&pc_id)?;
    assert_eq!(pc_restore_events.len(), 1);
    assert!(matches!(
        pc_restore_events.first(),
        Some(SessionEvent::FsChanged(change))
            if change.kind == FsChangeKind::RestoredFromTrash
                && change.affected_paths == vec![String::from("projects")]
    ));

    let entries = manager.list_active_tab_entries(&android_id)?;
    assert!(
        entries
            .iter()
            .any(|entry| entry.relative_path == "projects")
    );

    Ok(())
}

#[test]
fn closed_tab_stack_and_event_queue_enforce_fixed_memory_bounds() -> TestResult {
    let temp = TempTestDir::create("bounded-queues")?;
    let root = StorageRoot::new(temp.path())?;
    for index in 0..=MAX_CLOSED_TABS {
        root.create_directory(&format!("dir-{index:02}"))?;
    }

    let mut manager = SessionManager::new(root);
    let producer_id = SessionId::new("producer")?;
    let idle_consumer_id = SessionId::new("idle-consumer")?;
    let _ = manager.create_session(producer_id.clone(), ClientKind::Cli)?;
    let _ = manager.create_session(idle_consumer_id.clone(), ClientKind::PcNative)?;

    for index in 0..=MAX_CLOSED_TABS {
        let opened = manager.open_tab(&producer_id, &format!("dir-{index:02}"))?;
        let _ = manager.close_tab(&producer_id, &opened.tab_id)?;
    }

    let snap = manager.session_snapshot(&producer_id)?;
    assert_eq!(snap.closed_tabs.len(), MAX_CLOSED_TABS);
    assert_eq!(
        snap.closed_tabs
            .first()
            .map(|record| record.relative_path.as_str()),
        Some("dir-01")
    );
    assert_eq!(
        snap.closed_tabs
            .last()
            .map(|record| record.relative_path.as_str()),
        Some("dir-32")
    );

    let total_mutations = MAX_QUEUED_EVENTS + 15;
    for index in 0..total_mutations {
        let _ = manager.create_file_in_active_tab(&producer_id, &format!("file-{index:03}.txt"))?;
    }

    let consumer_snap = manager.session_snapshot(&idle_consumer_id)?;
    assert_eq!(
        consumer_snap.pending_events_count,
        u32::try_from(MAX_QUEUED_EVENTS)?
    );

    let cursor = u64::try_from(total_mutations)?;
    assert_eq!(
        manager.event_after(&idle_consumer_id, 0)?,
        EventRead::ResyncRequired { cursor }
    );
    let EventRead::Next {
        cursor: next,
        event,
    } = manager.event_after(&idle_consumer_id, cursor - 1)?
    else {
        return Err("expected retained event".into());
    };
    assert_eq!(next, cursor);
    let retained = event.clone();
    let drained = manager.drain_events(&idle_consumer_id)?;
    assert_eq!(drained.last(), Some(&retained));
    assert_eq!(
        manager.event_after(&idle_consumer_id, cursor)?,
        EventRead::Current
    );
    assert_eq!(
        manager.event_after(&idle_consumer_id, cursor - 1)?,
        EventRead::ResyncRequired { cursor }
    );
    assert_eq!(drained.len(), MAX_QUEUED_EVENTS);
    assert_eq!(
        manager.drain_events(&idle_consumer_id)?,
        Vec::<SessionEvent>::new()
    );

    let Some(SessionEvent::FsChanged(first_retained)) = drained.first() else {
        return Err("expected first retained FsChanged event".into());
    };
    let Some(SessionEvent::FsChanged(last_retained)) = drained.last() else {
        return Err("expected last retained FsChanged event".into());
    };
    assert_eq!(first_retained.sequence, 16);
    assert_eq!(last_retained.sequence, u64::try_from(total_mutations)?);

    Ok(())
}

fn assert_read_only_internal_browsing(
    temp_root: &Path,
    manager: &mut SessionManager,
    session_id: &SessionId,
) -> TestResult {
    fs::create_dir_all(temp_root.join(INTERNAL_TEMP_DIR_NAME))?;
    fs::write(
        temp_root.join(INTERNAL_TEMP_DIR_NAME).join("log.txt"),
        b"protected",
    )?;
    fs::create_dir_all(temp_root.join(INTERNAL_TRASH_DIR_NAME))?;
    let temp_tab = manager.open_tab(session_id, INTERNAL_TEMP_DIR_NAME)?;
    assert!(temp_tab.readonly);
    assert_eq!(
        temp_tab.protection,
        zeex_core::PathProtection::InternalReadOnly
    );
    let temp_snapshot = manager.session_snapshot(session_id)?;
    assert_eq!(
        temp_snapshot.context_actions.folder_actions,
        Vec::<FolderContextAction>::new()
    );
    let _ = manager.select_only(session_id, ".zeex-temp/log.txt")?;
    let selected_snapshot = manager.session_snapshot(session_id)?;
    assert_eq!(
        selected_snapshot.context_actions.selection_actions,
        vec![
            SelectionContextAction::Open,
            SelectionContextAction::ViewText,
            SelectionContextAction::Copy,
        ]
    );
    assert!(matches!(
        manager.cut_selected(session_id),
        Err(ZeexError::ReadOnlyPath { .. })
    ));
    let copied_log = manager.copy_selected(session_id)?;
    assert_eq!(copied_log.entries, vec![String::from(".zeex-temp/log.txt")]);
    manager.clear_clipboard(session_id)?;
    manager.navigate_to(session_id, INTERNAL_TRASH_DIR_NAME)?;
    let _ = manager.close_tab(session_id, &temp_tab.tab_id)?;
    Ok(())
}

#[test]
fn session_operations_enforce_identifiers_storage_root_boundaries_and_json_roundtrip() -> TestResult
{
    let temp = TempTestDir::create("boundaries-and-serde")?;
    let root = StorageRoot::new(temp.path())?;
    root.create_directory("inside")?;
    write_storage_file(&root, "inside/ok.txt", b"ok")?;
    write_storage_file(&root, "root-file.txt", b"root")?;

    let mut manager = SessionManager::new(root);
    let session_id = SessionId::new("strict-session")?;
    let _ = manager.create_session(session_id.clone(), ClientKind::Android)?;

    assert!(matches!(
        manager.create_session(session_id.clone(), ClientKind::PcNative),
        Err(ZeexError::AlreadyExists { .. })
    ));

    let missing_session = SessionId::new("does-not-exist")?;
    assert!(matches!(
        manager.destroy_session(&missing_session),
        Err(ZeexError::NotFound { .. })
    ));

    let missing_tab = TabId::new("tab-9999")?;
    assert!(matches!(
        manager.switch_tab(&session_id, &missing_tab),
        Err(ZeexError::NotFound { .. })
    ));
    assert!(matches!(
        manager.close_tab(&session_id, &missing_tab),
        Err(ZeexError::NotFound { .. })
    ));

    for bad_dir in ["../outside", "/etc", "inside/ok.txt"] {
        assert!(matches!(
            manager.open_tab(&session_id, bad_dir),
            Err(ZeexError::InvalidPath { .. })
        ));
        assert!(matches!(
            manager.navigate_to(&session_id, bad_dir),
            Err(ZeexError::InvalidPath { .. })
        ));
    }

    assert_read_only_internal_browsing(temp.path(), &mut manager, &session_id)?;

    assert!(matches!(
        manager.toggle_selection(&session_id, "inside/ok.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        manager.select_only(&session_id, "missing.txt"),
        Err(ZeexError::NotFound { .. })
    ));
    assert!(matches!(
        manager.create_file_in_active_tab(&session_id, "nested/illegal.txt"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        manager.copy_selected(&session_id),
        Err(ZeexError::UnsupportedAction {
            action: ContextAction::Copy,
        })
    ));
    assert!(matches!(
        manager.cut_selected(&session_id),
        Err(ZeexError::UnsupportedAction {
            action: ContextAction::Move,
        })
    ));
    assert!(matches!(
        manager.delete_selected_to_trash(&session_id),
        Err(ZeexError::UnsupportedAction {
            action: ContextAction::Delete,
        })
    ));
    assert!(matches!(
        manager.paste_into_active_tab(&session_id, ConflictActionInput::Prompt),
        Err(ZeexError::NotFound { .. })
    ));

    let _ = manager.select_only(&session_id, "root-file.txt")?;
    let snapshot = manager.session_snapshot(&session_id)?;
    let encoded_snapshot = serde_json::to_string(&snapshot)?;
    let decoded_snapshot: SessionSnapshot = serde_json::from_str(&encoded_snapshot)?;
    assert_eq!(decoded_snapshot, snapshot);

    let _ = manager.create_file_in_active_tab(&session_id, "event-check.txt")?;
    let events = manager.drain_events(&session_id)?;
    let encoded_events = serde_json::to_string(&events)?;
    let decoded_events: Vec<SessionEvent> = serde_json::from_str(&encoded_events)?;
    assert_eq!(decoded_events, events);

    Ok(())
}

#[test]
fn cut_paste_move_heals_tabs_prunes_cross_session_selection_and_toggles_reversibly() -> TestResult {
    let temp = TempTestDir::create("move-heal-and-selection-prune")?;
    let root = StorageRoot::new(temp.path())?;
    root.create_directory("source")?;
    root.create_directory("source/child")?;
    root.create_directory("target")?;
    write_storage_file(&root, "source/child/item.txt", b"payload")?;
    write_storage_file(&root, "shared.txt", b"shared")?;

    let mut manager = SessionManager::new(root);
    let actor = SessionId::new("actor")?;
    let watcher = SessionId::new("watcher")?;
    let _ = manager.create_session(actor.clone(), ClientKind::Android)?;
    let _ = manager.create_session(watcher.clone(), ClientKind::PcNative)?;

    let single_next = manager.switch_next_tab(&actor)?;
    let single_prev = manager.switch_previous_tab(&actor)?;
    assert_eq!(single_next.tab_id, single_prev.tab_id);

    let on = manager.toggle_selection(&watcher, "shared.txt")?;
    assert!(on.contains("shared.txt"));
    let off = manager.toggle_selection(&watcher, "shared.txt")?;
    assert_eq!(off.selected_paths, Vec::<String>::new());

    let _ = manager.toggle_selection(&watcher, "shared.txt")?;
    let watcher_child_tab = manager.open_tab(&watcher, "source/child")?;

    let _ = manager.select_only(&actor, "shared.txt")?;
    let _ = manager.delete_selected_to_trash(&actor)?;
    let watcher_snap_after_delete = manager.session_snapshot(&watcher)?;
    assert!(
        watcher_snap_after_delete
            .tabs
            .iter()
            .filter(|tab| tab.current_path.is_empty())
            .all(|tab| tab.selection.is_empty())
    );
    let _ = manager.drain_events(&watcher)?;

    let _ = manager.select_only(&actor, "source")?;
    let _ = manager.cut_selected(&actor)?;
    let _ = manager.navigate_to(&actor, "target")?;
    let moved = manager.paste_into_active_tab(&actor, ConflictActionInput::Prompt)?;
    assert!(matches!(moved, BatchTransferOutcome::Completed(_)));

    assert_fs_and_heal_events(
        &manager.drain_events(&watcher)?,
        FsChangeKind::Moved,
        &watcher_child_tab.tab_id,
        "source/child",
        "",
    );
    assert_tab_path_and_empty_selection(
        &manager.session_snapshot(&watcher)?,
        &watcher_child_tab.tab_id,
        "",
    )?;

    Ok(())
}

fn create_escape_dir_link(link_path: &Path, target_dir: &Path) -> Result<(), Box<dyn Error>> {
    #[cfg(windows)]
    {
        let output = process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link_path)
            .arg(target_dir)
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("failed to create NTFS junction: {stderr}").into());
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(target_dir, link_path)?;
        Ok(())
    }
}

struct RemoveEscapeLinkOnDrop(PathBuf);

impl Drop for RemoveEscapeLinkOnDrop {
    fn drop(&mut self) {
        if fs::remove_dir(&self.0).is_err() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

#[test]
fn session_navigation_and_selection_reject_symlink_and_junction_escapes() -> TestResult {
    let temp = TempTestDir::create("session-handle-confinement")?;
    let storage_dir = temp.path().join("storage");
    let outside_dir = temp.path().join("outside");
    fs::create_dir_all(&storage_dir)?;
    fs::create_dir_all(&outside_dir)?;
    fs::write(outside_dir.join("secret.txt"), b"outside-secret")?;

    let escape_dir = storage_dir.join("escape_dir");
    create_escape_dir_link(&escape_dir, &outside_dir)?;
    let _link_guard = RemoveEscapeLinkOnDrop(escape_dir);

    let root = StorageRoot::new(&storage_dir)?;
    let mut manager = SessionManager::new(root);
    let session_id = SessionId::new("confined-session")?;
    let _ = manager.create_session(session_id.clone(), ClientKind::Cli)?;

    assert!(matches!(
        manager.open_tab(&session_id, "escape_dir"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        manager.navigate_to(&session_id, "escape_dir"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        manager.select_only(&session_id, "escape_dir"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert!(matches!(
        manager.toggle_selection(&session_id, "escape_dir"),
        Err(ZeexError::InvalidPath { .. })
    ));
    assert_eq!(fs::read(outside_dir.join("secret.txt"))?, b"outside-secret");
    Ok(())
}
