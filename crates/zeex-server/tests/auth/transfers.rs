use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr};

use zeex_core::{SessionId, TransportSecurityMode};
use zeex_server::auth::{
    AuthConfig, AuthError, DEFAULT_DOWNLOAD_TOKEN_TTL_SECS, DownloadAuthorization, IssuedPcSession,
    PcAuthManager,
};
use zeex_server::server::{PcAccessServer, WS_BINDING_HEADER_NAME};
use zeex_server::transport::NetworkIdentity;

use crate::support::{
    TempTestDir, TestResult, build_tls_client, connect_and_bind_ws, pair_live_qr_over_https,
    pair_via_qr, send_raw_https,
};

fn assert_download_revocation_and_bounds(
    manager: &mut PcAuthManager,
    session_http: &IssuedPcSession,
    now: u64,
) -> TestResult {
    let bound_http = manager.bind_ws_connection(&session_http.bearer_token, now + 4)?;
    let revoked_session_token = manager.issue_download_token(
        &session_http.bearer_token,
        &bound_http.ws_binding_token,
        "music/song.mp3",
        false,
        now + 5,
    )?;
    let _ = manager.revoke_sessions_by_transport(TransportSecurityMode::HttpTrustedNetwork);
    assert_eq!(
        manager.consume_download_token(
            &revoked_session_token.token,
            "music/song.mp3",
            false,
            now + 6,
        ),
        Err(AuthError::InvalidDownloadToken)
    );

    let disconnected_parent = pair_via_qr(
        manager,
        "Short Lived Parent",
        TransportSecurityMode::Tls,
        now + 10,
    )?;
    let bound = manager.bind_ws_connection(&disconnected_parent.bearer_token, now + 10)?;
    let orphan_token = manager.issue_download_token(
        &disconnected_parent.bearer_token,
        &bound.ws_binding_token,
        "archive.zip",
        false,
        now + 11,
    )?;
    assert!(manager.disconnect_ws(&bound.summary.session_id, &bound.connection_id)?);
    assert_eq!(
        manager.consume_download_token(&orphan_token.token, "archive.zip", false, now + 11),
        Err(AuthError::InvalidDownloadToken)
    );

    let bounded_config = AuthConfig {
        max_download_tokens: 2,
        ..AuthConfig::secure_default()
    };
    let mut bounded = PcAuthManager::with_config(bounded_config)?;
    let bounded_session = pair_via_qr(&mut bounded, "Bounded", TransportSecurityMode::Tls, now)?;
    let bounded_ws = bounded.bind_ws_connection(&bounded_session.bearer_token, now)?;
    let _ = bounded.issue_download_token(
        &bounded_session.bearer_token,
        &bounded_ws.ws_binding_token,
        "a.txt",
        false,
        now,
    )?;
    let _ = bounded.issue_download_token(
        &bounded_session.bearer_token,
        &bounded_ws.ws_binding_token,
        "b.txt",
        false,
        now,
    )?;
    assert_eq!(bounded.active_download_token_count(now), 2);
    assert_eq!(
        bounded.issue_download_token(
            &bounded_session.bearer_token,
            &bounded_ws.ws_binding_token,
            "c.txt",
            false,
            now,
        ),
        Err(AuthError::TooManyDownloadTokens { limit: 2 })
    );
    let after_ttl = now + DEFAULT_DOWNLOAD_TOKEN_TTL_SECS;
    let _ = bounded.record_ws_heartbeat(
        &bounded_ws.summary.session_id,
        &bounded_ws.connection_id,
        after_ttl,
    )?;
    let recovered = bounded.issue_download_token(
        &bounded_session.bearer_token,
        &bounded_ws.ws_binding_token,
        "c.txt",
        false,
        after_ttl,
    )?;
    assert_eq!(recovered.relative_path, "c.txt");
    assert_eq!(bounded.active_download_token_count(after_ttl), 1);
    Ok(())
}

