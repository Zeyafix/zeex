use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::{
    CoreCommand, CoreEvent, CoreRuntime, OpenedTextDocument, SessionAction, SessionId,
    SessionSnapshot, TabActiveView, TabId, ZeexError,
};

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zeex-tabviews-{prefix}-{nanos}-{seq}"));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct FiveTabFixture {
    _dir: TempDir,
    rt: CoreRuntime,
    sid: SessionId,
    doc_a: String,
    doc_b: String,
    tabs: Vec<TabId>,
}

fn open_editable(
    rt: &mut CoreRuntime,
    sid: &SessionId,
    path: &str,
) -> Result<(String, zeex_core::TextEditorSnapshot), Box<dyn std::error::Error>> {
    let CoreEvent::TextDocumentOpened {
        outcome:
            OpenedTextDocument::Editable {
                document_id,
                snapshot,
            },
        ..
    } = rt.execute(CoreCommand::OpenTextDocument {
        session_id: sid.clone(),
        path: path.into(),
        max_editable_bytes: None,
        window_bytes: None,
    })?
    else {
        return Err(format!("expected editable doc for {path}").into());
    };
    Ok((document_id, snapshot))
}

fn open_tab(
    rt: &mut CoreRuntime,
    sid: &SessionId,
    path: &str,
) -> Result<TabId, Box<dyn std::error::Error>> {
    let CoreEvent::TabOpened { tab_id, .. } = rt.execute(CoreCommand::OpenTab {
        session_id: sid.clone(),
        path: path.into(),
    })?
    else {
        return Err("expected TabOpened".into());
    };
    Ok(tab_id)
}

fn get_snapshot(
    rt: &mut CoreRuntime,
    sid: &SessionId,
) -> Result<SessionSnapshot, Box<dyn std::error::Error>> {
    let CoreEvent::SessionState { snapshot } = rt.execute(CoreCommand::Session {
        session_id: sid.clone(),
        action: SessionAction::GetSnapshot,
    })?
    else {
        return Err("expected SessionState".into());
    };
    Ok(snapshot)
}

fn setup_five_tab_fixture() -> Result<FiveTabFixture, Box<dyn std::error::Error>> {
    let dir = TempDir::new("five")?;
    fs::create_dir_all(dir.0.join("Docs"))?;
    fs::write(dir.0.join("Docs/a.txt"), b"alpha")?;
    fs::write(dir.0.join("Docs/b.txt"), b"beta")?;
    fs::write(dir.0.join("Docs/c.png"), b"png-c")?;
    fs::write(dir.0.join("Docs/d.png"), b"png-d")?;

    let mut rt = CoreRuntime::open(&dir.0)?;
    let sid = SessionId::new("tab-view-session")?;
    let (doc_a, _) = open_editable(&mut rt, &sid, "Docs/a.txt")?;
    rt.execute(CoreCommand::UpdateTextDocument {
        session_id: sid.clone(),
        document_id: doc_a.clone(),
        content: "alpha-edited".into(),
    })?;
    let tab1 = get_snapshot(&mut rt, &sid)?.active_tab_id;
    let tab2 = open_tab(&mut rt, &sid, "Docs")?;
    let (doc_b, _) = open_editable(&mut rt, &sid, "Docs/b.txt")?;
    let tab3 = open_tab(&mut rt, &sid, "Docs")?;
    rt.execute(CoreCommand::Session {
        session_id: sid.clone(),
        action: SessionAction::OpenImageView {
            path: "Docs/c.png".into(),
        },
    })?;
    let tab4 = open_tab(&mut rt, &sid, "Docs")?;
    rt.execute(CoreCommand::Session {
        session_id: sid.clone(),
        action: SessionAction::OpenImageView {
            path: "Docs/d.png".into(),
        },
    })?;
    let tab5 = open_tab(&mut rt, &sid, "Docs")?;
    Ok(FiveTabFixture {
        _dir: dir,
        rt,
        sid,
        doc_a,
        doc_b,
        tabs: vec![tab1, tab2, tab3, tab4, tab5],
    })
}

