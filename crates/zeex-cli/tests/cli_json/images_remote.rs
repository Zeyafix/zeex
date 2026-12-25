use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use http::header::{
    AUTHORIZATION, CONNECTION, HOST, ORIGIN, SEC_WEBSOCKET_KEY, SEC_WEBSOCKET_VERSION, UPGRADE,
};
use http::{HeaderValue, Method, Request};
use rustls::version::TLS13;
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::{CertificateDer, ServerName};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use zeex_core::{
    ClientKind, CoreCommand, CoreEvent, FsChangeKind, ImageFormat, JpegRotationMode,
    RotationDirection, SessionEvent, SessionId, TransportSecurityMode,
};
use zeex_protocol::PairingChallengeKind;
use zeex_server::auth::{IssuedPcSession, PairingClaimOutcome, PcAuthManager};
use zeex_server::server::{PcAccessServer, WsServerMessage};
use zeex_server::transport::{NetworkIdentity, default_crypto_provider};

use crate::support::{
    TempTestDir, TestResult, cli_binary, data_str, encode_cli_test_jpeg, encode_cli_test_png,
};

fn pair_remote_cli_session(
    auth: &mut PcAuthManager,
    label: &str,
    now_unix_secs: u64,
) -> Result<IssuedPcSession, Box<dyn Error>> {
    let cert_bytes = [0x42_u8; 32];
    let cert_hex = "42".repeat(32);
    let challenge = auth.create_pairing_challenge(
        "127.0.0.1",
        PairingChallengeKind::Qr,
        label,
        TransportSecurityMode::Tls,
        None,
        Some(cert_bytes),
        now_unix_secs,
    )?;
    let nonce = challenge
        .verification_nonce
        .as_deref()
        .ok_or("missing qr nonce")?;
    auth.approve_pairing_challenge(
        &challenge.challenge_id,
        Some(nonce),
        Some(&cert_hex),
        None,
        Some(cert_bytes),
        now_unix_secs,
    )?;
    match auth.claim_pairing_challenge(
        "127.0.0.1",
        &challenge.challenge_id,
        &challenge.claim_secret,
        now_unix_secs,
    )? {
        PairingClaimOutcome::Approved(issued) => Ok(issued),
        other => Err(format!("expected approved QR claim, got {other:?}").into()),
    }
}

