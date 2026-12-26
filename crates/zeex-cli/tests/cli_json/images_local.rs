use std::error::Error;
use std::fs;

use serde_json::Value;
use zeex_core::{
    ClientKind, CoreCommand, CoreEvent, CoreRuntime, FsChangeKind, ImageFormat, JpegRotationMode,
    PreviewRequest, RotationDirection, SessionEvent, SessionId,
};

use crate::support::{
    TempTestDir, TestResult, data_str, encode_cli_test_jpeg, encode_cli_test_png, run_cli_json_err,
    run_cli_json_ok,
};

fn verify_cli_image_dispatch_png_and_errors(
    root_arg: &str,
    initial_rgba_bytes: &[u8],
) -> TestResult {
    let rotate_left_cmd = serde_json::to_string(&CoreCommand::RotateImage {
        session_id: SessionId::new("cli-agent")?,
        path: String::from("photos/camera.jpg"),
        direction: RotationDirection::Left90,
    })?;
    let dispatched_left = run_cli_json_ok(&[
        "--json",
        "dispatch",
        "--root",
        root_arg,
        "--command-json",
        &rotate_left_cmd,
    ])?;
    assert_eq!(data_str(&dispatched_left, "type"), Some("image_rotated"));

    let preview_cmd = serde_json::to_string(&CoreCommand::LoadImagePreview {
        session_id: SessionId::new("cli-agent")?,
        path: String::from("photos/camera.jpg"),
        request: PreviewRequest::new(32, 32),
    })?;
    let restored_payload = run_cli_json_ok(&[
        "--json",
        "dispatch",
        "--root",
        root_arg,
        "--command-json",
        &preview_cmd,
    ])?;
    let restored_event: CoreEvent = serde_json::from_value(
        restored_payload
            .get("data")
            .cloned()
            .ok_or("missing data in dispatch preview response")?,
    )?;
    let CoreEvent::ImagePreviewLoaded {
        preview: restored_preview,
        ..
    } = restored_event
    else {
        return Err("expected restored ImagePreviewLoaded event".into());
    };
    assert_eq!(restored_preview.rgba_bytes, initial_rgba_bytes);

    let png_rotated = run_cli_json_ok(&[
        "--json",
        "image-rotate",
        "--local",
        root_arg,
        "--session-id",
        "cli-agent",
        "--path",
        "photos/sprite.png",
        "--direction",
        "left",
    ])?;
    let CoreEvent::ImageRotated {
        report: png_report, ..
    } = serde_json::from_value(
        png_rotated
            .get("data")
            .cloned()
            .ok_or("missing data in PNG image-rotate response")?,
    )?
    else {
        return Err("expected PNG ImageRotated event".into());
    };
    assert_eq!(png_report.format, ImageFormat::Png);
    assert_eq!((png_report.width, png_report.height), (16, 32));

    let unsupported = run_cli_json_err(&[
        "--json",
        "image-inspect",
        "--local",
        root_arg,
        "--path",
        "photos/notes.txt",
    ])?;
    assert_eq!(
        data_str(&unsupported, "code"),
        Some("unsupported_image_format")
    );

    let corrupt = run_cli_json_err(&[
        "--json",
        "image-preview",
        "--local",
        root_arg,
        "--path",
        "photos/corrupt.png",
    ])?;
    assert_eq!(data_str(&corrupt, "code"), Some("invalid_image_data"));
    Ok(())
}

