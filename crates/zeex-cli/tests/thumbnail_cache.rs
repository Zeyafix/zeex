use std::fs;
use std::io::Cursor;
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use zeex_client::{Client, Endpoint};
use zeex_core::{
    CoreCommand, CoreEvent, CoreRuntime, SessionAction, SessionId, ThumbnailDiskCacheSettings,
};
use zeex_server::auth::QrPairingPayload;
use zeex_server::server::{PcAccessCoordinator, PcAccessServer};
use zeex_server::transport::NetworkIdentity;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TempRoot(std::path::PathBuf);

impl TempRoot {
    fn create(label: &str) -> TestResult<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../temp")
            .join(format!(
                "zeex-cli-thumb-{label}-{}-{stamp}",
                std::process::id()
            ));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli_json(args: &[&str]) -> TestResult<(bool, Value)> {
    let output = Command::new(env!("CARGO_BIN_EXE_zeex-cli"))
        .args(args)
        .output()?;
    let raw = if output.stdout.is_empty() {
        &output.stderr
    } else {
        &output.stdout
    };
    let parsed: Value = serde_json::from_slice(raw)?;
    Ok((output.status.success(), parsed))
}

fn root_str(path: &Path) -> TestResult<&str> {
    path.to_str()
        .ok_or_else(|| "temp path is not valid UTF-8".into())
}

fn make_png(width: u32, height: u32) -> TestResult<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(Cursor::new(&mut out), width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        let data = vec![120_u8; usize::try_from(width)? * usize::try_from(height)? * 3];
        writer.write_image_data(&data)?;
    }
    Ok(out)
}

#[test]
fn cli_local_thumbnail_cache_status_set_persist_and_clear() -> TestResult {
    let temp = TempRoot::create("local")?;
    let root = root_str(&temp.0)?;
    fs::write(temp.0.join("sample.png"), make_png(128, 128)?)?;

    let (ok, initial) = run_cli_json(&["--json", "thumbnail-cache", "status", "--root", root])?;
    assert!(ok, "status failed: {initial}");
    assert_eq!(
        initial
            .pointer("/data/status/enabled")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        initial
            .pointer("/data/status/maxBytes")
            .and_then(Value::as_u64),
        Some(128 * 1024 * 1024)
    );

    let (ok, updated) = run_cli_json(&[
        "--json",
        "thumbnail-cache",
        "set",
        "--root",
        root,
        "--max-mib",
        "64",
        "--enabled",
        "false",
    ])?;
    assert!(ok, "set failed: {updated}");
    assert_eq!(
        updated
            .pointer("/data/status/enabled")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        updated
            .pointer("/data/status/maxBytes")
            .and_then(Value::as_u64),
        Some(64 * 1024 * 1024)
    );

    let (ok, persisted) = run_cli_json(&["--json", "thumbnail-cache", "status", "--root", root])?;
    assert!(ok, "persisted status failed: {persisted}");
    assert_eq!(
        persisted
            .pointer("/data/status/enabled")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        persisted
            .pointer("/data/status/maxBytes")
            .and_then(Value::as_u64),
        Some(64 * 1024 * 1024)
    );

    let (ok, cleared) = run_cli_json(&["--json", "thumbnail-cache", "clear", "--root", root])?;
    assert!(ok, "clear failed: {cleared}");
    assert_eq!(
        cleared
            .pointer("/data/status/usedBytes")
            .and_then(Value::as_u64),
        Some(0)
    );
    Ok(())
}

