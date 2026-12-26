#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use zeex_core::{
    ClientKind, CoreEvent, CoreRuntime, MAX_DIRECTORY_ROWS, SessionAction, SessionId,
    SessionSnapshot,
};
use zeex_ui::{
    AcceptOutcome, FocusKey, LayoutConfig, PendingRequest, RecoveryAction, RowFocusPart,
    VirtualFolder,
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

#[test]
fn revision_change_shrink_empty_and_rejected_command_recover_focus() -> Result {
    let scratch = Scratch::create("recover")?;
    for i in 10..210_u32 {
        fs::write(scratch.0.join(format!("file-{i:04}.txt")), b"z")?;
    }
    let mut runtime = CoreRuntime::open(&scratch.0)?;
    let id = SessionId::new("android")?;
    let session = runtime
        .sessions_mut()
        .create_session(id.clone(), ClientKind::Android)?;

    let mut folder = VirtualFolder::new();
    let req0 = folder
        .sync_session(&session, 16, false)
        .ok_or("missing init")?;
    drive(&mut runtime, &session, &mut folder, req0)?;

    let req_mid = folder
        .scroll_to(&session, 120, 16)
        .ok_or("missing mid scroll")?;
    drive(&mut runtime, &session, &mut folder, req_mid)?;
    let target = "file-0135.txt";
    assert!(folder.set_focus_by_path(target, RowFocusPart::Toggle));
    let before_rev = folder.window().ok_or("missing before")?.revision.clone();

    fs::write(scratch.0.join("file-0001.txt"), b"new")?;
    fs::write(scratch.0.join("file-0002.txt"), b"new")?;
    let req_after_insert = folder
        .sync_session(&session, 16, false)
        .ok_or("missing insert sync")?;
    drive(&mut runtime, &session, &mut folder, req_after_insert)?;
    assert_ne!(
        folder.window().ok_or("missing after insert")?.revision,
        before_rev
    );
    let focus_after_insert = folder.focus().ok_or("missing focus after insert")?;
    assert_eq!(focus_after_insert.path, target);
    assert_eq!(focus_after_insert.fallback_index, 127);
    assert_eq!(focus_after_insert.part, RowFocusPart::Toggle);

    let rejected = zeex_core::CoreCommand::Session {
        session_id: id.clone(),
        action: SessionAction::NavigateTo {
            path: "does-not-exist".into(),
        },
    };
    assert!(runtime.execute(rejected).is_err());
    let refreshed_session = runtime.sessions().session_snapshot(&id)?;
    let req_after_reject = folder
        .sync_session(&refreshed_session, 16, true)
        .ok_or("missing reject sync")?;
    drive(
        &mut runtime,
        &refreshed_session,
        &mut folder,
        req_after_reject,
    )?;
    assert_eq!(
        folder.focus().ok_or("missing focus after reject")?.path,
        target
    );

    for i in 20..210_u32 {
        fs::remove_file(scratch.0.join(format!("file-{i:04}.txt")))?;
    }
    let shrink_config = LayoutConfig::new(360, 640, 150, true);
    let req_shrink = folder
        .sync_session(
            &refreshed_session,
            shrink_config.metrics().visible_rows,
            true,
        )
        .ok_or("missing shrink sync")?;
    drive(&mut runtime, &refreshed_session, &mut folder, req_shrink)?;
    let shrunk = folder.window().ok_or("missing shrunk window")?;
    assert_eq!(shrunk.total, 12);
    assert_eq!(shrunk.offset, 0);
    let shrunk_focus = folder.focus().ok_or("missing shrunk focus")?;
    assert_eq!(shrunk_focus.fallback_index, 11);
    assert_eq!(shrunk_focus.path, "file-0019.txt");

    let sem = folder.semantics(shrink_config).ok_or("missing semantics")?;
    assert_eq!(sem.focused_node_id.as_deref(), Some("toggle:file-0019.txt"));

    for entry in fs::read_dir(&scratch.0)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            fs::remove_file(entry.path())?;
        }
    }
    let req_empty = folder
        .sync_session(&refreshed_session, 16, true)
        .ok_or("missing empty sync")?;
    drive(&mut runtime, &refreshed_session, &mut folder, req_empty)?;
    assert_eq!(folder.window().ok_or("missing empty window")?.total, 0);
    assert!(folder.focus().is_none());
    let empty_sem = folder
        .semantics(LayoutConfig::new(360, 640, 100, false))
        .ok_or("missing empty semantics")?;
    assert_eq!(empty_sem.nodes, Vec::new());
    assert!(empty_sem.focused_node_id.is_none());

    let _ = CoreEvent::SessionState {
        snapshot: refreshed_session,
    };
    Ok(())
}