fn verify_cli_inspect_and_preview(root_arg: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let inspected = run_cli_json_ok(&[
        "--json",
        "image-inspect",
        "--local",
        root_arg,
        "--session-id",
        "cli-agent",
        "--path",
        "photos/camera.jpg",
    ])?;
    assert_eq!(data_str(&inspected, "type"), Some("image_inspected"));
    let inspect_event: CoreEvent = serde_json::from_value(
        inspected
            .get("data")
            .cloned()
            .ok_or("missing data in image-inspect response")?,
    )?;
    let CoreEvent::ImageInspected { metadata, .. } = inspect_event else {
        return Err("expected ImageInspected event".into());
    };
    assert_eq!(metadata.format, ImageFormat::Jpeg);
    assert_eq!((metadata.display_width, metadata.display_height), (64, 32));

    let preview_payload = run_cli_json_ok(&[
        "--json",
        "image-preview",
        "--local",
        root_arg,
        "--session-id",
        "cli-agent",
        "--path",
        "photos/camera.jpg",
        "--max-width",
        "32",
        "--max-height",
        "32",
    ])?;
    assert_eq!(
        data_str(&preview_payload, "type"),
        Some("image_preview_loaded")
    );
    assert!(
        preview_payload
            .get("data")
            .and_then(|value| value.get("preview"))
            .and_then(|value| value.get("rgbaBytes"))
            .and_then(Value::as_str)
            .is_some()
    );
    let initial_preview_event: CoreEvent = serde_json::from_value(
        preview_payload
            .get("data")
            .cloned()
            .ok_or("missing data in image-preview response")?,
    )?;
    let CoreEvent::ImagePreviewLoaded {
        preview: initial_preview,
        ..
    } = initial_preview_event
    else {
        return Err("expected ImagePreviewLoaded event".into());
    };
    assert_eq!((initial_preview.width, initial_preview.height), (32, 16));
    assert_eq!(initial_preview.rgba_bytes.len(), 32 * 16 * 4);
    Ok(initial_preview.rgba_bytes)
}

#[test]
fn cli_image_inspect_preview_rotate_and_dispatch_match_core_contracts() -> TestResult {
    let temp = TempTestDir::create("image-commands")?;
    fs::create_dir_all(temp.path().join("photos"))?;
    fs::write(
        temp.path().join("photos").join("camera.jpg"),
        encode_cli_test_jpeg(64, 32)?,
    )?;
    fs::write(
        temp.path().join("photos").join("sprite.png"),
        encode_cli_test_png(32, 16)?,
    )?;
    fs::write(temp.path().join("photos").join("notes.txt"), b"hello")?;
    fs::write(
        temp.path().join("photos").join("corrupt.png"),
        b"\x89PNG\r\n\x1a\nbroken",
    )?;
    let root_arg = temp.path().to_string_lossy().into_owned();

    let observer_id = SessionId::new("android-observer")?;
    {
        let mut runtime = CoreRuntime::open_persisted(temp.path())?;
        let _ = runtime
            .sessions_mut()
            .create_session(observer_id.clone(), ClientKind::Android)?;
        runtime.save_persisted_state()?;
    }

    let initial_rgba_bytes = verify_cli_inspect_and_preview(&root_arg)?;

    let rotated_right = run_cli_json_ok(&[
        "--json",
        "image-rotate",
        "--local",
        &root_arg,
        "--session-id",
        "cli-agent",
        "--path",
        "photos/camera.jpg",
        "--direction",
        "right",
    ])?;
    let right_event: CoreEvent = serde_json::from_value(
        rotated_right
            .get("data")
            .cloned()
            .ok_or("missing data in image-rotate response")?,
    )?;
    let CoreEvent::ImageRotated { report, .. } = right_event else {
        return Err("expected ImageRotated event".into());
    };
    assert_eq!(
        report.jpeg_rotation_mode,
        Some(JpegRotationMode::LosslessDct)
    );
    assert_eq!((report.width, report.height), (32, 64));

    {
        let mut persisted_runtime = CoreRuntime::open_persisted(temp.path())?;
        let observer_events = persisted_runtime
            .sessions_mut()
            .drain_events(&observer_id)?;
        assert!(observer_events.iter().any(|event| matches!(
            event,
            SessionEvent::FsChanged(change)
                if change.kind == FsChangeKind::Modified
                    && change.origin_session_id.as_str() == "cli-agent"
                    && change.affected_paths == vec![String::from("photos/camera.jpg")]
                    && change.parent_directories == vec![String::from("photos")]
        )));
    }

    verify_cli_image_dispatch_png_and_errors(&root_arg, &initial_rgba_bytes)
}
