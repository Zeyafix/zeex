use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use png::{BitDepth, ColorType as PngColorType, Compression, Encoder as PngEncoder};
use rustls::ClientConfig;
use rustls_pki_types::ServerName;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use zeex_core::{
    ClientKind, CoreCommand, CoreEvent, FsChangeKind, ImageFormat, JpegRotationMode,
    PreviewRequest, RotationDirection, SessionEvent, SessionId, ZeexError,
};
use zeex_server::api::ApiEnvelope;
use zeex_server::server::{ApiErrorResponse, MAX_INFLIGHT_RESPONSE_BYTES, WS_BINDING_HEADER_NAME};

use crate::support::{
    LiveCommandClient, TempTestDir, TestResult, encode_server_test_jpeg, post_command_https,
    setup_live_server,
};

fn encode_server_test_png(width: u32, height: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let pixel_width = usize::try_from(width)?;
    let pixel_height = usize::try_from(height)?;
    let mut pixels = Vec::with_capacity(pixel_width * pixel_height * 4);
    for row in 0..pixel_height {
        for col in 0..pixel_width {
            let red = u8::try_from((col * 7 + row * 11) % 256)?;
            let green = u8::try_from((row * 5 + col * 13 + 17) % 256)?;
            let blue = u8::try_from((col * 9 + row * 3 + 41) % 256)?;
            pixels.extend_from_slice(&[red, green, blue, 255]);
        }
    }
    let mut out = Vec::new();
    {
        let mut encoder = PngEncoder::new(&mut out, width, height);
        encoder.set_color(PngColorType::Rgba);
        encoder.set_depth(BitDepth::Eight);
        encoder.set_compression(Compression::Fast);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&pixels)?;
    }
    Ok(out)
}

async fn verify_https_image_errors_and_png_rotation(
    client: &LiveCommandClient,
    pc_session: SessionId,
) -> TestResult {
    let CoreEvent::ImageRotated {
        report: png_report, ..
    } = client
        .execute(&CoreCommand::RotateImage {
            session_id: pc_session.clone(),
            path: String::from("gallery/badge.png"),
            direction: RotationDirection::Left90,
        })
        .await?
    else {
        return Err("expected PNG ImageRotated over HTTPS".into());
    };
    assert_eq!(png_report.format, ImageFormat::Png);
    assert_eq!((png_report.width, png_report.height), (16, 32));

    let unsupported = client
        .execute_error(
            &CoreCommand::InspectImage {
                session_id: pc_session.clone(),
                path: String::from("gallery/readme.txt"),
            },
            422,
        )
        .await?;
    assert!(matches!(
        unsupported,
        ZeexError::UnsupportedImageFormat { .. }
    ));

    let invalid_data = client
        .execute_error(
            &CoreCommand::LoadImagePreview {
                session_id: pc_session.clone(),
                path: String::from("gallery/corrupt.png"),
                request: PreviewRequest::new(32, 32),
            },
            422,
        )
        .await?;
    assert!(matches!(invalid_data, ZeexError::InvalidImageData { .. }));

    let missing = client
        .execute_error(
            &CoreCommand::InspectImage {
                session_id: pc_session.clone(),
                path: String::from("gallery/missing.jpg"),
            },
            404,
        )
        .await?;
    assert!(matches!(missing, ZeexError::NotFound { .. }));

    let escape = client
        .execute_error(
            &CoreCommand::InspectImage {
                session_id: pc_session,
                path: String::from("../escape.jpg"),
            },
            400,
        )
        .await?;
    assert!(matches!(escape, ZeexError::InvalidPath { .. }));
    Ok(())
}

async fn verify_https_initial_inspect_and_cached_preview(
    client: &LiveCommandClient,
    pc_session: &SessionId,
) -> Result<zeex_core::ImagePreview, Box<dyn Error>> {
    let CoreEvent::ImageInspected { metadata, .. } = client
        .execute(&CoreCommand::InspectImage {
            session_id: pc_session.clone(),
            path: String::from("gallery/shot.jpg"),
        })
        .await?
    else {
        return Err("expected ImageInspected over HTTPS".into());
    };
    assert_eq!(metadata.format, ImageFormat::Jpeg);
    assert_eq!((metadata.display_width, metadata.display_height), (64, 32));

    let CoreEvent::ImagePreviewLoaded {
        preview: first_preview,
        cache_hit: first_hit,
        ..
    } = client
        .execute(&CoreCommand::LoadImagePreview {
            session_id: pc_session.clone(),
            path: String::from("gallery/shot.jpg"),
            request: PreviewRequest::new(32, 32),
        })
        .await?
    else {
        return Err("expected ImagePreviewLoaded over HTTPS".into());
    };
    assert!(!first_hit);
    assert_eq!((first_preview.width, first_preview.height), (32, 16));

    let CoreEvent::ImagePreviewLoaded {
        preview: cached_preview,
        cache_hit: second_hit,
        ..
    } = client
        .execute(&CoreCommand::LoadImagePreview {
            session_id: pc_session.clone(),
            path: String::from("gallery/shot.jpg"),
            request: PreviewRequest::new(32, 32),
        })
        .await?
    else {
        return Err("expected cached ImagePreviewLoaded over HTTPS".into());
    };
    assert!(second_hit);
    assert_eq!(cached_preview, first_preview);
    Ok(first_preview)
}

