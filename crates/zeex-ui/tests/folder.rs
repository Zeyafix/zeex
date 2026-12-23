#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;
use zeex_core::{
    ClientKind, CoreCommand, CoreEvent, CoreRuntime, FolderContextAction, MAX_DIRECTORY_ROWS,
    SessionAction, SessionId, SessionSnapshot,
};
use zeex_ui::FolderView;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn snapshot(event: CoreEvent) -> Result<SessionSnapshot> {
    match event {
        CoreEvent::SessionState { snapshot } | CoreEvent::BackHandled { snapshot, .. } => {
            Ok(snapshot)
        }
        _ => Err("missing session snapshot".into()),
    }
}

fn check_selection(runtime: &mut CoreRuntime, view: FolderView<'_>) -> Result {
    let paths = vec!["Работа".to_owned(), "Заявка.txt".to_owned()];
    for (action, count) in [
        (
            SessionAction::SelectOnly {
                path: paths.first().ok_or("missing path")?.clone(),
            },
            1,
        ),
        (SessionAction::SelectMany { paths }, 2),
        (SessionAction::ClearSelection, 0),
        (SessionAction::SelectAll, 2),
        (SessionAction::Back, 0),
    ] {
        let state = snapshot(runtime.execute(view.action(action))?)?;
        let tab = state.active_tab().ok_or("missing active tab")?;
        assert_eq!(tab.selection.len(), count);
        assert_eq!(tab.current_path, "");
    }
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

    let rejected = view.action(SessionAction::NavigateTo {
        path: "missing".into(),
    });
    assert!(runtime.execute(rejected).is_err());
    assert_eq!(
        runtime.sessions().session_snapshot(&initial.session_id)?,
        *initial
    );
    let selected = snapshot(runtime.execute(file.toggle_selection())?)?;
    assert!(!file.selected());
    let updated = FolderView::new(&selected).ok_or("missing selection")?;
    let marked = updated
        .page(&window, &next)
        .ok_or("missing selected page")?
        .rows()
        .next()
        .ok_or("no selected file")?;
    assert!(marked.selected());
    let copied = snapshot(runtime.execute(updated.action(SessionAction::CopySelected))?)?;
    let copied_view = FolderView::new(&copied).ok_or("missing clipboard")?;
    assert!(
        copied_view
            .session()
            .context_actions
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
        cleared
            .active_tab()
            .ok_or("missing tab")?
            .selection
            .is_empty()
    );

    let opened = snapshot(runtime.execute(folder.open_folder().ok_or("no folder command")?)?)?;
    let nested = FolderView::new(&opened).ok_or("missing folder")?;
    assert_eq!(
        nested
            .active_tab()
            .breadcrumbs
            .last()
            .ok_or("no path")?
            .name,
        "Работа"
    );
    assert!(nested.page(&request, &response).is_none());
    let empty = nested.first_page(u32::MAX);
    assert!(
        matches!(&empty, CoreCommand::ListDirectoryRange { range, .. } if range.limit == MAX_DIRECTORY_ROWS)
    );
    let listed = runtime.execute(empty.clone())?;
    assert_eq!(
        nested
            .page(&empty, &listed)
            .ok_or("missing empty page")?
            .total(),
        0
    );
    let back = snapshot(runtime.execute(nested.action(SessionAction::Back))?)?;
    assert_eq!(back.active_tab().ok_or("missing root")?.current_path, "");
    Ok(())
}

#[test]
fn android_pc_and_cli_share_bounded_rows_and_confirmed_selection() -> Result {
    let temp = if cfg!(target_os = "android") {
        Path::new("temp").to_owned()
    } else {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../temp")
    };
    let root = temp.join(format!("folder-view-{}", std::process::id()));
    fs::create_dir_all(root.parent().ok_or("missing temp")?)?;
    fs::create_dir(&root)?;
    fs::create_dir(root.join("Работа"))?;
    fs::write(root.join("Заявка.txt"), "data")?;
    let mut runtime = CoreRuntime::open(&root)?;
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
    drop(runtime);
    fs::remove_dir_all(root)?;
    Ok(())
}
