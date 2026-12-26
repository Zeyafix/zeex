use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;
use tokio::time::timeout;
use zeex_client::{Client, SessionUpdate, SessionUpdates};
use zeex_core::{CoreCommand, CoreEvent, SessionAction, StorageRoot};
use zeex_server::server::PcAccessServer;

use crate::support::{
    CliSession, TestResult, data_type, pair_windows_client_via_qr, start_tls_server,
};

fn parity_volume_spec(
    id: &str,
    label: &str,
    root_path: PathBuf,
    is_primary: bool,
    removable: bool,
    cap: (u64, u64),
) -> TestResult<zeex_core::MountedVolumeSpec> {
    Ok(zeex_core::MountedVolumeSpec {
        volume_id: zeex_core::VolumeId::new(id)?,
        label: label.into(),
        root_path,
        is_primary,
        removable,
        capacity: Some(zeex_core::VolumeCapacity::new(cap.0, cap.1)),
    })
}

async fn verify_unmount_heals_clients(
    server: &PcAccessServer,
    p_spec: zeex_core::MountedVolumeSpec,
    windows: &Client,
    win_updates: &mut SessionUpdates<'_>,
) -> TestResult {
    let _ = server.sync_volumes(vec![p_spec]).await?;
    let mut saw_win_volumes_changed = false;
    for _ in 0..8 {
        if let Ok(Ok(SessionUpdate::VolumesChanged { volumes })) =
            timeout(Duration::from_secs(5), win_updates.recv()).await
        {
            assert_eq!(volumes.len(), 1);
            saw_win_volumes_changed = true;
            break;
        }
    }
    assert!(saw_win_volumes_changed);

    let CoreEvent::VolumesListed {
        volumes: remaining,
        active_volume_id,
        ..
    } = windows
        .execute(&CoreCommand::ListVolumes {
            session_id: windows.session_id().clone(),
        })
        .await?
    else {
        return Err("expected healed VolumesListed".into());
    };
    assert_eq!(remaining.len(), 1);
    assert_eq!(active_volume_id, zeex_core::VolumeId::primary());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_volume_switching_transfers_and_unmount_match_across_clients() -> TestResult {
    let (dir, server, url, pin, phone_id) = start_tls_server("volumes-parity").await?;
    let primary = dir.path().join("storage");
    let sd = dir.path().join("sd-card");
    let pc_local = dir.path().join("pc-local");
    fs::create_dir(&sd)?;
    fs::create_dir(&pc_local)?;
    fs::write(primary.join("phone-only.txt"), b"on-primary")?;
    fs::write(sd.join("card-note.txt"), b"from-sd-card")?;
    fs::write(pc_local.join("upload.txt"), b"pc-to-sd")?;

    let p_spec = parity_volume_spec(
        "primary",
        "Internal storage",
        primary,
        true,
        false,
        (100_000_000, 40_000_000),
    )?;
    let sd_spec = parity_volume_spec(
        "sd-card",
        "SD Card",
        sd.clone(),
        false,
        true,
        (64_000_000, 8_000_000),
    )?;
    let _ = server.sync_volumes(vec![p_spec.clone(), sd_spec]).await?;

    let windows = pair_windows_client_via_qr(&server, &url, &phone_id).await?;
    let mut win_updates = windows.subscribe()?;
    let mut cli = CliSession::spawn_and_approve(
        &server,
        &phone_id,
        &url,
        Some(&pin),
        Some(&pc_local),
        Some(&pc_local),
    )
    .await?;

    let CoreEvent::VolumesListed { volumes, .. } = server
        .execute_phone_command(CoreCommand::ListVolumes {
            session_id: phone_id.clone(),
        })
        .await?
    else {
        return Err("expected phone VolumesListed".into());
    };
    assert_eq!(volumes.len(), 2);

    let cli_vols = cli.send_and_recv(r#"{"type":"list_volumes"}"#).await?;
    assert_eq!(data_type(&cli_vols), Some("volumes_listed"));
    assert_eq!(
        cli_vols
            .pointer("/data/volumes")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(2)
    );

    let _ = windows
        .execute(&CoreCommand::Session {
            session_id: windows.session_id().clone(),
            action: SessionAction::SwitchVolume {
                volume_id: zeex_core::VolumeId::new("sd-card")?,
            },
        })
        .await?;
    let win_local = StorageRoot::new(&pc_local)?;
    windows
        .download_file(
            "card-note.txt",
            &win_local,
            "downloaded-sd.txt",
            None,
            |_| Ok(()),
        )
        .await?;
    assert_eq!(
        fs::read(pc_local.join("downloaded-sd.txt"))?,
        b"from-sd-card"
    );
    let _ = windows
        .upload_file(&win_local, "upload.txt", "upload.txt", None, |_| Ok(()))
        .await?;
    assert_eq!(fs::read(sd.join("upload.txt"))?, b"pc-to-sd");

    let cli_switched = cli
        .send_and_recv(
            r#"{"type":"session","action":{"type":"switch_volume","volumeId":"sd-card"}}"#,
        )
        .await?;
    assert_eq!(
        cli_switched
            .pointer("/data/snapshot/tabs/0/volumeId")
            .and_then(Value::as_str),
        Some("sd-card")
    );

    verify_unmount_heals_clients(&server, p_spec, &windows, &mut win_updates).await?;

    let _ = cli.send(r#"{"type":"disconnect"}"#);
    let _ = cli.finish_async().await?;
    windows.disconnect().await;
    server.disable().await;
    Ok(())
}