#[tokio::test]
async fn live_https_commands_endpoint_handles_image_preview_rotation_broadcast_and_errors()
-> TestResult {
    let state_dir = TempTestDir::create("image-state")?;
    let storage_dir = TempTestDir::create("image-storage")?;
    fs::create_dir_all(storage_dir.path().join("gallery"))?;
    fs::write(
        storage_dir.path().join("gallery").join("shot.jpg"),
        encode_server_test_jpeg(64, 32)?,
    )?;
    fs::write(
        storage_dir.path().join("gallery").join("badge.png"),
        encode_server_test_png(32, 16)?,
    )?;
    fs::write(
        storage_dir.path().join("gallery").join("readme.txt"),
        b"plain text",
    )?;
    fs::write(
        storage_dir.path().join("gallery").join("corrupt.png"),
        b"\x89PNG\r\n\x1a\ncorrupt-payload",
    )?;

    let (server, client) = setup_live_server(state_dir.path(), storage_dir.path()).await?;
    let pc_session = client.session_id.clone();
    let android_observer = SessionId::new("android-gallery-observer")?;
    server
        .with_runtime_mut(|rt| {
            rt.sessions_mut()
                .create_session(android_observer.clone(), ClientKind::Android)
        })
        .await?;

    let first_preview =
        verify_https_initial_inspect_and_cached_preview(&client, &pc_session).await?;

    let CoreEvent::ImageRotated { report, .. } = client
        .execute(&CoreCommand::RotateImage {
            session_id: pc_session.clone(),
            path: String::from("gallery/shot.jpg"),
            direction: RotationDirection::Right90,
        })
        .await?
    else {
        return Err("expected ImageRotated over HTTPS".into());
    };
    assert_eq!(
        report.jpeg_rotation_mode,
        Some(JpegRotationMode::LosslessDct)
    );
    assert_eq!((report.width, report.height), (32, 64));
    assert_eq!(report.invalidated_cache_entries, 1);

    let observer_events = server
        .with_runtime_mut(|rt| rt.sessions_mut().drain_events(&android_observer))
        .await?;
    assert!(observer_events.iter().any(|event| matches!(
        event,
        SessionEvent::FsChanged(change)
            if change.kind == FsChangeKind::Modified
                && change.origin_session_id == pc_session
                && change.affected_paths == vec![String::from("gallery/shot.jpg")]
                && change.parent_directories == vec![String::from("gallery")]
    )));

    let CoreEvent::ImagePreviewLoaded {
        preview: after_rotate_preview,
        cache_hit: after_rotate_hit,
        ..
    } = client
        .execute(&CoreCommand::LoadImagePreview {
            session_id: pc_session.clone(),
            path: String::from("gallery/shot.jpg"),
            request: PreviewRequest::new(32, 32),
        })
        .await?
    else {
        return Err("expected refreshed ImagePreviewLoaded after rotation".into());
    };
    assert!(!after_rotate_hit);
    assert_eq!(
        (after_rotate_preview.width, after_rotate_preview.height),
        (16, 32)
    );

    let _ = client
        .execute(&CoreCommand::RotateImage {
            session_id: pc_session.clone(),
            path: String::from("gallery/shot.jpg"),
            direction: RotationDirection::Left90,
        })
        .await?;
    let CoreEvent::ImagePreviewLoaded {
        preview: restored_preview,
        ..
    } = client
        .execute(&CoreCommand::LoadImagePreview {
            session_id: pc_session.clone(),
            path: String::from("gallery/shot.jpg"),
            request: PreviewRequest::new(32, 32),
        })
        .await?
    else {
        return Err("expected restored ImagePreviewLoaded over HTTPS".into());
    };
    assert_eq!(restored_preview.rgba_bytes, first_preview.rgba_bytes);

    verify_https_image_errors_and_png_rotation(&client, pc_session).await?;
    let _ = server.disable().await;
    Ok(())
}

