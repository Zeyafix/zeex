use std::error::Error;
use std::fs;
use std::path::Path;

use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder, SamplingFactor};
use serde_json::Value;
use zeex_client::Client;
use zeex_core::{
    CoreCommand, CoreEvent, OpenedTextDocument, RotationDirection, SessionId, StorageRoot,
    TextDocumentSaveMode, TransportSecurityMode, TrashItemId,
};
use zeex_protocol::PairingChallengeKind;
use zeex_server::server::PcAccessServer;

use crate::support::{
    CliSession, TestResult, assert_cli_command_rejected, data_type, pair_windows_client_via_qr,
    start_tls_server,
};

fn make_test_jpeg(width: u16, height: u16) -> TestResult<Vec<u8>> {
    let mut output = Vec::new();
    let mut encoder = JpegEncoder::new(&mut output, 90);
    encoder.set_sampling_factor(SamplingFactor::F_1_1);
    let mut rgb = Vec::with_capacity(usize::from(width) * usize::from(height) * 3);
    for y in 0..height {
        for x in 0..width {
            let r = u8::try_from((u32::from(x) * 16) % 256).unwrap_or(0);
            let g = u8::try_from((u32::from(y) * 24) % 256).unwrap_or(0);
            rgb.extend_from_slice(&[r, g, 200]);
        }
    }
    encoder.encode(&rgb, width, height, JpegColorType::Rgb)?;
    Ok(output)
}