fn assert_download_binding_and_path_guards(
    manager: &mut PcAuthManager,
    session_tls: &IssuedPcSession,
    now: u64,
) -> Result<zeex_server::auth::BoundWsSession, Box<dyn Error>> {
    assert_eq!(
        manager.issue_download_token(
            &session_tls.bearer_token,
            "zx_wsb_unbound",
            "notes/readme.txt",
            false,
            now,
        ),
        Err(AuthError::SessionWsNotBound)
    );
    let bound_tls = manager.bind_ws_connection(&session_tls.bearer_token, now)?;
    assert_eq!(
        manager.issue_download_token(
            &session_tls.bearer_token,
            "zx_wsb_wrong",
            "notes/readme.txt",
            false,
            now,
        ),
        Err(AuthError::InvalidWsBinding)
    );
    for bad_path in [
        "",
        "../secret.txt",
        "/leading.txt",
        "trailing/",
        "a\\b.txt",
        "a//b.txt",
    ] {
        assert!(matches!(
            manager.issue_download_token(
                &session_tls.bearer_token,
                &bound_tls.ws_binding_token,
                bad_path,
                false,
                now,
            ),
            Err(AuthError::InvalidInput { .. })
        ));
    }
    Ok(bound_tls)
}

#[test]
fn download_tokens_are_single_use_path_bound_short_lived_and_invalidated_on_session_revoke()
-> TestResult {
    let mut manager = PcAuthManager::new();
    let now = 6_000_000_000;

    assert_eq!(
        manager.issue_download_token(
            "invalid-bearer",
            "zx_wsb_invalid",
            "notes/readme.txt",
            false,
            now
        ),
        Err(AuthError::UnauthorizedSession)
    );

    let session_tls = pair_via_qr(
        &mut manager,
        "TLS Download",
        TransportSecurityMode::Tls,
        now,
    )?;
    let session_http = pair_via_qr(
        &mut manager,
        "HTTP Download",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;

    let bound_tls = assert_download_binding_and_path_guards(&mut manager, &session_tls, now)?;

    let root_zip_token = manager.issue_download_token(
        &session_tls.bearer_token,
        &bound_tls.ws_binding_token,
        "",
        true,
        now,
    )?;
    let root_zip_auth = manager.consume_download_token(&root_zip_token.token, "", true, now + 1)?;
    assert_eq!(
        root_zip_auth,
        DownloadAuthorization {
            session_id: session_tls.summary.session_id.clone(),
            volume_id: None,
            relative_path: String::new(),
            is_directory: true,
        }
    );

    let file_token = manager.issue_download_token(
        &session_tls.bearer_token,
        &bound_tls.ws_binding_token,
        "docs/report.txt",
        false,
        now,
    )?;
    assert_eq!(
        file_token.expires_at_unix_secs,
        now + DEFAULT_DOWNLOAD_TOKEN_TTL_SECS
    );
    assert!(!format!("{file_token:?}").contains(&file_token.token));
    assert!(!format!("{manager:?}").contains(&file_token.token));

    assert_eq!(
        manager.consume_download_token(&file_token.token, "docs/other.txt", false, now + 2),
        Err(AuthError::DownloadTargetMismatch)
    );
    assert_eq!(
        manager.consume_download_token(&file_token.token, "docs/report.txt", true, now + 2),
        Err(AuthError::DownloadTargetMismatch)
    );

    let auth =
        manager.consume_download_token(&file_token.token, "docs/report.txt", false, now + 3)?;
    assert_eq!(
        auth,
        DownloadAuthorization {
            session_id: session_tls.summary.session_id.clone(),
            volume_id: None,
            relative_path: String::from("docs/report.txt"),
            is_directory: false,
        }
    );
    assert_eq!(
        manager.consume_download_token(&file_token.token, "docs/report.txt", false, now + 4),
        Err(AuthError::InvalidDownloadToken)
    );

    let expiring_token = manager.issue_download_token(
        &session_tls.bearer_token,
        &bound_tls.ws_binding_token,
        "photos/a.jpg",
        false,
        now + 5,
    )?;
    assert_eq!(
        manager.consume_download_token(
            &expiring_token.token,
            "photos/a.jpg",
            false,
            now + 5 + DEFAULT_DOWNLOAD_TOKEN_TTL_SECS,
        ),
        Err(AuthError::InvalidDownloadToken)
    );

    assert_download_revocation_and_bounds(&mut manager, &session_http, now)?;
    Ok(())
}

#[tokio::test]
async fn live_file_ranges_require_the_owning_session_and_a_fresh_file_token() -> TestResult {
    use zeex_protocol::{DOWNLOAD_TOKEN_HEADER_NAME, FILE_DOWNLOAD_PATH, FOLDER_DOWNLOAD_PATH};
    let temp = TempTestDir::create("download")?;
    let storage = temp.path().join("storage");
    fs::create_dir(&storage)?;
    fs::write(storage.join("note.txt"), b"abcdef")?;
    let server = PcAccessServer::with_state_and_storage_dir(temp.path().join("state"), storage)?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:download",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50))],
        )?)
        .await?;
    let addr = server.local_addr().await.ok_or("missing listener")?;
    let tls = build_tls_client(server.ca_cert_der().await)?;
    let phone = SessionId::new("android-phone")?;
    let pair = async |label: &str| {
        let issued =
            pair_live_qr_over_https(&server, addr, tls.clone(), &phone, label, None).await?;
        let (ws, bound) = connect_and_bind_ws(addr, tls.clone(), &issued.bearer_token).await?;
        Ok::<_, Box<dyn Error>>((ws, issued.bearer_token, bound.ws_binding_token))
    };
    let (_ws, bearer, binding) = pair("owner").await?;
    let (_other_ws, other_bearer, other_binding) = pair("other").await?;
    let issue = async |directory| {
        server
            .with_auth_mut(|auth| {
                auth.issue_download_token(
                    &bearer,
                    &binding,
                    if directory { "" } else { "note.txt" },
                    directory,
                    PcAccessServer::now_unix_secs(),
                )
            })
            .await
    };
    let request = async |path: &str, token: &str, range: &str, owner: bool| {
        let (auth, ws) = if owner {
            (&bearer, &binding)
        } else {
            (&other_bearer, &other_binding)
        };
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {auth}\r\n{WS_BINDING_HEADER_NAME}: {ws}\r\n{DOWNLOAD_TOKEN_HEADER_NAME}: {token}\r\nRange: bytes={range}\r\nConnection: close\r\n\r\n"
        );
        send_raw_https(addr, tls.clone(), &request).await
    };
    let get = async |token: &str, range: &str, owner: bool| {
        request(FILE_DOWNLOAD_PATH, token, range, owner).await
    };
    let zip =
        async |token: &str, owner: bool| request(FOLDER_DOWNLOAD_PATH, token, "1-", owner).await;
    let folder = issue(true).await?;
    assert_eq!(zip(&folder.token, false).await?.status, 403);
    assert_eq!(zip(&folder.token, true).await?.status, 416);
    assert_eq!(zip(&folder.token, true).await?.status, 401);
    let file = issue(false).await?;
    assert_eq!(zip(&file.token, true).await?.status, 403);
    assert_eq!(get(&file.token, "1-3", false).await?.status, 403);
    let response = get(&file.token, "1-3", true).await?;
    assert_eq!(response.status, 206);
    assert!(
        response
            .headers
            .to_ascii_lowercase()
            .contains("content-range: bytes 1-3/6")
    );
    assert_eq!(response.body, "bcd");
    assert_eq!(get(&file.token, "4-", true).await?.status, 401);
    assert_eq!(
        get(&issue(true).await?.token, "0-", true).await?.status,
        403
    );
    let retry = issue(false).await?;
    let invalid = get(&retry.token, "6-", true).await?;
    assert_eq!(invalid.status, 416);
    assert!(
        invalid
            .headers
            .to_ascii_lowercase()
            .contains("content-range: bytes */6")
    );
    assert_eq!(get(&retry.token, "0-", true).await?.status, 401);
    assert_eq!(
        get(&issue(false).await?.token, "-2", true).await?.body,
        "ef"
    );
    server.disable().await;
    Ok(())
}

