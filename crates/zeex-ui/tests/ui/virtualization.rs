use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use zeex_core::{
    ClientKind, CoreRuntime, MAX_DIRECTORY_ROWS, MountedVolumeSpec, SessionAction, SessionId,
    SessionSnapshot, VolumeId,
};
use zeex_ui::{
    AcceptOutcome, FocusKey, LayoutConfig, MAX_FOLDER_SCROLL_HISTORY_PER_TAB, PendingRequest,
    RecoveryAction, RowFocusPart, VirtualFolder,
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

static SEQ: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn create(name: &str) -> Result<Self> {
        let temp = if cfg!(target_os = "android") {
            Path::new("temp").to_owned()
        } else {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../temp")
        };
        fs::create_dir_all(&temp)?;
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = temp.join(format!(
            "virtual-folder-{name}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir(&root)?;
        Ok(Self(root))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn drive(
    runtime: &mut CoreRuntime,
    session: &SessionSnapshot,
    folder: &mut VirtualFolder,
    initial: PendingRequest,
) -> Result {
    let mut pending = Some(initial);
    let mut hops = 0_u32;
    while let Some(request) = pending.take() {
        hops += 1;
        assert!(hops <= 6, "recovery loop exceeded expected bound");
        match runtime.execute(request.command.clone()) {
            Ok(event) => {
                match folder.accept_page(request.generation, &request.command, session, &event) {
                    AcceptOutcome::Accepted { follow_up, .. } => pending = follow_up,
                    AcceptOutcome::IgnoredStale => return Err("unexpected stale rejection".into()),
                }
            }
            Err(error) => match folder.handle_error(request.generation, session, &error) {
                Some(RecoveryAction::Retry(next)) => pending = Some(next),
                Some(RecoveryAction::Failed) => {
                    return Err(format!("unrecovered error: {error}").into());
                }
                None => return Err("unexpected ignored error".into()),
            },
        }
    }
    Ok(())
}

#[test]
fn stale_pages_are_rejected_and_bounded_scroll_preserves_focus() -> Result {
    let scratch = Scratch::create("scroll")?;
    for i in 0..400_u32 {
        fs::write(scratch.0.join(format!("item-{i:04}.txt")), b"z")?;
    }
    let mut runtime = CoreRuntime::open(&scratch.0)?;
    let session = runtime
        .sessions_mut()
        .create_session(SessionId::new("pc")?, ClientKind::PcNative)?;

    let mut folder = VirtualFolder::new();
    let req0 = folder
        .sync_session(&session, 16, false)
        .ok_or("missing initial request")?;
    drive(&mut runtime, &session, &mut folder, req0)?;
    assert_eq!(folder.window().ok_or("missing window")?.total, 400);
    assert!(folder.window().ok_or("missing window")?.rows.len() <= MAX_DIRECTORY_ROWS as usize);
    assert_eq!(folder.focus().ok_or("missing focus")?.path, "item-0000.txt");

    let req_mid = folder
        .scroll_to(&session, 150, 16)
        .ok_or("expected mid scroll request")?;
    let stale_response = runtime.execute(req_mid.command.clone())?;
    let req_late = folder
        .scroll_to(&session, 320, 16)
        .ok_or("expected late scroll request")?;
    assert_eq!(
        folder.accept_page(
            req_mid.generation,
            &req_mid.command,
            &session,
            &stale_response
        ),
        AcceptOutcome::IgnoredStale
    );
    drive(&mut runtime, &session, &mut folder, req_late)?;
    let window = folder.window().ok_or("missing late window")?;
    assert!(window.covers(320, 16));
    assert!(window.rows.len() <= 48);
    assert_eq!(
        folder.focus().ok_or("missing preserved focus")?.path,
        "item-0000.txt"
    );

    assert!(folder.set_focus_by_path("item-0325.txt", RowFocusPart::Toggle));
    let sem = folder
        .semantics(LayoutConfig::new(360, 640, 150, true))
        .ok_or("missing semantics")?;
    assert_eq!(sem.focused_node_id.as_deref(), Some("toggle:item-0325.txt"));
    assert_eq!(
        folder.focused_activate_action(),
        Some(SessionAction::ToggleSelection {
            path: "item-0325.txt".into()
        })
    );
    assert_eq!(folder.move_focus(FocusKey::Left), None);
    assert_eq!(
        folder.focus().ok_or("missing row focus")?.part,
        RowFocusPart::Row
    );
    let end_scroll = folder.move_focus(FocusKey::End);
    assert!(end_scroll.is_some());
    if let Some(first) = end_scroll
        && let Some(req_end) = folder.scroll_to(&session, first, 16)
    {
        drive(&mut runtime, &session, &mut folder, req_end)?;
    }
    assert_eq!(
        folder.focus().ok_or("missing end focus")?.path,
        "item-0399.txt"
    );
    Ok(())
}

fn sync_folder(
    runtime: &mut CoreRuntime,
    session_id: &SessionId,
    folder: &mut VirtualFolder,
    visible: u32,
) -> Result {
    let snap = runtime.sessions().session_snapshot(session_id)?;
    let req = folder
        .sync_session(&snap, visible, true)
        .ok_or("missing sync request")?;
    drive(runtime, &snap, folder, req)
}

#[test]
fn exiting_scrolled_subfolders_restores_ancestor_positions_across_back_up_and_breadcrumb() -> Result
{
    let scratch = Scratch::create("ancestor-scroll")?;
    fs::create_dir_all(scratch.0.join("A/B"))?;
    for i in 0..40_u32 {
        fs::write(scratch.0.join(format!("root-{i:02}.txt")), b"r")?;
        fs::write(scratch.0.join(format!("A/a-{i:02}.txt")), b"a")?;
        fs::write(scratch.0.join(format!("A/B/b-{i:02}.txt")), b"b")?;
    }
    let mut runtime = CoreRuntime::open(&scratch.0)?;
    let id = SessionId::new("nav-scroll")?;
    let _ = runtime
        .sessions_mut()
        .create_session(id.clone(), ClientKind::Android)?;
    let mut folder = VirtualFolder::new();
    sync_folder(&mut runtime, &id, &mut folder, 16)?;
    assert_eq!(folder.first_visible(), 0);

    folder.remember_scroll(0, 0);
    runtime.sessions_mut().navigate_to(&id, "A")?;
    sync_folder(&mut runtime, &id, &mut folder, 16)?;
    assert_eq!(folder.first_visible(), 0);
    assert!(!folder.restored_scroll());

    folder.remember_scroll(39, -20);
    runtime.sessions_mut().handle_back_action(&id)?;
    sync_folder(&mut runtime, &id, &mut folder, 16)?;
    assert_eq!(folder.first_visible(), 0);
    assert_eq!(folder.top_px(), 0);
    assert!(folder.restored_scroll());

    folder.remember_scroll(12, -18);
    runtime.sessions_mut().navigate_to(&id, "A")?;
    sync_folder(&mut runtime, &id, &mut folder, 16)?;
    assert_eq!(folder.first_visible(), 0);
    assert_eq!(folder.top_px(), 0);

    folder.remember_scroll(21, -9);
    runtime.sessions_mut().navigate_to(&id, "A/B")?;
    sync_folder(&mut runtime, &id, &mut folder, 16)?;
    assert_eq!(folder.first_visible(), 0);

    folder.remember_scroll(38, -24);
    runtime.sessions_mut().navigate_up(&id)?;
    sync_folder(&mut runtime, &id, &mut folder, 16)?;
    assert_eq!(folder.first_visible(), 21);
    assert_eq!(folder.top_px(), -9);
    assert!(folder.restored_scroll());

    folder.remember_scroll(21, -9);
    runtime.sessions_mut().navigate_to(&id, "A/B")?;
    sync_folder(&mut runtime, &id, &mut folder, 16)?;
    assert_eq!(folder.first_visible(), 0);

    folder.remember_scroll(37, -15);
    runtime.sessions_mut().navigate_to_breadcrumb(&id, 0)?;
    sync_folder(&mut runtime, &id, &mut folder, 16)?;
    assert_eq!(folder.first_visible(), 12);
    assert_eq!(folder.top_px(), -18);
    assert!(folder.restored_scroll());

    folder.remember_scroll(12, -18);
    runtime.sessions_mut().navigate_to(&id, "A")?;
    sync_folder(&mut runtime, &id, &mut folder, 16)?;
    assert_eq!(folder.first_visible(), 0);
    Ok(())
}

#[test]
fn scroll_history_isolates_tabs_cleans_up_on_close_or_volume_switch_and_bounds_depth() -> Result {
    let scratch = Scratch::create("isolation-cleanup")?;
    let primary = scratch.0.join("primary");
    let sd = scratch.0.join("sd");
    fs::create_dir_all(primary.join("A/B"))?;
    fs::create_dir_all(&sd)?;
    for i in 0..30_u32 {
        fs::write(primary.join(format!("p-{i:02}.txt")), b"p")?;
        fs::write(primary.join(format!("A/a-{i:02}.txt")), b"a")?;
        fs::write(primary.join(format!("A/B/b-{i:02}.txt")), b"b")?;
        fs::write(sd.join(format!("s-{i:02}.txt")), b"s")?;
    }
    let mut runtime = CoreRuntime::open(&primary)?;
    runtime.sessions_mut().sync_volumes(vec![
        MountedVolumeSpec {
            volume_id: VolumeId::primary(),
            label: "Internal".into(),
            root_path: primary.clone(),
            is_primary: true,
            removable: false,
            capacity: None,
        },
        MountedVolumeSpec {
            volume_id: VolumeId::new("sd")?,
            label: "SD".into(),
            root_path: sd,
            is_primary: false,
            removable: true,
            capacity: None,
        },
    ])?;
    let id = SessionId::new("tabs-vol")?;
    let initial = runtime
        .sessions_mut()
        .create_session(id.clone(), ClientKind::Android)?;
    let tab1 = initial.active_tab_id;
    let mut folder = VirtualFolder::new();
    sync_folder(&mut runtime, &id, &mut folder, 12)?;

    folder.remember_scroll(7, -4);
    runtime.sessions_mut().navigate_to(&id, "A")?;
    sync_folder(&mut runtime, &id, &mut folder, 12)?;
    folder.remember_scroll(14, -8);
    runtime.sessions_mut().navigate_to(&id, "A/B")?;
    sync_folder(&mut runtime, &id, &mut folder, 12)?;

    folder.remember_scroll(25, -12);
    let tab2 = runtime.sessions_mut().open_tab(&id, "")?.tab_id;
    sync_folder(&mut runtime, &id, &mut folder, 12)?;
    assert_eq!(folder.first_visible(), 0);
    folder.remember_scroll(11, -3);
    runtime.sessions_mut().switch_tab(&id, &tab1)?;
    sync_folder(&mut runtime, &id, &mut folder, 12)?;
    assert_eq!(folder.first_visible(), 25);
    assert_eq!(folder.top_px(), -12);

    folder.remember_scroll(25, -12);
    runtime.sessions_mut().handle_back_action(&id)?;
    sync_folder(&mut runtime, &id, &mut folder, 12)?;
    assert_eq!(folder.first_visible(), 14);
    assert_eq!(folder.top_px(), -8);

    runtime.sessions_mut().close_tab(&id, &tab2)?;
    sync_folder(&mut runtime, &id, &mut folder, 12)?;
    assert_eq!(folder.remembered_history_len(&tab2), 0);

    folder.remember_scroll(14, -8);
    runtime
        .sessions_mut()
        .switch_volume(&id, &VolumeId::new("sd")?)?;
    sync_folder(&mut runtime, &id, &mut folder, 12)?;
    assert_eq!(folder.first_visible(), 0);
    assert_eq!(folder.remembered_history_len(&tab1), 0);

    let mut deep = primary.join("deep");
    fs::create_dir_all(&deep)?;
    for level in 0..(MAX_FOLDER_SCROLL_HISTORY_PER_TAB + 8) {
        deep.push(format!("d{level}"));
        fs::create_dir_all(&deep)?;
    }
    runtime
        .sessions_mut()
        .switch_volume(&id, &VolumeId::primary())?;
    sync_folder(&mut runtime, &id, &mut folder, 12)?;
    let mut rel = String::from("deep");
    for level in 0..(MAX_FOLDER_SCROLL_HISTORY_PER_TAB + 6) {
        folder.remember_scroll(u32::try_from(level).unwrap_or(0), 0);
        runtime.sessions_mut().navigate_to(&id, &rel)?;
        sync_folder(&mut runtime, &id, &mut folder, 12)?;
        let _ = write!(rel, "/d{level}");
    }
    assert!(folder.remembered_history_len(&tab1) <= MAX_FOLDER_SCROLL_HISTORY_PER_TAB);
    Ok(())
}

#[test]
fn large_virtualized_parent_restores_offset_directly_and_clamps_when_shrunk() -> Result {
    let scratch = Scratch::create("large-shrunk")?;
    fs::create_dir_all(scratch.0.join("000-Sub"))?;
    for i in 0..400_u32 {
        fs::write(scratch.0.join(format!("item-{i:04}.txt")), b"x")?;
    }
    for i in 0..30_u32 {
        fs::write(scratch.0.join(format!("000-Sub/sub-{i:02}.txt")), b"s")?;
    }
    let mut runtime = CoreRuntime::open(&scratch.0)?;
    let id = SessionId::new("large-nav")?;
    let _ = runtime
        .sessions_mut()
        .create_session(id.clone(), ClientKind::PcNative)?;
    let mut folder = VirtualFolder::new();
    sync_folder(&mut runtime, &id, &mut folder, 16)?;

    folder.remember_scroll(320, -10);
    runtime.sessions_mut().navigate_to(&id, "000-Sub")?;
    sync_folder(&mut runtime, &id, &mut folder, 16)?;
    assert_eq!(folder.first_visible(), 0);

    folder.remember_scroll(29, -5);
    runtime.sessions_mut().handle_back_action(&id)?;
    let snap = runtime.sessions().session_snapshot(&id)?;
    let restore_req = folder
        .sync_session(&snap, 16, true)
        .ok_or("missing restore request")?;
    assert_eq!(restore_req.first, 320);
    drive(&mut runtime, &snap, &mut folder, restore_req)?;
    assert_eq!(folder.first_visible(), 320);
    assert_eq!(folder.top_px(), -10);
    let restored_window = folder.window().ok_or("missing large window")?;
    assert!(restored_window.covers(320, 16));
    assert!(restored_window.rows.len() <= MAX_DIRECTORY_ROWS as usize);

    folder.remember_scroll(320, -10);
    runtime.sessions_mut().navigate_to(&id, "000-Sub")?;
    sync_folder(&mut runtime, &id, &mut folder, 16)?;

    for i in 25..400_u32 {
        fs::remove_file(scratch.0.join(format!("item-{i:04}.txt")))?;
    }
    folder.remember_scroll(28, -4);
    runtime.sessions_mut().handle_back_action(&id)?;
    sync_folder(&mut runtime, &id, &mut folder, 16)?;
    let shrunk_window = folder.window().ok_or("missing shrunk window")?;
    assert_eq!(shrunk_window.total, 26);
    assert_eq!(folder.first_visible(), 10);
    assert_eq!(folder.top_px(), 0);
    assert!(shrunk_window.covers(folder.first_visible(), 16));
    Ok(())
}
