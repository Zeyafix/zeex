use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::{CoreCommand, CoreEvent, CoreRuntime, SessionAction, SessionId, TabActiveView};
use zeex_ui::{Navigation, TabViewKind};

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zeex-ui-tabviews-{prefix}-{nanos}-{seq}"));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn navigation_tiles_project_folder_text_dirty_and_image_tab_views()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("nav")?;
    fs::create_dir_all(dir.0.join("Docs"))?;
    fs::write(dir.0.join("Docs/notes.txt"), b"hello")?;
    fs::write(dir.0.join("Docs/photo.png"), b"png")?;

    let mut rt = CoreRuntime::open(&dir.0)?;
    let sid = SessionId::new("ui-tabs")?;

    let CoreEvent::TextDocumentOpened { outcome, .. } =
        rt.execute(CoreCommand::OpenTextDocument {
            session_id: sid.clone(),
            path: "Docs/notes.txt".into(),
            max_editable_bytes: None,
            window_bytes: None,
        })?
    else {
        return Err("expected text opened".into());
    };
    let zeex_core::OpenedTextDocument::Editable { document_id, .. } = outcome else {
        return Err("expected editable text".into());
    };
    rt.execute(CoreCommand::UpdateTextDocument {
        session_id: sid.clone(),
        document_id,
        content: "edited".into(),
    })?;

    rt.execute(CoreCommand::OpenTab {
        session_id: sid.clone(),
        path: "Docs".into(),
    })?;
    rt.execute(CoreCommand::Session {
        session_id: sid.clone(),
        action: SessionAction::OpenImageView {
            path: "Docs/photo.png".into(),
        },
    })?;

    rt.execute(CoreCommand::OpenTab {
        session_id: sid.clone(),
        path: "Docs".into(),
    })?;

    let CoreEvent::SessionState { snapshot } = rt.execute(CoreCommand::Session {
        session_id: sid,
        action: SessionAction::GetSnapshot,
    })?
    else {
        return Err("expected session snapshot".into());
    };
    let nav = Navigation::from_session(&snapshot).ok_or("missing navigation")?;
    assert_eq!(nav.tabs.len(), 3);
    assert_eq!(nav.active_view, TabActiveView::Folder);

    let first = nav.tabs.first().ok_or("first tab")?;
    assert_eq!(first.view_kind, TabViewKind::Text);
    assert_eq!(first.title, "notes.txt");
    assert!(first.dirty);
    assert!(first.subtitle.contains("Unsaved text"));

    let second = nav.tabs.get(1).ok_or("second tab")?;
    assert_eq!(second.view_kind, TabViewKind::Image);
    assert_eq!(second.title, "photo.png");
    assert!(!second.dirty);
    assert!(second.subtitle.contains("Image"));

    let third = nav.tabs.get(2).ok_or("third tab")?;
    assert_eq!(third.view_kind, TabViewKind::Folder);
    assert_eq!(third.title, "Docs");
    assert!(!third.dirty);
    Ok(())
}
