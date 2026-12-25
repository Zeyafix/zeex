use std::fs;
use std::sync::Arc;

use zeex_core::{
    ClientKind, ClipboardMode, ConflictOperation, ConflictPolicy, ConflictResolution, CoreCommand,
    CoreEvent, SessionId, TransferEntryOutcome,
};

use crate::support::{
    LiveCommandClient, TempTestDir, TestResult, post_command_https, setup_live_server,
};

async fn assert_command_auth_and_session_binding(
    client: &LiveCommandClient,
    session_id: &SessionId,
) -> TestResult {
    let (unauth_status, _) = post_command_https(
        client.addr,
        Arc::clone(&client.client_config),
        None,
        None,
        &CoreCommand::ListTrash {
            session_id: session_id.clone(),
        },
    )
    .await?;
    assert_eq!(unauth_status, 401);

    let (missing_binding_status, _) = post_command_https(
        client.addr,
        Arc::clone(&client.client_config),
        Some(&client.bearer_token),
        None,
        &CoreCommand::ListTrash {
            session_id: session_id.clone(),
        },
    )
    .await?;
    assert_eq!(missing_binding_status, 403);

    let (wrong_binding_status, _) = post_command_https(
        client.addr,
        Arc::clone(&client.client_config),
        Some(&client.bearer_token),
        Some("zx_wsb_forged_binding"),
        &CoreCommand::ListTrash {
            session_id: session_id.clone(),
        },
    )
    .await?;
    assert_eq!(wrong_binding_status, 403);

    let other = SessionId::new("pc-spoofed-other-client")?;
    for command in [
        CoreCommand::ListTrash {
            session_id: other.clone(),
        },
        CoreCommand::Session {
            session_id: other.clone(),
            action: zeex_core::SessionAction::GetSnapshot,
        },
        CoreCommand::DrainSessionEvents { session_id: other },
    ] {
        let (spoofed_status, _) = post_command_https(
            client.addr,
            Arc::clone(&client.client_config),
            Some(&client.bearer_token),
            Some(&client.ws_binding_token),
            &command,
        )
        .await?;
        assert_eq!(spoofed_status, 403);
    }
    let CoreEvent::SessionState { snapshot } = client
        .execute(&CoreCommand::Session {
            session_id: session_id.clone(),
            action: zeex_core::SessionAction::GetSnapshot,
        })
        .await?
    else {
        return Err("expected PC session state".into());
    };
    assert_eq!(snapshot.client_kind, ClientKind::PcNative);
    assert_eq!(&snapshot.session_id, session_id);
    Ok(())
}

#[tokio::test]
async fn live_https_commands_endpoint_executes_conflict_aware_copy_paste_trash_and_restore()
-> TestResult {
    let state_dir = TempTestDir::create("state")?;
    let storage_dir = TempTestDir::create("storage")?;
    fs::create_dir_all(storage_dir.path().join("src"))?;
    fs::create_dir_all(storage_dir.path().join("dst"))?;
    fs::write(storage_dir.path().join("src").join("notes.txt"), b"v2-http")?;
    fs::write(storage_dir.path().join("dst").join("notes.txt"), b"v1-disk")?;

    let (server, client) = setup_live_server(state_dir.path(), storage_dir.path()).await?;
    let session_id = client.session_id.clone();
    assert_command_auth_and_session_binding(&client, &session_id).await?;

    let CoreEvent::TransferCompleted { entries, .. } = client
        .execute(&CoreCommand::CopyEntries {
            session_id: session_id.clone(),
            sources: vec![String::from("src/notes.txt")],
            destination_dir: String::from("dst"),
            conflict_resolution: Some(ConflictResolution {
                policy: ConflictPolicy::Overwrite,
                apply_to_all: false,
            }),
        })
        .await?
    else {
        return Err("expected TransferCompleted over HTTPS".into());
    };
    let Some(TransferEntryOutcome::Copied {
        overwritten_trash_item_id: Some(replaced_trash_id),
        ..
    }) = entries.first()
    else {
        return Err("expected Copied outcome with overwrittenTrashItemId".into());
    };
    assert_eq!(
        fs::read(storage_dir.path().join("dst").join("notes.txt"))?,
        b"v2-http"
    );

    let _ = client
        .execute(&CoreCommand::SetClipboard {
            session_id: session_id.clone(),
            mode: ClipboardMode::Copy,
            paths: vec![String::from("src/notes.txt")],
        })
        .await?;

    let CoreEvent::ConflictRequired {
        conflict_id,
        prompt,
        ..
    } = client
        .execute(&CoreCommand::PasteClipboard {
            session_id: session_id.clone(),
            destination_dir: String::from("dst"),
            conflict_resolution: None,
        })
        .await?
    else {
        return Err("expected ConflictRequired on PasteClipboard".into());
    };
    assert_eq!(prompt.operation, ConflictOperation::Copy);

    let resolved = client
        .execute(&CoreCommand::ResolveConflict {
            session_id: session_id.clone(),
            conflict_id,
            resolution: ConflictResolution {
                policy: ConflictPolicy::Rename,
                apply_to_all: false,
            },
        })
        .await?;
    assert!(matches!(resolved, CoreEvent::TransferCompleted { .. }));
    assert_eq!(
        fs::read(storage_dir.path().join("dst").join("notes (1).txt"))?,
        b"v2-http"
    );

    let restored = client
        .execute(&CoreCommand::RestoreFromTrash {
            session_id,
            item_ids: vec![replaced_trash_id.clone()],
            conflict_resolution: Some(ConflictResolution {
                policy: ConflictPolicy::Overwrite,
                apply_to_all: false,
            }),
        })
        .await?;
    assert!(matches!(restored, CoreEvent::TrashRestored { .. }));
    assert_eq!(
        fs::read(storage_dir.path().join("dst").join("notes.txt"))?,
        b"v1-disk"
    );

    let _ = server.disable().await;
    Ok(())
}
