use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use zeex_core::{ClipboardMode, CoreCommand, CoreEvent, CoreRuntime, SessionId, ZeexError};

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zeex-clip-{prefix}-{nanos}-{seq}"));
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
fn clipboard_get_and_remove_entry_enforce_normalization_empty_cleanup_and_session_isolation()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("iso")?;
    fs::create_dir_all(dir.0.join("Docs"))?;
    fs::write(dir.0.join("Docs/a.txt"), b"alpha")?;
    fs::write(dir.0.join("Docs/b.txt"), b"beta")?;

    let mut runtime = CoreRuntime::open(&dir.0)?;
    let session_a = SessionId::new("session-a")?;
    let session_b = SessionId::new("session-b")?;

    let initial = runtime.execute(CoreCommand::GetClipboard {
        session_id: session_a.clone(),
    })?;
    assert!(matches!(
        initial,
        CoreEvent::ClipboardUpdated {
            clipboard: None,
            ..
        }
    ));

    let _ = runtime.execute(CoreCommand::SetClipboard {
        session_id: session_a.clone(),
        mode: ClipboardMode::Cut,
        paths: vec!["Docs/a.txt".into(), "Docs/b.txt".into()],
    })?;

    let b_view = runtime.execute(CoreCommand::GetClipboard {
        session_id: session_b.clone(),
    })?;
    assert!(matches!(
        b_view,
        CoreEvent::ClipboardUpdated {
            clipboard: None,
            ..
        }
    ));
    let b_remove = runtime.execute(CoreCommand::RemoveClipboardEntry {
        session_id: session_b,
        path: "Docs/a.txt".into(),
    });
    assert!(matches!(b_remove, Err(ZeexError::NotFound { .. })));

    let a_view = runtime.execute(CoreCommand::GetClipboard {
        session_id: session_a.clone(),
    })?;
    let CoreEvent::ClipboardUpdated {
        clipboard: Some(clip),
        ..
    } = a_view
    else {
        return Err("expected session A clipboard".into());
    };
    assert_eq!(clip.mode, ClipboardMode::Cut);
    assert_eq!(clip.entries, vec!["Docs/a.txt", "Docs/b.txt"]);

    for bad in ["./Docs/a.txt", "/Docs/a.txt", "Docs//a.txt"] {
        let rejected = runtime.execute(CoreCommand::RemoveClipboardEntry {
            session_id: session_a.clone(),
            path: bad.into(),
        });
        assert!(matches!(rejected, Err(ZeexError::InvalidPath { .. })));
    }

    let after_first = runtime.execute(CoreCommand::RemoveClipboardEntry {
        session_id: session_a.clone(),
        path: "Docs/a.txt".into(),
    })?;
    let CoreEvent::ClipboardUpdated {
        clipboard: Some(remaining),
        ..
    } = after_first
    else {
        return Err("expected one item remaining".into());
    };
    assert_eq!(remaining.entries, vec!["Docs/b.txt"]);

    let missing = runtime.execute(CoreCommand::RemoveClipboardEntry {
        session_id: session_a.clone(),
        path: "Docs/a.txt".into(),
    });
    assert!(matches!(missing, Err(ZeexError::NotFound { .. })));

    let after_last = runtime.execute(CoreCommand::RemoveClipboardEntry {
        session_id: session_a,
        path: "Docs/b.txt".into(),
    })?;
    assert!(matches!(
        after_last,
        CoreEvent::ClipboardUpdated {
            clipboard: None,
            ..
        }
    ));
    Ok(())
}