async fn start_seeded_server_and_pair() -> TestResult<(TempRoot, PcAccessServer, SessionId, Client)>
{
    let temp = TempRoot::create("remote")?;
    let storage = temp.0.join("storage");
    let state_dir = temp.0.join("state");
    fs::create_dir_all(&storage)?;
    fs::write(storage.join("cover.png"), make_png(160, 160)?)?;

    let mut runtime = CoreRuntime::open_with_state_dir(&storage, &state_dir)?;
    runtime.enable_internal_thumbnail_disk_cache()?;
    let seed_session = SessionId::new("seed-local")?;
    let tab_id = match runtime.execute(CoreCommand::Session {
        session_id: seed_session.clone(),
        action: SessionAction::GetSnapshot,
    })? {
        CoreEvent::SessionState { snapshot } => snapshot.active_tab_id,
        other => return Err(format!("unexpected event: {other:?}").into()),
    };
    let _ = runtime.execute(CoreCommand::LoadEntryThumbnail {
        session_id: seed_session,
        tab_id,
        path: "cover.png".into(),
        max_size: 160,
    })?;
    runtime.flush_thumbnail_disk_cache()?;

    let phone_session = SessionId::new("phone-main")?;
    let server = PcAccessServer::new(
        PcAccessCoordinator::with_state_dir(temp.0.join("pc-state"))?,
        runtime,
    );
    let mut settings = server.settings().await;
    settings.bind_host = Ipv4Addr::LOCALHOST.to_string();
    settings.port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port();
    server.update_settings(settings).await?;
    server
        .enable(NetworkIdentity::new(
            "test-phone",
            vec![Ipv4Addr::LOCALHOST.into()],
        )?)
        .await?;
    let addr = server.local_addr().await.ok_or("missing addr")?;
    let endpoint_url = format!("https://{addr}");

    let pending = Endpoint::start_qr_pairing(&endpoint_url, None, Some("PC Test".into())).await?;
    let parsed = QrPairingPayload::parse(pending.qr_payload())?;
    let _ = server
        .execute_phone_command(CoreCommand::ApprovePcPairing {
            session_id: phone_session.clone(),
            challenge_id: parsed.challenge_id,
            verification_nonce: Some(parsed.verification_nonce),
            observed_cert_sha256: parsed.cert_sha256,
            client_label: Some("PC Test".into()),
        })
        .await?;
    let remote_client = pending
        .claim()
        .await?
        .ok_or("expected approved remote client")?;
    Ok((temp, server, phone_session, remote_client))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_client_and_phone_sessions_share_one_authoritative_thumbnail_disk_cache()
-> TestResult {
    let (_temp, server, phone_session, remote_client) = start_seeded_server_and_pair().await?;
    let remote_session = remote_client.session_id().clone();

    let CoreEvent::ThumbnailDiskCacheStatusReported { status, .. } = remote_client
        .execute(&CoreCommand::GetThumbnailDiskCacheStatus {
            session_id: remote_session.clone(),
        })
        .await?
    else {
        return Err("expected remote status".into());
    };
    assert_eq!(status.entry_count, 1);
    assert!(status.used_bytes > 0);
    assert!(status.enabled);

    let CoreEvent::ThumbnailDiskCacheUpdated { status, .. } = remote_client
        .execute(&CoreCommand::UpdateThumbnailDiskCacheSettings {
            session_id: remote_session.clone(),
            settings: ThumbnailDiskCacheSettings {
                enabled: false,
                max_bytes: 32 * 1024 * 1024,
            },
        })
        .await?
    else {
        return Err("expected remote update".into());
    };
    assert!(!status.enabled);
    assert_eq!(status.max_bytes, 32 * 1024 * 1024);

    let CoreEvent::ThumbnailDiskCacheCleared {
        removed_entries,
        status,
        ..
    } = remote_client
        .execute(&CoreCommand::ClearThumbnailDiskCache {
            session_id: remote_session,
        })
        .await?
    else {
        return Err("expected remote clear".into());
    };
    assert_eq!(removed_entries, 1);
    assert_eq!(status.used_bytes, 0);
    assert_eq!(status.entry_count, 0);

    let CoreEvent::ThumbnailDiskCacheStatusReported { status, .. } = server
        .execute_phone_command(CoreCommand::GetThumbnailDiskCacheStatus {
            session_id: phone_session,
        })
        .await?
    else {
        return Err("expected phone status".into());
    };
    assert!(!status.enabled);
    assert_eq!(status.max_bytes, 32 * 1024 * 1024);
    assert_eq!(status.entry_count, 0);
    assert_eq!(status.used_bytes, 0);

    server.disable().await;
    Ok(())
}