async fn open_slow_preview_reader(
    addr: SocketAddr,
    client_config: Arc<ClientConfig>,
    bearer_token: &str,
    ws_binding_token: &str,
    command: &CoreCommand,
) -> Result<(u16, usize, TlsStream<TcpStream>), Box<dyn Error>> {
    let body = serde_json::to_string(command)?;
    let host_header = format!("127.0.0.1:{}", addr.port());
    let request = format!(
        "POST /api/commands HTTP/1.1\r\nHost: {host_header}\r\nAuthorization: Bearer {bearer_token}\r\n{WS_BINDING_HEADER_NAME}: {ws_binding_token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let tcp = TcpStream::connect(addr).await?;
    let connector = TlsConnector::from(client_config);
    let server_name = ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into());
    let mut tls = connector.connect(server_name, tcp).await?;
    tls.write_all(request.as_bytes()).await?;
    tls.flush().await?;

    let mut header_buf = Vec::new();
    let mut byte = [0_u8; 1];
    while !header_buf.ends_with(b"\r\n\r\n") {
        let read = tls.read(&mut byte).await?;
        if read == 0 {
            return Err("unexpected EOF while reading slow-reader response headers".into());
        }
        header_buf.push(byte[0]);
        if header_buf.len() > 16 * 1024 {
            return Err("response headers exceeded 16 KiB".into());
        }
    }
    let head = String::from_utf8(header_buf)?;
    let status_line = head.lines().next().ok_or("missing status line")?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or("missing status code")?
        .parse()?;
    let content_length: usize = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    Ok((status, content_length, tls))
}

#[tokio::test]
async fn live_https_preview_enforces_aggregate_inflight_response_memory_budget() -> TestResult {
    let state_dir = TempTestDir::create("budget-state")?;
    let storage_dir = TempTestDir::create("budget-storage")?;
    fs::create_dir_all(storage_dir.path().join("gallery"))?;
    fs::write(
        storage_dir.path().join("gallery").join("large.jpg"),
        encode_server_test_jpeg(4096, 1536)?,
    )?;

    let (server, client) = setup_live_server(state_dir.path(), storage_dir.path()).await?;
    assert_eq!(
        server.max_inflight_response_bytes(),
        MAX_INFLIGHT_RESPONSE_BYTES
    );
    assert_eq!(server.inflight_response_bytes_used(), 0);

    let full_preview_command = CoreCommand::LoadImagePreview {
        session_id: client.session_id.clone(),
        path: String::from("gallery/large.jpg"),
        request: PreviewRequest::new(u32::MAX, u32::MAX),
    };

    let (first_status, content_length, slow_reader) = open_slow_preview_reader(
        client.addr,
        Arc::clone(&client.client_config),
        &client.bearer_token,
        &client.ws_binding_token,
        &full_preview_command,
    )
    .await?;
    assert_eq!(first_status, 200);
    assert!(content_length > 32 * 1024 * 1024);
    assert!(server.inflight_response_bytes_used() >= 32 * 1024 * 1024);
    assert!(server.inflight_response_bytes_used() <= MAX_INFLIGHT_RESPONSE_BYTES);

    let mut rejected_tasks = Vec::new();
    for _ in 0..4 {
        let addr = client.addr;
        let tls_cfg = Arc::clone(&client.client_config);
        let token = client.bearer_token.clone();
        let ws_binding = client.ws_binding_token.clone();
        let cmd = full_preview_command.clone();
        rejected_tasks.push(tokio::spawn(async move {
            post_command_https(addr, tls_cfg, Some(&token), Some(&ws_binding), &cmd)
                .await
                .map_err(|error| error.to_string())
        }));
    }
    for handle in rejected_tasks {
        let (status, body) = handle.await??;
        assert_eq!(status, 503);
        let envelope: ApiEnvelope<ApiErrorResponse> = serde_json::from_str(&body)?;
        assert_eq!(envelope.data.code, "memory_budget_exhausted");
    }

    let inspect_during_stall = client
        .execute(&CoreCommand::InspectImage {
            session_id: client.session_id.clone(),
            path: String::from("gallery/large.jpg"),
        })
        .await?;
    assert!(matches!(
        inspect_during_stall,
        CoreEvent::ImageInspected { .. }
    ));

    drop(slow_reader);
    let mut released = false;
    for _ in 0..40 {
        if server.inflight_response_bytes_used() == 0 {
            released = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(released);

    let CoreEvent::ImagePreviewLoaded { preview, .. } =
        client.execute(&full_preview_command).await?
    else {
        return Err("expected ImagePreviewLoaded after slow reader closed".into());
    };
    assert_eq!((preview.width, preview.height), (4096, 1536));
    assert_eq!(preview.rgba_bytes.len(), 24 * 1024 * 1024);

    let _ = server.disable().await;
    Ok(())
}
