#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use zeex_core::{
    ClientKind, CoreCommand, CoreEvent, CoreRuntime, FolderContextAction, MAX_DIRECTORY_ROWS,
    SelectionContextAction, SessionAction, SessionId, SessionSnapshot,
};
use zeex_ui::{FolderView, FolderWindow};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn create(name: &str) -> Result<Self> {
        let temp = if cfg!(target_os = "android") {
            Path::new("temp").to_owned()
        } else {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../temp")
        };
        fs::create_dir_all(&temp)?;
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = temp.join(format!("folder-view-{name}-{}-{seq}", std::process::id()));
        fs::create_dir(&root)?;
        Ok(Self(root))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn snapshot(event: CoreEvent) -> Result<SessionSnapshot> {
    match event {
        CoreEvent::SessionState { snapshot } | CoreEvent::BackHandled { snapshot, .. } => {
            Ok(snapshot)
        }
        _ => Err("missing session snapshot".into()),
    }
}

fn present(
    runtime: &mut CoreRuntime,
    session: &SessionSnapshot,
    visible: u32,
) -> Result<FolderWindow> {
    let view = FolderView::new(session).ok_or("missing active tab")?;
    let request = view.first_page(visible);
    let response = runtime.execute(request.clone())?;
    Ok(view
        .page(&request, &response)
        .ok_or("missing folder page")?
        .present())
}

fn check_selection(runtime: &mut CoreRuntime, view: FolderView<'_>) -> Result {
    let paths = vec!["Работа".to_owned(), "Заявка.txt".to_owned()];
    for (command, count, rename_allowed) in [
        (
            view.select_only(paths.first().ok_or("missing path")?.clone()),
            1,
            true,
        ),
        (view.select_many(paths.clone()), 2, false),
        (view.clear_selection(), 0, false),
        (view.select_all(), 2, false),
        (view.back(), 0, false),
        (
            view.toggle_selection(paths.get(1).ok_or("missing file")?.clone()),
            1,
            true,
        ),
        (
            view.toggle_selection(paths.get(1).ok_or("missing file")?.clone()),
            0,
            false,
        ),
    ] {
        let state = snapshot(runtime.execute(command)?)?;
        let projected = FolderView::new(&state).ok_or("missing projected view")?;
        assert_eq!(projected.selection().len(), count);
        assert_eq!(projected.current_path(), "");
        assert_eq!(
            projected
                .available_actions()
                .selection_actions
                .contains(&SelectionContextAction::Rename),
            rename_allowed
        );
    }
    assert_eq!(FolderWindow::back(), SessionAction::Back);
    assert_eq!(FolderWindow::select_all(), SessionAction::SelectAll);
    assert_eq!(
        FolderWindow::clear_selection(),
        SessionAction::ClearSelection
    );
    assert_eq!(
        FolderWindow::select_many(paths.clone()),
        SessionAction::SelectMany { paths }
    );
    Ok(())
}

fn check_navigation(
    runtime: &mut CoreRuntime,
    folder: zeex_ui::FolderRow<'_>,
    stale_request: &CoreCommand,
    stale_response: &CoreEvent,
) -> Result {
    let opened = snapshot(runtime.execute(folder.open_folder().ok_or("no folder command")?)?)?;
    let nested = FolderView::new(&opened).ok_or("missing folder")?;
    assert_eq!(nested.current_path(), "Работа");
    assert_eq!(
        nested
            .active_tab()
            .breadcrumbs
            .last()
            .ok_or("no path")?
            .name,
        "Работа"
    );
    assert!(nested.page(stale_request, stale_response).is_none());
    let empty = nested.first_page(u32::MAX);
    assert!(
        matches!(&empty, CoreCommand::ListDirectoryRange { range, .. } if range.limit == MAX_DIRECTORY_ROWS)
    );
    let listed = runtime.execute(empty.clone())?;
    let empty_window = nested
        .page(&empty, &listed)
        .ok_or("missing empty page")?
        .present();
    assert_eq!(empty_window.total, 0);
    assert_eq!(empty_window.rows, Vec::new());
    assert!(
        empty_window
            .actions
            .folder_actions
            .contains(&FolderContextAction::Paste)
    );
    let back = snapshot(runtime.execute(nested.back())?)?;
    assert_eq!(
        FolderView::new(&back).ok_or("missing root")?.current_path(),
        ""
    );
    Ok(())
}

fn check_session(runtime: &mut CoreRuntime, initial: &SessionSnapshot) -> Result {
    let view = FolderView::new(initial).ok_or("missing active tab")?;
    check_selection(runtime, view)?;
    let request = view.first_page(1);
    let response = runtime.execute(request.clone())?;
    let page = view.page(&request, &response).ok_or("no first page")?;
    assert_eq!(page.total(), 2);
    assert_eq!(page.rows().count(), 1);
    let folder = page.rows().next().ok_or("no folder")?;
    assert_eq!(folder.entry.name, "Работа");
    let window = page.window(1, 1).ok_or("missing second window")?;
    assert!(view.page(&window, &response).is_none());
    let next = runtime.execute(window.clone())?;
    let second = view.page(&window, &next).ok_or("missing next page")?;
    let file = second.rows().next().ok_or("no file")?;
    assert_eq!(file.index, 1);
    assert_eq!(file.entry.name, "Заявка.txt");
    assert!(file.open_folder().is_none());
    assert!(!file.selected());
    assert!(second.window(2, 1).is_none());

    let rejected = view.open("missing");
    assert!(runtime.execute(rejected).is_err());
    assert_eq!(
        runtime.sessions().session_snapshot(&initial.session_id)?,
        *initial
    );
    let selected_only = snapshot(runtime.execute(file.select_only())?)?;
    assert!(
        FolderView::new(&selected_only)
            .ok_or("missing single selection")?
            .selection()
            .contains("Заявка.txt")
    );
    let deselected = snapshot(runtime.execute(file.toggle_selection())?)?;
    assert!(
        FolderView::new(&deselected)
            .ok_or("missing cleared selection")?
            .selection()
            .is_empty()
    );
    let selected = snapshot(runtime.execute(file.toggle_selection())?)?;
    assert!(!file.selected());
    let updated = FolderView::new(&selected).ok_or("missing selection")?;
    let marked_page = updated
        .page(&window, &next)
        .ok_or("missing selected page")?;
    let marked_window = marked_page.present();
    assert_eq!(marked_window.selected, 1);
    assert!(
        marked_window
            .actions
            .selection_actions
            .contains(&SelectionContextAction::EditText)
    );
    let marked = marked_page.rows().next().ok_or("no selected file")?;
    assert!(marked.selected());
    let copied = snapshot(runtime.execute(updated.action(SessionAction::CopySelected))?)?;
    let copied_view = FolderView::new(&copied).ok_or("missing clipboard")?;
    assert!(
        copied_view
            .available_actions()
            .folder_actions
            .contains(&FolderContextAction::Paste)
    );
    assert_eq!(
        copied_view
            .session()
            .clipboard
            .as_ref()
            .ok_or("empty clipboard")?
            .entries,
        ["Заявка.txt"]
    );
    let cleared = snapshot(runtime.execute(marked.toggle_selection())?)?;
    assert!(
        FolderView::new(&cleared)
            .ok_or("missing tab")?
            .selection()
            .is_empty()
    );
    check_navigation(runtime, folder, &request, &response)
}

#[test]
fn android_pc_and_cli_share_bounded_rows_and_confirmed_selection() -> Result {
    let scratch = Scratch::create("shared")?;
    fs::create_dir(scratch.0.join("Работа"))?;
    fs::write(scratch.0.join("Заявка.txt"), "data")?;
    let mut runtime = CoreRuntime::open(&scratch.0)?;
    for (id, kind) in [
        ("android", ClientKind::Android),
        ("pc", ClientKind::PcNative),
        ("agent", ClientKind::Cli),
    ] {
        let session = runtime
            .sessions_mut()
            .create_session(SessionId::new(id)?, kind)?;
        check_session(&mut runtime, &session)?;
    }
    Ok(())
}

#[test]
fn android_pc_and_cli_sessions_keep_independent_paths_selection_and_actions() -> Result {
    let scratch = Scratch::create("independent")?;
    fs::create_dir(scratch.0.join("Работа"))?;
    fs::write(scratch.0.join("Заявка.txt"), "data")?;
    fs::write(scratch.0.join("旅行.txt"), "notes")?;
    let mut runtime = CoreRuntime::open(&scratch.0)?;
    let android_id = SessionId::new("android")?;
    let pc_id = SessionId::new("pc")?;
    let cli_id = SessionId::new("agent")?;
    let android = runtime
        .sessions_mut()
        .create_session(android_id.clone(), ClientKind::Android)?;
    let pc = runtime
        .sessions_mut()
        .create_session(pc_id.clone(), ClientKind::PcNative)?;
    let cli = runtime
        .sessions_mut()
        .create_session(cli_id.clone(), ClientKind::Cli)?;

    let android_view = FolderView::new(&android).ok_or("missing android")?;
    let pc_view = FolderView::new(&pc).ok_or("missing pc")?;
    let cli_view = FolderView::new(&cli).ok_or("missing cli")?;

    let android = snapshot(runtime.execute(android_view.open("Работа"))?)?;
    let pc = snapshot(runtime.execute(pc_view.select_only("Заявка.txt"))?)?;
    let pc_selected = FolderView::new(&pc).ok_or("missing pc selection")?;
    let pc = snapshot(runtime.execute(pc_selected.action(SessionAction::CopySelected))?)?;
    let cli = snapshot(
        runtime.execute(cli_view.select_many(vec!["Работа".to_owned(), "旅行.txt".to_owned()]))?,
    )?;

    let android_window = present(&mut runtime, &android, 16)?;
    let pc_window = present(&mut runtime, &pc, 16)?;
    let cli_window = present(&mut runtime, &cli, 16)?;

    assert_eq!(android_window.path, "Работа");
    assert_eq!(android_window.total, 0);
    assert_eq!(android_window.selected, 0);
    assert_eq!(android_window.actions.selection_actions, Vec::new());
    assert!(
        !android_window
            .actions
            .folder_actions
            .contains(&FolderContextAction::Paste)
    );

    assert_eq!(pc_window.path, "");
    assert_eq!(pc_window.selected, 1);
    assert!(
        pc_window
            .actions
            .selection_actions
            .contains(&SelectionContextAction::Rename)
    );
    assert!(
        pc_window
            .actions
            .folder_actions
            .contains(&FolderContextAction::Paste)
    );
    assert_eq!(
        pc_window
            .rows
            .iter()
            .filter(|row| row.selected)
            .map(|row| row.path.as_str())
            .collect::<Vec<_>>(),
        vec!["Заявка.txt"]
    );

    assert_eq!(cli_window.path, "");
    assert_eq!(cli_window.selected, 2);
    assert!(
        !cli_window
            .actions
            .selection_actions
            .contains(&SelectionContextAction::Rename)
    );
    assert!(
        cli_window
            .actions
            .selection_actions
            .contains(&SelectionContextAction::Delete)
    );
    assert!(
        !cli_window
            .actions
            .folder_actions
            .contains(&FolderContextAction::Paste)
    );

    let android_after = runtime.sessions().session_snapshot(&android_id)?;
    let pc_after = runtime.sessions().session_snapshot(&pc_id)?;
    let cli_after = runtime.sessions().session_snapshot(&cli_id)?;
    assert_eq!(android_after, android);
    assert_eq!(pc_after, pc);
    assert_eq!(cli_after, cli);
    Ok(())
}
