use std::fs;
use std::path::PathBuf;

use zeex_core::{
    CoreCommand, CoreEvent, CoreRuntime, ImageNavigationDirection, SessionAction, SessionId,
    TabActiveView,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!(
            "zeex-img-nav-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn step(
    runtime: &mut CoreRuntime,
    session: &SessionId,
    current_path: &str,
    direction: ImageNavigationDirection,
) -> Result<(Option<String>, zeex_core::ImageSiblings), Box<dyn std::error::Error>> {
    let CoreEvent::ImageSiblingStepped {
        target_path,
        siblings,
        ..
    } = runtime.execute(CoreCommand::StepImageSibling {
        session_id: session.clone(),
        current_path: current_path.into(),
        direction,
    })?
    else {
        return Err("expected ImageSiblingStepped".into());
    };
    Ok((target_path, siblings))
}

#[test]
fn image_siblings_follow_directory_order_and_step_reversibly_across_boundaries()
-> Result<(), Box<dyn std::error::Error>> {
    let root = TempDir::new("order")?;
    let photos = root.0.join("photos");
    fs::create_dir_all(photos.join("sub.png"))?;
    fs::write(photos.join("01-notes.txt"), b"not an image")?;
    fs::write(photos.join("alpha.png"), b"png")?;
    fs::write(photos.join("Beta.jpg"), b"jpg")?;
    fs::write(photos.join("gamma.webp"), b"webp")?;
    fs::write(photos.join("video.mp4"), b"mp4")?;

    let mut runtime = CoreRuntime::open_persisted(&root.0)?;
    let session = SessionId::new("img-nav-order")?;
    let _ = runtime.execute(CoreCommand::Session {
        session_id: session.clone(),
        action: SessionAction::NavigateTo {
            path: "photos".into(),
        },
    })?;

    let CoreEvent::ImageSiblingsResolved { siblings, .. } =
        runtime.execute(CoreCommand::ResolveImageSiblings {
            session_id: session.clone(),
            path: "photos/alpha.png".into(),
        })?
    else {
        return Err("expected ImageSiblingsResolved".into());
    };
    assert_eq!(siblings.position, 1);
    assert_eq!(siblings.total, 3);
    assert_eq!(siblings.previous_path, None);
    assert_eq!(siblings.next_path.as_deref(), Some("photos/Beta.jpg"));

    let (boundary_prev, still_first) = step(
        &mut runtime,
        &session,
        "photos/alpha.png",
        ImageNavigationDirection::Previous,
    )?;
    assert_eq!(boundary_prev, None);
    assert_eq!(still_first.position, 1);

    let (stepped_second, second) = step(
        &mut runtime,
        &session,
        "photos/alpha.png",
        ImageNavigationDirection::Next,
    )?;
    assert_eq!(stepped_second.as_deref(), Some("photos/Beta.jpg"));
    assert_eq!(second.position, 2);
    assert_eq!(second.previous_path.as_deref(), Some("photos/alpha.png"));
    assert_eq!(second.next_path.as_deref(), Some("photos/gamma.webp"));

    let snapshot = runtime.sessions().session_snapshot(&session)?;
    assert_eq!(
        snapshot.active_tab().map(|t| &t.active_view),
        Some(&TabActiveView::ImageViewer {
            path: "photos/Beta.jpg".into(),
        })
    );

    let (stepped_third, third) = step(
        &mut runtime,
        &session,
        "photos/Beta.jpg",
        ImageNavigationDirection::Next,
    )?;
    assert_eq!(stepped_third.as_deref(), Some("photos/gamma.webp"));
    assert_eq!(third.position, 3);
    assert_eq!(third.next_path, None);

    let (boundary_next, _) = step(
        &mut runtime,
        &session,
        "photos/gamma.webp",
        ImageNavigationDirection::Next,
    )?;
    assert_eq!(boundary_next, None);

    let (back_to_second, _) = step(
        &mut runtime,
        &session,
        "photos/gamma.webp",
        ImageNavigationDirection::Previous,
    )?;
    assert_eq!(back_to_second.as_deref(), Some("photos/Beta.jpg"));

    let (back_to_first, _) = step(
        &mut runtime,
        &session,
        "photos/Beta.jpg",
        ImageNavigationDirection::Previous,
    )?;
    assert_eq!(back_to_first.as_deref(), Some("photos/alpha.png"));
    Ok(())
}

#[test]
fn image_stepping_recovers_when_sibling_or_current_image_is_deleted_concurrently()
-> Result<(), Box<dyn std::error::Error>> {
    let root = TempDir::new("deleted")?;
    fs::write(root.0.join("a.png"), b"a")?;
    fs::write(root.0.join("b.png"), b"b")?;
    fs::write(root.0.join("c.png"), b"c")?;

    let mut runtime = CoreRuntime::open_persisted(&root.0)?;
    let session = SessionId::new("img-nav-del")?;
    let _ = runtime.execute(CoreCommand::Session {
        session_id: session.clone(),
        action: SessionAction::GetSnapshot,
    })?;

    fs::remove_file(root.0.join("b.png"))?;

    let CoreEvent::ImageSiblingStepped {
        target_path: skipped_to_c,
        siblings,
        ..
    } = runtime.execute(CoreCommand::StepImageSibling {
        session_id: session.clone(),
        current_path: "a.png".into(),
        direction: ImageNavigationDirection::Next,
    })?
    else {
        return Err("expected ImageSiblingStepped".into());
    };
    assert_eq!(skipped_to_c.as_deref(), Some("c.png"));
    assert_eq!(siblings.position, 2);
    assert_eq!(siblings.total, 2);

    let CoreEvent::ImageSiblingStepped {
        target_path: recovered_next,
        ..
    } = runtime.execute(CoreCommand::StepImageSibling {
        session_id: session.clone(),
        current_path: "b.png".into(),
        direction: ImageNavigationDirection::Next,
    })?
    else {
        return Err("expected ImageSiblingStepped".into());
    };
    assert_eq!(recovered_next.as_deref(), Some("c.png"));

    let CoreEvent::ImageSiblingStepped {
        target_path: recovered_prev,
        ..
    } = runtime.execute(CoreCommand::StepImageSibling {
        session_id: session,
        current_path: "b.png".into(),
        direction: ImageNavigationDirection::Previous,
    })?
    else {
        return Err("expected ImageSiblingStepped".into());
    };
    assert_eq!(recovered_prev.as_deref(), Some("a.png"));
    Ok(())
}