#[test]
fn per_tab_views_preserve_independent_text_image_and_folder_state_across_five_tabs()
-> Result<(), Box<dyn std::error::Error>> {
    let mut fx = setup_five_tab_fixture()?;
    let snapshot = get_snapshot(&mut fx.rt, &fx.sid)?;
    assert_eq!(snapshot.tabs.len(), 5);
    assert_eq!(snapshot.active_tab_id, *fx.tabs.get(4).ok_or("tab5")?);
    assert_eq!(
        snapshot.tabs.first().map(|t| &t.active_view),
        Some(&TabActiveView::TextEditor {
            path: "Docs/a.txt".into(),
            document_id: Some(fx.doc_a.clone()),
            read_only: false,
            window_offset_bytes: 0,
            is_dirty: true,
        })
    );
    assert_eq!(
        snapshot.tabs.get(1).map(|t| &t.active_view),
        Some(&TabActiveView::TextEditor {
            path: "Docs/b.txt".into(),
            document_id: Some(fx.doc_b.clone()),
            read_only: false,
            window_offset_bytes: 0,
            is_dirty: false,
        })
    );
    assert_eq!(
        snapshot.tabs.get(2).map(|t| &t.active_view),
        Some(&TabActiveView::ImageViewer {
            path: "Docs/c.png".into()
        })
    );
    assert_eq!(
        snapshot.tabs.get(3).map(|t| &t.active_view),
        Some(&TabActiveView::ImageViewer {
            path: "Docs/d.png".into()
        })
    );
    assert_eq!(
        snapshot.tabs.get(4).map(|t| &t.active_view),
        Some(&TabActiveView::Folder)
    );
    Ok(())
}

#[test]
fn duplicate_open_reuses_tab_and_close_or_return_cleans_up_documents_reversibly()
-> Result<(), Box<dyn std::error::Error>> {
    let mut fx = setup_five_tab_fixture()?;
    let other = SessionId::new("other-session")?;

    let (reused_id, reused_snap) = open_editable(&mut fx.rt, &fx.sid, "Docs/a.txt")?;
    assert_eq!(reused_id, fx.doc_a);
    assert_eq!(reused_snap.content, "alpha-edited");
    assert!(reused_snap.is_dirty);
    assert_eq!(
        get_snapshot(&mut fx.rt, &fx.sid)?.active_tab_id,
        *fx.tabs.first().ok_or("tab1")?
    );

    let foreign = fx.rt.execute(CoreCommand::GetTextDocument {
        session_id: other,
        document_id: fx.doc_a.clone(),
    });
    assert!(matches!(foreign, Err(ZeexError::PermissionDenied { .. })));

    let CoreEvent::TextDocumentUpdated {
        snapshot: fetched, ..
    } = fx.rt.execute(CoreCommand::GetTextDocument {
        session_id: fx.sid.clone(),
        document_id: fx.doc_a,
    })?
    else {
        return Err("expected fetched doc_a".into());
    };
    assert_eq!(fetched.content, "alpha-edited");
    assert!(fetched.can_undo);

    fx.rt.execute(CoreCommand::CloseTab {
        session_id: fx.sid.clone(),
        tab_id: fx.tabs.get(1).ok_or("tab2")?.clone(),
    })?;
    assert!(matches!(
        fx.rt.execute(CoreCommand::GetTextDocument {
            session_id: fx.sid.clone(),
            document_id: fx.doc_b,
        }),
        Err(ZeexError::NotFound { .. })
    ));

    fx.rt.execute(CoreCommand::Session {
        session_id: fx.sid.clone(),
        action: SessionAction::SwitchTab {
            tab_id: fx.tabs.get(2).ok_or("tab3")?.clone(),
        },
    })?;
    let CoreEvent::SessionState {
        snapshot: back_snap,
    } = fx.rt.execute(CoreCommand::Session {
        session_id: fx.sid.clone(),
        action: SessionAction::ReturnToFolder,
    })?
    else {
        return Err("expected snapshot after return".into());
    };
    assert_eq!(
        back_snap.active_tab().map(|t| &t.active_view),
        Some(&TabActiveView::Folder)
    );

    fx.rt.execute(CoreCommand::CloseTab {
        session_id: fx.sid.clone(),
        tab_id: fx.tabs.get(3).ok_or("tab4")?.clone(),
    })?;
    let CoreEvent::SessionState { snapshot: reopened } = fx.rt.execute(CoreCommand::Session {
        session_id: fx.sid,
        action: SessionAction::ReopenLastClosedTab,
    })?
    else {
        return Err("expected reopened snapshot".into());
    };
    assert_eq!(
        reopened.active_tab().map(|t| t.current_path.as_str()),
        Some("Docs")
    );
    Ok(())
}
