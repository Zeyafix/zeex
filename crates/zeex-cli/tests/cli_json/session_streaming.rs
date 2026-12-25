use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::process::Command;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::Value;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use zeex_core::{CoreCommand, SessionId};
use zeex_server::auth::QrPairingPayload;
use zeex_server::server::{PcAccessServer, WsServerMessage};
use zeex_server::transport::NetworkIdentity;

use crate::support::{
    ScriptSessionOutput, TempTestDir, TestResult, approve_cli_pending_line, cli_binary, data_str,
    run_cli_json_ok, run_session_script,
};

fn verify_session_output(
    output: &ScriptSessionOutput,
    commands: usize,
    expected_error: Option<&str>,
) -> TestResult {
    let pairing_text = output.pairing_line.to_string();
    for stream in [&output.stdout, &output.trailing_stderr, &pairing_text] {
        assert!(!stream.contains("bearerToken"));
        assert!(!stream.contains("wsBindingToken"));
    }
    if let Some(error) = expected_error {
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, "");
        assert_eq!(
            data_str(&serde_json::from_str(&output.trailing_stderr)?, "code"),
            Some(error)
        );
    } else {
        assert!(output.status.success(), "{}", output.trailing_stderr);
        assert_eq!(output.trailing_stderr, "");
        let results = output
            .stdout
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(results.len(), commands);
        let first = results.first().ok_or("no events")?;
        let last = results.last().ok_or("no snapshot")?;
        let id = first.pointer("/data/sessionId").ok_or("no session")?;
        assert_eq!(last.pointer("/data/snapshot/sessionId"), Some(id));
        assert_eq!(last.pointer("/data/snapshot/clipboard"), Some(&Value::Null));
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_pairs_once_streams_json_lines_and_disconnects_on_eof_or_error() -> TestResult {
    let state = TempTestDir::create("script-state")?;
    let storage = TempTestDir::create("script-files")?;
    fs::create_dir(storage.path().join("docs"))?;
    fs::write(storage.path().join("docs/a.txt"), b"a")?;
    let server = PcAccessServer::with_state_and_storage_dir(state.path(), storage.path())?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:script",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, 15))],
        )?)
        .await?;
    let port = server.local_addr().await.ok_or("no listener")?.port();
    let pin = server
        .leaf_sha256_fingerprint()
        .await
        .ok_or("no fingerprint")?;
    let policy = serde_json::json!({"type":"update_pc_access_transport","settings":zeex_core::PcAccessTransportSettings::secure_default()}).to_string();
    for (commands, expected_error) in [
        (
            vec![
                r#"{"type":"open_tab","path":"docs"}"#,
                r#"{"type":"session","action":{"type":"select_only","path":"docs/a.txt"}}"#,
                r#"{"type":"session","action":{"type":"copy_selected"}}"#,
                r#"{"type":"session","action":{"type":"switch_previous_tab"}}"#,
                r#"{"type":"paste_clipboard","destinationDir":""}"#,
                r#"{"type":"clear_clipboard"}"#,
                r#"{"type":"session","action":{"type":"get_snapshot"}}"#,
            ],
            None,
        ),
        (
            vec![r#"{"type":"list_pending_pc_pairings"}"#],
            Some("permission_denied"),
        ),
        (vec![policy.as_str()], Some("permission_denied")),
        (
            vec![r#"{"type":"reset_pc_access_transport"}"#],
            Some("permission_denied"),
        ),
        (
            vec![r#"{"type":"list_pc_sessions"}"#],
            Some("permission_denied"),
        ),
        (
            vec![r#"{"type":"approve_pc_pairing","challengeId":"id"}"#],
            Some("permission_denied"),
        ),
        (
            vec![r#"{"type":"reject_pc_pairing","challengeId":"id"}"#],
            Some("permission_denied"),
        ),
        (
            vec![r#"{"type":"revoke_pc_session","targetSessionId":"other"}"#],
            Some("permission_denied"),
        ),
        (
            vec![r#"{"type":"disconnect","sessionId":"other"}"#],
            Some("invalid_command"),
        ),
        (
            vec![r#"{"type":"revoke_all_pc_sessions"}"#],
            Some("permission_denied"),
        ),
        (vec!["not-json"], Some("invalid_command")),
    ] {
        let output = run_session_script(&server, port, Some(&pin), &commands, None, None).await?;
        verify_session_output(&output, commands.len(), expected_error)?;
        assert_eq!(fs::read(storage.path().join("a.txt"))?, b"a");
        tokio::time::timeout(Duration::from_secs(3), async {
            while server
                .with_auth(|auth| !auth.session_ids().is_empty())
                .await
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
    }
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_discover_and_qr_json_session_pair_with_cert_binding_and_reject_mitm() -> TestResult {
    let discover = run_cli_json_ok(&["--json", "discover", "--timeout-ms", "100"])?;
    assert!(discover.get("data").is_some_and(Value::is_array));

    let state = TempTestDir::create("cli-qr-state")?;
    let storage = TempTestDir::create("cli-qr-files")?;
    let server = PcAccessServer::with_state_and_storage_dir(state.path(), storage.path())?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:cli-qr",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, 25))],
        )?)
        .await?;
    let port = server.local_addr().await.ok_or("no listener")?.port();
    let url = format!("https://127.0.0.1:{port}");
    let phone_id = SessionId::new("android-phone")?;

    for tamper in [true, false] {
        use std::io::{BufRead, BufReader, Write};
        use std::process::Stdio;
        let mut child = Command::new(cli_binary())
            .args(["--json", "session", "--qr", "--server-url", &url])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().ok_or("missing stdin")?;
        let stderr_pipe = child.stderr.take().ok_or("missing stderr")?;
        let (err_tx, mut err_rx) = tokio::sync::mpsc::channel(4);
        let stderr_handle = std::thread::spawn(move || {
            for line in BufReader::new(stderr_pipe).lines() {
                if err_tx.blocking_send(line).is_err() {
                    break;
                }
            }
        });
        let first_err = tokio::time::timeout(Duration::from_secs(10), err_rx.recv())
            .await?
            .ok_or("missing qr pairing_pending")??;
        let pending: Value = serde_json::from_str(&first_err)?;
        assert_eq!(data_str(&pending, "type"), Some("pairing_pending"));
        assert_eq!(data_str(&pending, "method"), Some("qr"));
        let raw_qr = data_str(&pending, "qrPayload").ok_or("missing qrPayload")?;
        let parsed = QrPairingPayload::parse(raw_qr)?;
        assert!(parsed.cert_sha256.is_some());

        let observed = if tamper {
            Some("00".repeat(32))
        } else {
            parsed.cert_sha256
        };
        let decision = server
            .execute_phone_command(CoreCommand::ApprovePcPairing {
                session_id: phone_id.clone(),
                challenge_id: parsed.challenge_id,
                verification_nonce: Some(parsed.verification_nonce),
                observed_cert_sha256: observed,
                client_label: None,
            })
            .await;
        if tamper {
            assert!(decision.is_err());
            drop(stdin);
            let output = child.wait_with_output()?;
            let _ = stderr_handle.join();
            assert!(!output.status.success());
        } else {
            decision?;
            writeln!(
                stdin,
                r#"{{"type":"session","action":{{"type":"get_snapshot"}}}}"#
            )?;
            drop(stdin);
            let output = child.wait_with_output()?;
            let _ = stderr_handle.join();
            assert!(output.status.success());
            let stdout = String::from_utf8(output.stdout)?;
            let reply: Value = serde_json::from_str(stdout.trim())?;
            assert_eq!(data_str(&reply, "type"), Some("session_state"));
        }
    }
    server.disable().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_events_are_distinct_json_lines_while_stdin_is_idle() -> TestResult {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;
    let state = TempTestDir::create("stream-state")?;
    let storage = TempTestDir::create("stream-files")?;
    let server = PcAccessServer::with_state_and_storage_dir(state.path(), storage.path())?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:events",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 8, 16))],
        )?)
        .await?;
    let port = server.local_addr().await.ok_or("no listener")?.port();
    let mut child = Command::new(cli_binary())
        .args([
            "--json",
            "session",
            "--events",
            "--server-url",
            &format!("https://127.0.0.1:{port}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().ok_or("missing stdin")?;
    let output = child.stdout.take().ok_or("missing stdout")?;
    let stderr_pipe = child.stderr.take().ok_or("missing stderr")?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            if tx.blocking_send(line).is_err() {
                break;
            }
        }
    });
    let (err_tx, mut err_rx) = tokio::sync::mpsc::channel(4);
    let err_reader = std::thread::spawn(move || {
        for line in BufReader::new(stderr_pipe).lines() {
            if err_tx.blocking_send(line).is_err() {
                break;
            }
        }
    });
    let pending_line = tokio::time::timeout(Duration::from_secs(10), err_rx.recv())
        .await?
        .ok_or("missing pairing_pending")??;
    let _ = approve_cli_pending_line(&server, &pending_line).await?;
    let snapshot = r#"{"type":"session","action":{"type":"get_snapshot"}}"#;
    writeln!(input, "{snapshot}")?;
    let first = tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await?
        .ok_or("missing command result")??;
    assert_eq!(
        data_str(&serde_json::from_str(&first)?, "type"),
        Some("session_state")
    );
    server
        .execute_phone_command(CoreCommand::CreateDirectory {
            session_id: SessionId::new("private-android-id")?,
            path: "shared".into(),
        })
        .await?;
    let update = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await?
        .ok_or("missing notification")??;
    assert!(!update.contains("private-android-id"));
    let payload: Value = serde_json::from_str(&update)?;
    assert_eq!(data_str(&payload, "type"), Some("session_update"));
    assert_eq!(
        payload.pointer("/data/update/type").and_then(Value::as_str),
        Some("fs_changed")
    );
    assert_eq!(
        payload
            .pointer("/data/update/affectedPaths/0")
            .and_then(Value::as_str),
        Some("shared")
    );
    drop(input);
    let result = child.wait_with_output()?;
    assert!(result.status.success());
    reader.join().map_err(|_| "reader failed")?;
    let _ = err_reader.join();
    server.disable().await;
    Ok(())
}

fn strip_pairing_pending_stderr(stderr: &str) -> &str {
    if let Some((first, rest)) = stderr.split_once('\n')
        && serde_json::from_str::<Value>(first)
            .ok()
            .and_then(|v| data_str(&v, "type").map(str::to_owned))
            .as_deref()
            == Some("pairing_pending")
    {
        rest.trim()
    } else {
        stderr.trim()
    }
}

async fn mock_http_reply(
    listener: &tokio::net::TcpListener,
    path: &str,
    response: zeex_protocol::ApiEnvelope<Value>,
) -> TestResult {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let mut conn = BufReader::new(listener.accept().await?.0);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert!(conn.read_line(&mut head).await? > 0);
    }
    assert!(head.starts_with(path));
    let len: usize = head
        .to_lowercase()
        .lines()
        .find_map(|s| s.strip_prefix("content-length: ")?.parse().ok())
        .unwrap_or_default();
    conn.read_exact(&mut vec![0; len]).await?;
    let body = serde_json::to_string(&response)?;
    conn.write_all(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
    .await?;
    Ok(())
}

async fn serve_mock_heartbeat_timeout(listener: &tokio::net::TcpListener) -> TestResult {
    use futures_util::SinkExt;
    use zeex_protocol::ApiEnvelope;
    let created = serde_json::json!({
        "challengeId": "man-1234",
        "claimSecret": "test-claim-secret",
        "expiresAtUnixSecs": 4_102_444_800_u64
    });
    mock_http_reply(
        listener,
        "POST /api/auth/pairing/challenge ",
        ApiEnvelope::new(created),
    )
    .await?;
    let claimed = serde_json::json!({
        "status": "approved",
        "summary": {
            "sessionId": "test",
            "clientLabel": "cli",
            "transportMode": "http_trusted_network",
            "createdAtUnixSecs": 1,
            "lastHeartbeatUnixSecs": 1,
            "wsConnected": false
        },
        "bearerToken": "test-credential"
    });
    mock_http_reply(
        listener,
        "POST /api/auth/pairing/claim ",
        ApiEnvelope::new(claimed),
    )
    .await?;
    let mut socket = tokio_tungstenite::accept_async(listener.accept().await?.0).await?;
    let frame = WsServerMessage::SessionBound {
        session_id: SessionId::new("test")?,
        connection_id: String::from("test").into(),
        ws_binding_token: "test-binding".into(),
        heartbeat_timeout_secs: 1,
    };
    socket
        .send(WsMessage::Text(serde_json::to_string(&frame)?.into()))
        .await?;
    assert!(matches!(socket.next().await, Some(Ok(WsMessage::Close(_)))));
    Ok(())
}

#[tokio::test]
async fn session_reports_version_mismatch_and_heartbeat_loss_without_credentials() -> TestResult {
    use std::process::Stdio;
    use tokio::net::TcpListener;
    use zeex_protocol::ApiEnvelope;

    for expected in ["incompatible_contract_version", "heartbeat_timeout"] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let mut child = Command::new(cli_binary())
            .args([
                "--json",
                "session",
                "--server-url",
                &format!("http://{}", listener.local_addr()?),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let _input = child.stdin.take().ok_or("no stdin")?;
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut health = ApiEnvelope::new(Value::Null);
            if expected == "incompatible_contract_version" {
                health.contract_version.minor += 1;
            }
            mock_http_reply(&listener, "GET /api/health ", health).await?;
            if expected == "heartbeat_timeout" {
                serve_mock_heartbeat_timeout(&listener).await?;
            }
            while child.try_wait()?.is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok::<_, Box<dyn Error>>(())
        })
        .await??;
        let result = child.wait_with_output()?;
        assert_eq!(result.status.code(), Some(1));
        assert_eq!(result.stdout, b"");
        let stderr = std::str::from_utf8(&result.stderr)?;
        for secret in ["test-credential", "test-binding", "test-claim-secret"] {
            assert!(!stderr.contains(secret));
        }
        let error_json = strip_pairing_pending_stderr(stderr);
        assert_eq!(
            data_str(&serde_json::from_str(error_json)?, "code"),
            Some(expected)
        );
    }
    Ok(())
}