#[tokio::test]
async fn live_folder_upload_enforces_auth_media_type_framing_and_confined_paths() -> TestResult {
    use zeex_protocol::{FILE_UPLOAD_MEDIA_TYPE, FOLDER_UPLOAD_MEDIA_TYPE, FOLDER_UPLOAD_PATH};
    let temp = TempTestDir::create("folder-upload-auth")?;
    let storage = temp.path().join("storage");
    fs::create_dir(&storage)?;
    let server = PcAccessServer::with_state_and_storage_dir(temp.path().join("state"), &storage)?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:upload-auth",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 51))],
        )?)
        .await?;
    let addr = server.local_addr().await.ok_or("missing listener")?;
    let tls = build_tls_client(server.ca_cert_der().await)?;
    let phone = SessionId::new("android-phone")?;
    let issued =
        pair_live_qr_over_https(&server, addr, tls.clone(), &phone, "uploader", None).await?;
    let (_ws, bound) = connect_and_bind_ws(addr, tls.clone(), &issued.bearer_token).await?;
    let auth = format!(
        "Authorization: Bearer {}\r\n{WS_BINDING_HEADER_NAME}: {}\r\n",
        issued.bearer_token, bound.ws_binding_token
    );
    let send = async |headers: &str, body: &str| {
        let raw = format!(
            "POST {FOLDER_UPLOAD_PATH} HTTP/1.1\r\nHost: {addr}\r\n{headers}Connection: close\r\n\r\n{body}"
        );
        send_raw_https(addr, tls.clone(), &raw).await
    };
    assert_eq!(
        send(
            &format!("Content-Type: {FOLDER_UPLOAD_MEDIA_TYPE}\r\nContent-Length: 0\r\n"),
            ""
        )
        .await?
        .status,
        401
    );
    assert_eq!(
        send(
            &format!("{auth}Content-Type: {FILE_UPLOAD_MEDIA_TYPE}\r\nContent-Length: 0\r\n"),
            ""
        )
        .await?
        .status,
        415
    );
    assert_eq!(
        send(
            &format!("{auth}Content-Type: {FOLDER_UPLOAD_MEDIA_TYPE}\r\n"),
            ""
        )
        .await?
        .status,
        400
    );
    let traversal_entry = "{\"type\":\"file\",\"path\":\"../escape\",\"sizeBytes\":0}\n";
    let traversal_body = format!(
        "{{\"destination\":\"bad\",\"sizeBytes\":{}}}\n{traversal_entry}",
        traversal_entry.len()
    );
    assert_eq!(
        send(
            &format!(
                "{auth}Content-Type: {FOLDER_UPLOAD_MEDIA_TYPE}\r\nContent-Length: {}\r\n",
                traversal_body.len()
            ),
            &traversal_body
        )
        .await?
        .status,
        400
    );
    let empty_body = "{\"destination\":\"empty\",\"sizeBytes\":0}\n";
    assert_eq!(
        send(
            &format!(
                "{auth}Content-Type: {FOLDER_UPLOAD_MEDIA_TYPE}\r\nContent-Length: {}\r\n",
                empty_body.len()
            ),
            empty_body
        )
        .await?
        .status,
        200
    );
    assert!(storage.join("empty").is_dir());
    assert!(!storage.join("bad").exists());
    server.disable().await;
    Ok(())
}