async fn bind_test_wss_session(
    addr: SocketAddr,
    ca_cert_der: CertificateDer<'static>,
    bearer_token: &str,
) -> Result<(WebSocketStream<TlsStream<TcpStream>>, String), Box<dyn Error>> {
    let mut roots = RootCertStore::empty();
    roots.add(ca_cert_der)?;
    let tls_config = Arc::new(
        ClientConfig::builder_with_provider(default_crypto_provider())
            .with_protocol_versions(&[&TLS13])?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let tcp = TcpStream::connect(addr).await?;
    let server_name = ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into());
    let tls = TlsConnector::from(tls_config)
        .connect(server_name, tcp)
        .await?;
    let host_header = format!("127.0.0.1:{}", addr.port());
    let ws_request = Request::builder()
        .method(Method::GET)
        .uri(format!("wss://{host_header}/api/ws"))
        .header(HOST, HeaderValue::from_str(&host_header)?)
        .header(
            ORIGIN,
            HeaderValue::from_str(&format!("https://{host_header}"))?,
        )
        .header(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {bearer_token}"))?,
        )
        .header(CONNECTION, HeaderValue::from_static("Upgrade"))
        .header(UPGRADE, HeaderValue::from_static("websocket"))
        .header(SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13"))
        .header(SEC_WEBSOCKET_KEY, HeaderValue::from_str(&generate_key())?)
        .body(())?;
    let (mut ws_stream, _) = tokio_tungstenite::client_async(ws_request, tls).await?;
    let Some(Ok(WsMessage::Text(text))) =
        tokio::time::timeout(Duration::from_secs(5), ws_stream.next()).await?
    else {
        return Err("expected initial session_bound text frame".into());
    };
    let WsServerMessage::SessionBound {
        ws_binding_token, ..
    } = serde_json::from_str::<WsServerMessage>(&text)?
    else {
        return Err(format!("unexpected WS frame: {text}").into());
    };
    Ok((ws_stream, ws_binding_token))
}

async fn run_cli_json_ok_async(args: Vec<String>) -> Result<Value, Box<dyn Error>> {
    let output =
        tokio::task::spawn_blocking(move || Command::new(cli_binary()).args(&args).output())
            .await??;
    assert!(
        output.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

async fn run_cli_json_err_async(args: Vec<String>) -> Result<Value, Box<dyn Error>> {
    let output =
        tokio::task::spawn_blocking(move || Command::new(cli_binary()).args(&args).output())
            .await??;
    assert!(
        !output.status.success(),
        "expected cli failure, got stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(serde_json::from_slice(&output.stderr)?)
}

struct RemoteSessionParams<'a> {
    server_url: &'a str,
    token: &'a str,
    fingerprint: &'a str,
    ws_binding: Option<&'a str>,
}

fn remote_cli_args(
    subcommand: &str,
    params: &RemoteSessionParams<'_>,
    session_id: Option<&str>,
    extra: &[&str],
) -> Vec<String> {
    let mut args = vec![
        String::from("--json"),
        subcommand.to_owned(),
        String::from("--server-url"),
        params.server_url.to_owned(),
        String::from("--token"),
        params.token.to_owned(),
        String::from("--tls-fingerprint"),
        params.fingerprint.to_owned(),
    ];
    if let Some(binding) = params.ws_binding {
        args.push(String::from("--ws-binding-token"));
        args.push(binding.to_owned());
    }
    if let Some(sid) = session_id {
        args.push(String::from("--session-id"));
        args.push(sid.to_owned());
    }
    for item in extra {
        args.push((*item).to_owned());
    }
    args
}

fn verify_credentials_on_stdin(params: &RemoteSessionParams<'_>) -> TestResult {
    use std::io::Write;
    use std::process::Stdio;
    let credentials = serde_json::json!({
        "bearerToken": params.token,
        "wsBindingToken": params.ws_binding,
    });
    for (line, success) in [
        (credentials.to_string(), true),
        (format!("{credentials} trailing"), false),
    ] {
        let mut child = Command::new(cli_binary())
            .args([
                "--json",
                "image-inspect",
                "--server-url",
                params.server_url,
                "--tls-fingerprint",
                params.fingerprint,
                "--token-stdin",
                "--path",
                "photos/camera.jpg",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        writeln!(child.stdin.take().ok_or("no stdin")?, "{line}")?;
        let out = child.wait_with_output()?;
        for stream in [&out.stdout, &out.stderr] {
            let text = std::str::from_utf8(stream)?;
            assert!(!text.contains(params.token));
            assert!(!text.contains(params.ws_binding.ok_or("no binding")?));
        }
        if success {
            assert!(out.status.success() && out.stderr.is_empty());
            assert_eq!(
                data_str(&serde_json::from_slice(&out.stdout)?, "type"),
                Some("image_inspected")
            );
        } else {
            assert_eq!(out.status.code(), Some(1));
            assert_eq!(out.stdout, b"");
            assert_eq!(
                data_str(&serde_json::from_slice(&out.stderr)?, "code"),
                Some("invalid_credentials")
            );
        }
    }
    Ok(())
}

async fn verify_remote_cli_negative_cases(
    params: &RemoteSessionParams<'_>,
    session_id: &str,
) -> TestResult {
    let wrong_fp = "00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00";
    let bad_fp_params = RemoteSessionParams {
        fingerprint: wrong_fp,
        ..*params
    };
    let bad_fp_err = run_cli_json_err_async(remote_cli_args(
        "image-inspect",
        &bad_fp_params,
        Some(session_id),
        &["--path", "photos/camera.jpg"],
    ))
    .await?;
    assert_eq!(
        data_str(&bad_fp_err, "code"),
        Some("tls_verification_failed")
    );

    let missing_fp_err = run_cli_json_err_async(vec![
        String::from("--json"),
        String::from("image-inspect"),
        String::from("--server-url"),
        params.server_url.to_owned(),
        String::from("--token"),
        params.token.to_owned(),
        String::from("--session-id"),
        session_id.to_owned(),
        String::from("--path"),
        String::from("photos/camera.jpg"),
    ])
    .await?;
    assert_eq!(
        data_str(&missing_fp_err, "code"),
        Some("missing_tls_fingerprint")
    );

    let forged_binding_params = RemoteSessionParams {
        ws_binding: Some("zx_wsb_forged_cli_token"),
        ..*params
    };
    let forged_binding_err = run_cli_json_err_async(remote_cli_args(
        "image-inspect",
        &forged_binding_params,
        Some(session_id),
        &["--path", "photos/camera.jpg"],
    ))
    .await?;
    assert_eq!(
        data_str(&forged_binding_err, "code"),
        Some("invalid_ws_binding")
    );

    let mismatch_err = run_cli_json_err_async(remote_cli_args(
        "image-rotate",
        params,
        Some("android-observer"),
        &["--path", "photos/camera.jpg", "--direction", "right"],
    ))
    .await?;
    assert_eq!(data_str(&mismatch_err, "code"), Some("permission_denied"));

    let unsupported_err = run_cli_json_err_async(remote_cli_args(
        "image-inspect",
        params,
        Some(session_id),
        &["--path", "photos/notes.txt"],
    ))
    .await?;
    assert_eq!(
        data_str(&unsupported_err, "code"),
        Some("unsupported_image_format")
    );

    let corrupt_err = run_cli_json_err_async(remote_cli_args(
        "image-preview",
        params,
        Some(session_id),
        &["--path", "photos/corrupt.png"],
    ))
    .await?;
    assert_eq!(data_str(&corrupt_err, "code"), Some("invalid_image_data"));
    Ok(())
}

async fn verify_remote_cli_inspect_and_cached_preview(
    params: &RemoteSessionParams<'_>,
    session_id: &str,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let inspected = run_cli_json_ok_async(remote_cli_args(
        "image-inspect",
        params,
        Some(session_id),
        &["--path", "photos/camera.jpg"],
    ))
    .await?;
    assert_eq!(data_str(&inspected, "type"), Some("image_inspected"));
    let CoreEvent::ImageInspected { metadata, .. } = serde_json::from_value(
        inspected
            .get("data")
            .cloned()
            .ok_or("missing data in remote image-inspect response")?,
    )?
    else {
        return Err("expected remote ImageInspected event".into());
    };
    assert_eq!(metadata.format, ImageFormat::Jpeg);
    assert_eq!((metadata.display_width, metadata.display_height), (64, 32));

    let preview_first = run_cli_json_ok_async(remote_cli_args(
        "image-preview",
        params,
        None,
        &[
            "--path",
            "photos/camera.jpg",
            "--max-width",
            "32",
            "--max-height",
            "32",
        ],
    ))
    .await?;
    let CoreEvent::ImagePreviewLoaded {
        preview: first_preview,
        cache_hit: first_hit,
        ..
    } = serde_json::from_value(
        preview_first
            .get("data")
            .cloned()
            .ok_or("missing data in remote image-preview response")?,
    )?
    else {
        return Err("expected remote ImagePreviewLoaded event".into());
    };
    assert!(!first_hit);
    assert_eq!((first_preview.width, first_preview.height), (32, 16));

    let preview_cached = run_cli_json_ok_async(remote_cli_args(
        "image-preview",
        params,
        Some(session_id),
        &[
            "--path",
            "photos/camera.jpg",
            "--max-width",
            "32",
            "--max-height",
            "32",
        ],
    ))
    .await?;
    let CoreEvent::ImagePreviewLoaded {
        preview: cached_preview,
        cache_hit: second_hit,
        ..
    } = serde_json::from_value(
        preview_cached
            .get("data")
            .cloned()
            .ok_or("missing data in cached remote image-preview response")?,
    )?
    else {
        return Err("expected cached remote ImagePreviewLoaded event".into());
    };
    assert!(second_hit);
    assert_eq!(cached_preview, first_preview);
    Ok(first_preview.rgba_bytes)
}

async fn verify_remote_cli_rotations_and_dispatch(
    server: &PcAccessServer,
    params: &RemoteSessionParams<'_>,
    pc_session: &SessionId,
    android_observer: &SessionId,
    initial_rgba: &[u8],
) -> TestResult {
    let sid = pc_session.as_str();
    let rotated_right = run_cli_json_ok_async(remote_cli_args(
        "image-rotate",
        params,
        Some(sid),
        &["--path", "photos/camera.jpg", "--direction", "right"],
    ))
    .await?;
    let CoreEvent::ImageRotated { report, .. } = serde_json::from_value(
        rotated_right
            .get("data")
            .cloned()
            .ok_or("missing data in remote image-rotate response")?,
    )?
    else {
        return Err("expected remote ImageRotated event".into());
    };
    assert_eq!(
        report.jpeg_rotation_mode,
        Some(JpegRotationMode::LosslessDct)
    );
    assert_eq!((report.width, report.height), (32, 64));

    let observer_events = server
        .with_runtime_mut(|rt| rt.sessions_mut().drain_events(android_observer))
        .await?;
    assert!(observer_events.iter().any(|event| matches!(
        event,
        SessionEvent::FsChanged(change)
            if change.kind == FsChangeKind::Modified
                && change.origin_session_id == *pc_session
                && change.affected_paths == vec![String::from("photos/camera.jpg")]
                && change.parent_directories == vec![String::from("photos")]
    )));

    let _ = run_cli_json_ok_async(remote_cli_args(
        "image-rotate",
        params,
        Some(sid),
        &["--path", "photos/camera.jpg", "--direction", "left"],
    ))
    .await?;

    let restored_preview = run_cli_json_ok_async(remote_cli_args(
        "image-preview",
        params,
        Some(sid),
        &[
            "--path",
            "photos/camera.jpg",
            "--max-width",
            "32",
            "--max-height",
            "32",
        ],
    ))
    .await?;
    let CoreEvent::ImagePreviewLoaded { preview, .. } = serde_json::from_value(
        restored_preview
            .get("data")
            .cloned()
            .ok_or("missing data in restored remote preview")?,
    )?
    else {
        return Err("expected restored remote ImagePreviewLoaded event".into());
    };
    assert_eq!(preview.rgba_bytes, initial_rgba);

    let png_dispatch_json = serde_json::to_string(&CoreCommand::RotateImage {
        session_id: pc_session.clone(),
        path: String::from("photos/sprite.png"),
        direction: RotationDirection::Left90,
    })?;
    let png_dispatched = run_cli_json_ok_async(remote_cli_args(
        "dispatch",
        params,
        None,
        &["--command-json", &png_dispatch_json],
    ))
    .await?;
    let CoreEvent::ImageRotated {
        report: png_report, ..
    } = serde_json::from_value(
        png_dispatched
            .get("data")
            .cloned()
            .ok_or("missing data in remote dispatch PNG rotate")?,
    )?
    else {
        return Err("expected remote PNG ImageRotated event".into());
    };
    assert_eq!(png_report.format, ImageFormat::Png);
    assert_eq!((png_report.width, png_report.height), (16, 32));
    Ok(())
}

async fn verify_remote_cli_auto_ws_binding_and_teardown(
    server: &PcAccessServer,
    server_url: &str,
    fingerprint: &str,
) -> TestResult {
    let now = PcAccessServer::now_unix_secs();
    let auto_session = server
        .with_auth_mut(|auth| pair_remote_cli_session(auth, "Auto-Bind CLI", now))
        .await?;
    let auto_params = RemoteSessionParams {
        server_url,
        token: &auto_session.bearer_token,
        fingerprint,
        ws_binding: None,
    };
    let auto_preview = run_cli_json_ok_async(remote_cli_args(
        "image-preview",
        &auto_params,
        None,
        &[
            "--path",
            "photos/camera.jpg",
            "--max-width",
            "32",
            "--max-height",
            "32",
        ],
    ))
    .await?;
    let CoreEvent::ImagePreviewLoaded {
        session_id: bound_session_id,
        preview,
        ..
    } = serde_json::from_value(
        auto_preview
            .get("data")
            .cloned()
            .ok_or("missing data in auto-bound image-preview response")?,
    )?
    else {
        return Err("expected ImagePreviewLoaded from auto-bound CLI".into());
    };
    assert_eq!(bound_session_id, auto_session.summary.session_id);
    assert_eq!((preview.width, preview.height), (32, 16));

    let mut cleaned_up = false;
    for _ in 0..40 {
        let alive = server
            .with_auth(|auth| auth.has_session_id(&auto_session.summary.session_id))
            .await;
        if !alive {
            cleaned_up = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(cleaned_up);

    let dispatch_session = server
        .with_auth_mut(|auth| pair_remote_cli_session(auth, "Auto-Bind Dispatch CLI", now))
        .await?;
    let dispatch_params = RemoteSessionParams {
        server_url,
        token: &dispatch_session.bearer_token,
        fingerprint,
        ws_binding: None,
    };
    let inspect_json = serde_json::to_string(&CoreCommand::InspectImage {
        session_id: dispatch_session.summary.session_id.clone(),
        path: String::from("photos/camera.jpg"),
    })?;
    let dispatched = run_cli_json_ok_async(remote_cli_args(
        "dispatch",
        &dispatch_params,
        None,
        &["--command-json", &inspect_json],
    ))
    .await?;
    assert_eq!(data_str(&dispatched, "type"), Some("image_inspected"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_remote_https_image_inspect_preview_rotate_and_dispatch_match_local_contracts()
-> TestResult {
    let state_dir = TempTestDir::create("remote-image-state")?;
    let storage_dir = TempTestDir::create("remote-image-storage")?;
    fs::create_dir_all(storage_dir.path().join("photos"))?;
    fs::write(
        storage_dir.path().join("photos").join("camera.jpg"),
        encode_cli_test_jpeg(64, 32)?,
    )?;
    fs::write(
        storage_dir.path().join("photos").join("sprite.png"),
        encode_cli_test_png(32, 16)?,
    )?;
    fs::write(
        storage_dir.path().join("photos").join("notes.txt"),
        b"hello",
    )?;
    fs::write(
        storage_dir.path().join("photos").join("corrupt.png"),
        b"\x89PNG\r\n\x1a\nbroken",
    )?;

    let server = PcAccessServer::with_state_and_storage_dir(state_dir.path(), storage_dir.path())?;
    let network = NetworkIdentity::new(
        "wifi:studio",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, 20))],
    )?;
    let _ = server.enable_with_ephemeral_port(network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let fingerprint = server
        .leaf_sha256_fingerprint()
        .await
        .ok_or("missing leaf TLS fingerprint")?;
    let now = PcAccessServer::now_unix_secs();
    let issued = server
        .with_auth_mut(|auth| pair_remote_cli_session(auth, "Remote CLI Agent", now))
        .await?;
    let pc_session = issued.summary.session_id;
    let android_observer = SessionId::new("android-observer")?;
    server
        .with_runtime_mut(|rt| {
            rt.sessions_mut()
                .create_session(android_observer.clone(), ClientKind::Android)
        })
        .await?;

    let (_ws_stream, ws_binding_token) =
        bind_test_wss_session(addr, server.ca_cert_der().await, &issued.bearer_token).await?;
    let server_url = format!("https://127.0.0.1:{}", addr.port());
    let session_str = pc_session.as_str().to_owned();
    let params = RemoteSessionParams {
        server_url: &server_url,
        token: &issued.bearer_token,
        fingerprint: &fingerprint,
        ws_binding: Some(&ws_binding_token),
    };

    let initial_rgba = verify_remote_cli_inspect_and_cached_preview(&params, &session_str).await?;

    verify_remote_cli_rotations_and_dispatch(
        &server,
        &params,
        &pc_session,
        &android_observer,
        &initial_rgba,
    )
    .await?;

    verify_remote_cli_negative_cases(&params, &session_str).await?;
    verify_credentials_on_stdin(&params)?;
    verify_remote_cli_auto_ws_binding_and_teardown(&server, &server_url, &fingerprint).await?;
    let _ = server.disable().await;
    Ok(())
}