async fn verify_conflict_cancel_and_trash_restore(
    server: &PcAccessServer,
    phone_id: &SessionId,
    windows: &Client,
    cli: &mut CliSession,
    storage: &Path,
) -> TestResult {
    let created = cli
        .send_and_recv(r#"{"type":"create_directory","path":"work"}"#)
        .await?;
    assert_eq!(data_type(&created), Some("entry_created"));

    fs::write(storage.join("work/source.txt"), b"source-body")?;
    fs::write(storage.join("work/target.txt"), b"keep-original")?;

    windows
        .execute(&CoreCommand::RenameEntry {
            session_id: windows.session_id().clone(),
            from_path: "work/source.txt".into(),
            to_path: "work/renamed.txt".into(),
        })
        .await?;
    fs::write(storage.join("docs/target.txt"), b"incoming-copy")?;

    let CoreEvent::ConflictRequired { conflict_id, .. } = server
        .execute_phone_command(CoreCommand::CopyEntries {
            session_id: phone_id.clone(),
            sources: vec!["docs/target.txt".into()],
            destination_dir: "work".into(),
            conflict_resolution: None,
        })
        .await?
    else {
        return Err("expected conflict on copy".into());
    };
    let cancelled = server
        .execute_phone_command(CoreCommand::CancelConflict {
            session_id: phone_id.clone(),
            conflict_id,
        })
        .await?;
    assert!(matches!(cancelled, CoreEvent::ConflictCancelled { .. }));
    assert_eq!(fs::read(storage.join("work/target.txt"))?, b"keep-original");

    let CoreEvent::TrashItemsMoved { items, .. } = windows
        .execute(&CoreCommand::MoveToTrash {
            session_id: windows.session_id().clone(),
            paths: vec!["work/renamed.txt".into()],
        })
        .await?
    else {
        return Err("expected move to trash".into());
    };
    let trash_id = items.first().ok_or("missing trashed item")?.id.clone();
    assert!(!storage.join("work/renamed.txt").exists());

    let cli_trash = cli.send_and_recv(r#"{"type":"list_trash"}"#).await?;
    let found_in_cli = cli_trash
        .pointer("/data/items")
        .and_then(Value::as_array)
        .is_some_and(|entries| {
            entries
                .iter()
                .any(|item| item.get("id").and_then(Value::as_str) == Some(trash_id.as_str()))
        });
    assert!(found_in_cli);

    server
        .execute_phone_command(CoreCommand::RestoreFromTrash {
            session_id: phone_id.clone(),
            item_ids: vec![TrashItemId::new(trash_id.as_str())?],
            conflict_resolution: None,
        })
        .await?;
    assert_eq!(fs::read(storage.join("work/renamed.txt"))?, b"source-body");
    Ok(())
}

async fn verify_text_crlf_and_image_rotation_parity(
    server: &PcAccessServer,
    phone_id: &SessionId,
    windows: &Client,
    cli: &mut CliSession,
    storage: &Path,
) -> TestResult {
    fs::write(storage.join("work/crlf.txt"), b"alpha\r\nbeta\r\n")?;
    let CoreEvent::TextDocumentOpened {
        outcome:
            OpenedTextDocument::Editable {
                document_id: win_doc,
                ..
            },
        ..
    } = windows
        .execute(&CoreCommand::OpenTextDocument {
            session_id: windows.session_id().clone(),
            path: "work/crlf.txt".into(),
            max_editable_bytes: None,
            window_bytes: None,
        })
        .await?
    else {
        return Err("expected editable text document".into());
    };

    let cli_open = cli
        .send_and_recv(r#"{"type":"open_text_document","path":"work/crlf.txt"}"#)
        .await?;
    let cli_stale_doc = cli_open
        .pointer("/data/outcome/documentId")
        .and_then(Value::as_str)
        .ok_or("missing cli document id")?
        .to_owned();

    windows
        .execute(&CoreCommand::UpdateTextDocument {
            session_id: windows.session_id().clone(),
            document_id: win_doc.clone(),
            content: "alpha\nbeta\nwindows".into(),
        })
        .await?;
    windows
        .execute(&CoreCommand::SaveTextDocument {
            session_id: windows.session_id().clone(),
            document_id: win_doc.clone(),
            mode: TextDocumentSaveMode::StrictRevision,
        })
        .await?;
    windows
        .execute(&CoreCommand::CloseTextDocument {
            session_id: windows.session_id().clone(),
            document_id: win_doc,
        })
        .await?;

    let cli_update = serde_json::json!({
        "type": "update_text_document",
        "documentId": cli_stale_doc,
        "content": "stale-edit",
    });
    assert_eq!(
        data_type(&cli.send_and_recv(&cli_update.to_string()).await?),
        Some("text_document_updated")
    );
    let cli_stale_save = serde_json::json!({
        "type": "save_text_document",
        "documentId": cli_stale_doc,
        "mode": "strict_revision",
    });
    let conflict_reply = cli.send_and_recv(&cli_stale_save.to_string()).await?;
    assert_eq!(
        data_type(&conflict_reply),
        Some("text_document_external_conflict")
    );
    let cli_close = serde_json::json!({
        "type": "close_text_document",
        "documentId": cli_stale_doc,
    });
    let _ = cli.send_and_recv(&cli_close.to_string()).await?;
    assert_eq!(
        fs::read(storage.join("work/crlf.txt"))?,
        b"alpha\r\nbeta\r\nwindows"
    );
    verify_image_rotation_parity(server, phone_id, windows, cli, storage).await
}

async fn verify_image_rotation_parity(
    server: &PcAccessServer,
    phone_id: &SessionId,
    windows: &Client,
    cli: &mut CliSession,
    storage: &Path,
) -> TestResult {
    fs::write(storage.join("media/rect.jpg"), make_test_jpeg(16, 8)?)?;
    windows
        .execute(&CoreCommand::RotateImage {
            session_id: windows.session_id().clone(),
            path: "media/photo.png".into(),
            direction: RotationDirection::Right90,
        })
        .await?;
    let cli_png_back = cli
        .send_and_recv(r#"{"type":"rotate_image","path":"media/photo.png","direction":"left90"}"#)
        .await?;
    assert_eq!(data_type(&cli_png_back), Some("image_rotated"));
    let CoreEvent::ImageInspected {
        metadata: png_meta, ..
    } = server
        .execute_phone_command(CoreCommand::InspectImage {
            session_id: phone_id.clone(),
            path: "media/photo.png".into(),
        })
        .await?
    else {
        return Err("expected png metadata".into());
    };
    assert_eq!((png_meta.display_width, png_meta.display_height), (4, 2));

    let cli_jpg_rot = cli
        .send_and_recv(r#"{"type":"rotate_image","path":"media/rect.jpg","direction":"right90"}"#)
        .await?;
    assert_eq!(data_type(&cli_jpg_rot), Some("image_rotated"));
    server
        .execute_phone_command(CoreCommand::RotateImage {
            session_id: phone_id.clone(),
            path: "media/rect.jpg".into(),
            direction: RotationDirection::Left90,
        })
        .await?;
    let CoreEvent::ImageInspected {
        metadata: jpg_meta, ..
    } = windows
        .execute(&CoreCommand::InspectImage {
            session_id: windows.session_id().clone(),
            path: "media/rect.jpg".into(),
        })
        .await?
    else {
        return Err("expected jpeg metadata".into());
    };
    assert_eq!((jpg_meta.display_width, jpg_meta.display_height), (16, 8));
    Ok(())
}

async fn verify_single_use_and_expiring_download_tokens(server: &PcAccessServer) -> TestResult {
    let now = PcAccessServer::now_unix_secs();
    let leaf = server.leaf_sha256_bytes().await;
    let leaf_hex = leaf.map(|bytes| {
        bytes.iter().fold(String::with_capacity(64), |mut acc, b| {
            use std::fmt::Write as _;
            let _ = write!(acc, "{b:02x}");
            acc
        })
    });
    let (token_session_id, issued, expiring) = server
        .with_auth_mut(|auth| {
            let challenge = auth.create_pairing_challenge(
                "127.0.0.1",
                PairingChallengeKind::Qr,
                "DownloadTokenCheck",
                TransportSecurityMode::Tls,
                None,
                leaf,
                now,
            )?;
            let nonce = challenge
                .verification_nonce
                .as_deref()
                .ok_or("missing qr nonce")?;
            auth.approve_pairing_challenge(
                &challenge.challenge_id,
                Some(nonce),
                leaf_hex.as_deref(),
                None,
                leaf,
                now,
            )?;
            let zeex_server::auth::PairingClaimOutcome::Approved(session) = auth
                .claim_pairing_challenge(
                    "127.0.0.1",
                    &challenge.challenge_id,
                    &challenge.claim_secret,
                    now,
                )?
            else {
                return Err("expected approved claim".into());
            };
            let bound = auth.bind_ws_connection(&session.bearer_token, now)?;
            let first = auth.issue_download_token(
                &session.bearer_token,
                &bound.ws_binding_token,
                "work/uploaded.bin",
                false,
                now,
            )?;
            let second = auth.issue_download_token(
                &session.bearer_token,
                &bound.ws_binding_token,
                "work/uploaded.bin",
                false,
                now,
            )?;
            Ok::<_, Box<dyn Error>>((session.summary.session_id, first, second))
        })
        .await?;
    server
        .with_auth_mut(|auth| {
            auth.consume_download_token(&issued.token, "work/uploaded.bin", false, now)
        })
        .await?;
    let second_use = server
        .with_auth_mut(|auth| {
            auth.consume_download_token(&issued.token, "work/uploaded.bin", false, now)
        })
        .await;
    assert!(second_use.is_err());

    let expired = server
        .with_auth_mut(|auth| {
            auth.consume_download_token(
                &expiring.token,
                "work/uploaded.bin",
                false,
                expiring.expires_at_unix_secs.saturating_add(1),
            )
        })
        .await;
    assert!(expired.is_err());
    let _ = server.revoke_session(&token_session_id).await;
    Ok(())
}

async fn verify_transfers_path_confinement_and_single_use_downloads(
    server: &PcAccessServer,
    phone_id: &SessionId,
    url: &str,
    pin: &str,
    windows: &Client,
    cli: &mut CliSession,
    pc_local: &Path,
) -> TestResult {
    let payload: Vec<u8> = (0..=255).cycle().take(131_077).collect();
    fs::write(pc_local.join("upload.bin"), &payload)?;

    cli.send(r#"{"type":"upload_file","path":"upload.bin","destination":"work/uploaded.bin"}"#)?;
    loop {
        let reply = cli.next_non_update().await?;
        if data_type(&reply) == Some("upload_finished") {
            break;
        }
    }

    let win_local = StorageRoot::new(pc_local)?;
    windows
        .download_file(
            "work/uploaded.bin",
            &win_local,
            "win-downloaded.bin",
            None,
            |_| Ok(()),
        )
        .await?;
    assert_eq!(fs::read(pc_local.join("win-downloaded.bin"))?, payload);

    assert!(
        windows
            .download_file("../escape.bin", &win_local, "escape.bin", None, |_| Ok(()))
            .await
            .is_err()
    );
    assert_cli_command_rejected(
        server,
        phone_id,
        url,
        pin,
        r#"{"type":"download_file","path":"../escape.bin","destination":"escape.bin"}"#,
        Some(pc_local),
        "invalid_path",
    )
    .await?;

    verify_single_use_and_expiring_download_tokens(server).await?;

    windows
        .download_folder("work", &win_local, "win-work.zip", |_| Ok(()))
        .await?;
    cli.send(r#"{"type":"download_folder","path":"work","destination":"cli-work.zip"}"#)?;
    loop {
        let reply = cli.next_non_update().await?;
        if data_type(&reply) == Some("folder_downloaded") {
            break;
        }
    }
    let win_zip = fs::read(pc_local.join("win-work.zip"))?;
    let cli_zip = fs::read(pc_local.join("cli-work.zip"))?;
    assert!(win_zip.starts_with(b"PK\x03\x04"));
    assert!(cli_zip.starts_with(b"PK\x03\x04"));
    assert!(
        win_zip
            .windows(b"uploaded.bin".len())
            .any(|chunk| chunk == b"uploaded.bin")
    );
    assert!(
        cli_zip
            .windows(b"uploaded.bin".len())
            .any(|chunk| chunk == b"uploaded.bin")
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn equivalent_file_text_image_and_transfer_operations_are_reversible_across_clients()
-> TestResult {
    let (dir, server, url, pin, phone_id) = start_tls_server("operations").await?;
    let storage = dir.path().join("storage");
    let pc_local = dir.path().join("pc-local");
    fs::create_dir(&pc_local)?;

    let windows = pair_windows_client_via_qr(&server, &url, &phone_id).await?;
    let mut cli = CliSession::spawn_and_approve(
        &server,
        &phone_id,
        &url,
        Some(&pin),
        Some(&pc_local),
        Some(&pc_local),
    )
    .await?;

    verify_conflict_cancel_and_trash_restore(&server, &phone_id, &windows, &mut cli, &storage)
        .await?;
    verify_text_crlf_and_image_rotation_parity(&server, &phone_id, &windows, &mut cli, &storage)
        .await?;
    verify_transfers_path_confinement_and_single_use_downloads(
        &server, &phone_id, &url, &pin, &windows, &mut cli, &pc_local,
    )
    .await?;

    let _ = cli.send(r#"{"type":"disconnect"}"#);
    let _ = cli.finish_async().await?;
    windows.disconnect().await;
    server.disable().await;
    Ok(())
}
