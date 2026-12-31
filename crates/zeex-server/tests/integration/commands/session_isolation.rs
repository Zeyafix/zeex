use std::error::Error;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use zeex_core::{
    ClientKind, CoreCommand, CoreEvent, OpenedTextDocument, PcAccessTransportSettings,
    PreviewRequest, SessionId, TransportSecurityMode, ZeexError,
};
use zeex_server::server::{PcAccessServer, WS_BINDING_HEADER_NAME};
use zeex_server::transport::NetworkIdentity;

use super::support::{
    LiveCommandClient, TempTestDir, TestResult, build_tls_client, create_bound_tls_client,
    pair_via_qr, post_command_https, setup_live_server,
};

async fn post_command_plain_http(
    addr: SocketAddr,
    bearer_token: &str,
    ws_binding_token: &str,
    command: &CoreCommand,
) -> Result<(u16, String), Box<dyn Error>> {
    let body = serde_json::to_vec(command)?;
    let host_header = format!("127.0.0.1:{}", addr.port());
    let head_prefix = format!(
        "POST /api/commands HTTP/1.1\r\nHost: {host_header}\r\nAuthorization: Bearer {bearer_token}\r\n{WS_BINDING_HEADER_NAME}: {ws_binding_token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut stream = TcpStream::connect(addr).await?;
    stream.write_all(head_prefix.as_bytes()).await?;
    stream.write_all(&body).await?;
    stream.flush().await?;

    let mut raw_response = Vec::new();
    let _ = stream.read_to_end(&mut raw_response).await?;
    let text = String::from_utf8(raw_response)?;
    let (head, resp_body) = text
        .split_once("\r\n\r\n")
        .ok_or("malformed HTTP response")?;
    let status_line = head.lines().next().ok_or("missing HTTP status line")?;
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or("missing status code")?
        .parse()?;
    Ok((status_code, resp_body.to_owned()))
}

async fn verify_network_reset_and_disable_purge_open_text_documents(
    server: &PcAccessServer,
    addr: SocketAddr,
) -> TestResult {
    let http_settings = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("127.0.0.1"),
        port: addr.port(),
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    let _ = server.update_settings(http_settings).await?;
    let now = PcAccessServer::now_unix_secs();
    let (http_session, http_ws_binding) = server
        .with_auth_mut(|auth| {
            let issued = pair_via_qr(
                auth,
                "PC HTTP Client",
                TransportSecurityMode::HttpTrustedNetwork,
                now,
            )?;
            let bound = auth.bind_ws_connection(&issued.bearer_token, now)?;
            Ok::<_, Box<dyn Error>>((issued, bound.ws_binding_token))
        })
        .await?;
    let (http_open_status, _) = post_command_plain_http(
        addr,
        &http_session.bearer_token,
        &http_ws_binding,
        &CoreCommand::OpenTextDocument {
            session_id: http_session.summary.session_id.clone(),
            path: String::from("secret.txt"),
            max_editable_bytes: None,
            window_bytes: None,
        },
    )
    .await?;
    assert_eq!(http_open_status, 200);
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::open_text_document_count)
            .await,
        1
    );

    let new_network = NetworkIdentity::new(
        "wifi:cafe",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 99, 10))],
    )?;
    let transition = server.on_network_changed(new_network).await?;
    assert!(transition.revoked_http_sessions);
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::open_text_document_count)
            .await,
        0
    );

    let disable_client = create_bound_tls_client(
        server,
        addr,
        build_tls_client(server.ca_cert_der().await)?,
        "PC TLS Before Disable",
    )
    .await?;
    let _ = disable_client
        .execute(&CoreCommand::OpenTextDocument {
            session_id: disable_client.session_id.clone(),
            path: String::from("secret.txt"),
            max_editable_bytes: None,
            window_bytes: None,
        })
        .await?;
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::open_text_document_count)
            .await,
        1
    );

    let _ = server.disable().await;
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::open_text_document_count)
            .await,
        0
    );
    Ok(())
}

async fn assert_session_b_cannot_hijack_session_a_draft(
    client_b: &LiveCommandClient,
    session_a_id: &SessionId,
    doc_a: &str,
) -> TestResult {
    let spoofed_session = client_b
        .execute_error(
            &CoreCommand::UpdateTextDocument {
                session_id: session_a_id.clone(),
                document_id: doc_a.to_owned(),
                content: String::from("hijacked\n"),
            },
            403,
        )
        .await?;
    assert!(matches!(
        spoofed_session,
        ZeexError::PermissionDenied { .. }
    ));

    let spoofed_doc = client_b
        .execute_error(
            &CoreCommand::UpdateTextDocument {
                session_id: client_b.session_id.clone(),
                document_id: doc_a.to_owned(),
                content: String::from("hijacked-by-doc\n"),
            },
            403,
        )
        .await?;
    assert!(matches!(spoofed_doc, ZeexError::PermissionDenied { .. }));
    Ok(())
}

async fn assert_missing_image_requests_do_not_leak_sessions(
    server: &PcAccessServer,
    client: &LiveCommandClient,
) -> TestResult {
    for missing in [
        "gallery/miss-1.jpg",
        "gallery/miss-2.png",
        "gallery/miss-3.jpg",
    ] {
        let missing_err = client
            .execute_error(
                &CoreCommand::InspectImage {
                    session_id: client.session_id.clone(),
                    path: String::from(missing),
                },
                404,
            )
            .await?;
        assert!(matches!(missing_err, ZeexError::NotFound { .. }));
    }

    for invented in ["invented-1", "invented-2", "invented-3"] {
        let mismatch = client
            .execute_error(
                &CoreCommand::InspectImage {
                    session_id: SessionId::new(invented)?,
                    path: String::from("gallery/miss-1.jpg"),
                },
                403,
            )
            .await?;
        assert!(matches!(mismatch, ZeexError::PermissionDenied { .. }));
    }

    let direct_missing = server
        .with_runtime_mut(|rt| {
            rt.execute(CoreCommand::LoadImagePreview {
                session_id: SessionId::new("direct-invented")?,
                path: String::from("gallery/miss-1.jpg"),
                request: PreviewRequest::new(64, 64),
            })
        })
        .await;
    assert!(matches!(direct_missing, Err(ZeexError::NotFound { .. })));
    Ok(())
}

#[tokio::test]
async fn live_https_session_lifecycle_prevents_missing_file_leaks_and_tears_down_on_revoke_and_disable()
-> TestResult {
    let state_dir = TempTestDir::create("lifecycle-state")?;
    let storage_dir = TempTestDir::create("lifecycle-storage")?;
    fs::create_dir_all(storage_dir.path().join("gallery"))?;

    let (server, client_one) = setup_live_server(state_dir.path(), storage_dir.path()).await?;
    let android_session = SessionId::new("android-primary")?;
    server
        .with_runtime_mut(|rt| {
            rt.sessions_mut()
                .create_session(android_session.clone(), ClientKind::Android)
        })
        .await?;

    assert_eq!(
        server
            .with_runtime(|rt| rt.sessions().list_session_ids().len())
            .await,
        2
    );

    assert_missing_image_requests_do_not_leak_sessions(&server, &client_one).await?;
    assert_eq!(
        server
            .with_runtime(|rt| rt.sessions().list_session_ids().len())
            .await,
        2
    );

    let now = PcAccessServer::now_unix_secs();
    let issued_two = server
        .with_auth_mut(|auth| pair_via_qr(auth, "PC Client 2", TransportSecurityMode::Tls, now))
        .await?;
    let issued_three = server
        .with_auth_mut(|auth| pair_via_qr(auth, "PC Client 3", TransportSecurityMode::Tls, now))
        .await?;
    assert_eq!(
        server
            .with_runtime(|rt| rt.sessions().list_session_ids().len())
            .await,
        4
    );

    assert!(server.revoke_session(&client_one.session_id).await);
    assert_eq!(
        server
            .with_runtime(|rt| rt.sessions().list_session_ids().len())
            .await,
        3
    );
    let (revoked_status, _) = post_command_https(
        client_one.addr,
        Arc::clone(&client_one.client_config),
        Some(&client_one.bearer_token),
        Some(&client_one.ws_binding_token),
        &CoreCommand::InspectImage {
            session_id: client_one.session_id.clone(),
            path: String::from("gallery/miss-1.jpg"),
        },
    )
    .await?;
    assert_eq!(revoked_status, 401);

    let revoked_via_auth_mut = server
        .with_auth_mut(|auth| auth.revoke_session(&issued_two.summary.session_id))
        .await;
    assert!(revoked_via_auth_mut);
    assert_eq!(
        server
            .with_runtime(|rt| rt.sessions().list_session_ids().len())
            .await,
        2
    );

    let _ = server.disable().await;
    let remaining_sessions = server
        .with_runtime(|rt| rt.sessions().list_session_ids())
        .await;
    assert_eq!(remaining_sessions, vec![android_session]);
    assert!(
        server
            .authenticate_bearer(&issued_three.bearer_token, PcAccessServer::now_unix_secs())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn live_https_commands_binds_session_id_and_purges_open_text_documents_on_revocation()
-> TestResult {
    let state_dir = TempTestDir::create("session-bind-state")?;
    let storage_dir = TempTestDir::create("session-bind-storage")?;
    fs::write(storage_dir.path().join("secret.txt"), b"draft-seed\n")?;

    let (server, client_a) = setup_live_server(state_dir.path(), storage_dir.path()).await?;
    let client_b = create_bound_tls_client(
        &server,
        client_a.addr,
        Arc::clone(&client_a.client_config),
        "PC Peer B",
    )
    .await?;

    let CoreEvent::TextDocumentOpened {
        outcome: OpenedTextDocument::Editable {
            document_id: doc_a, ..
        },
        ..
    } = client_a
        .execute(&CoreCommand::OpenTextDocument {
            session_id: client_a.session_id.clone(),
            path: String::from("secret.txt"),
            max_editable_bytes: None,
            window_bytes: None,
        })
        .await?
    else {
        return Err("expected Session A to open secret.txt".into());
    };
    let _ = client_a
        .execute(&CoreCommand::UpdateTextDocument {
            session_id: client_a.session_id.clone(),
            document_id: doc_a.clone(),
            content: String::from("session-a-unsaved-secret\n"),
        })
        .await?;
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::open_text_document_count)
            .await,
        1
    );

    assert_session_b_cannot_hijack_session_a_draft(&client_b, &client_a.session_id, &doc_a).await?;

    assert!(server.revoke_session(&client_a.session_id).await);
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::open_text_document_count)
            .await,
        0
    );

    let (revoked_status, _) = post_command_https(
        client_a.addr,
        Arc::clone(&client_a.client_config),
        Some(&client_a.bearer_token),
        Some(&client_a.ws_binding_token),
        &CoreCommand::ListTrash {
            session_id: client_a.session_id.clone(),
        },
    )
    .await?;
    assert_eq!(revoked_status, 401);

    let spoofed_after_revoke = client_b
        .execute_error(
            &CoreCommand::UndoTextDocument {
                session_id: client_a.session_id.clone(),
                document_id: doc_a,
            },
            403,
        )
        .await?;
    assert!(matches!(
        spoofed_after_revoke,
        ZeexError::PermissionDenied { .. }
    ));

    let _ = client_b
        .execute(&CoreCommand::OpenTextDocument {
            session_id: client_b.session_id.clone(),
            path: String::from("secret.txt"),
            max_editable_bytes: None,
            window_bytes: None,
        })
        .await?;
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::open_text_document_count)
            .await,
        1
    );
    let revoked_all = server.revoke_all_sessions().await;
    assert_eq!(revoked_all, vec![client_b.session_id]);
    assert_eq!(
        server
            .with_runtime(zeex_core::CoreRuntime::open_text_document_count)
            .await,
        0
    );

    verify_network_reset_and_disable_purge_open_text_documents(&server, client_a.addr).await
}

#[tokio::test]
async fn offloaded_empty_trash_works_across_pc_and_phone_paths_and_leaves_runtime_responsive()
-> TestResult {
    let temp = TempTestDir::create("offloaded-empty-trash")?;
    let state = temp.path().join("state");
    let storage = temp.path().join("storage");
    fs::create_dir_all(&state)?;
    fs::create_dir_all(storage.join("nested_folder/sub"))?;
    fs::write(storage.join("nested_folder/sub/inside.txt"), b"inside")?;
    let mut pc_paths = vec![String::from("nested_folder")];
    for idx in 0..25 {
        let name = format!("pc_trash_{idx:02}.txt");
        fs::write(storage.join(&name), b"pc-trash-data")?;
        pc_paths.push(name);
    }

    let (server, pc_a) = setup_live_server(&state, &storage).await?;
    let pc_b = create_bound_tls_client(
        &server,
        pc_a.addr,
        build_tls_client(server.ca_cert_der().await)?,
        "PC B",
    )
    .await?;

    let _ = pc_a
        .execute(&CoreCommand::MoveToTrash {
            session_id: pc_a.session_id.clone(),
            paths: pc_paths,
        })
        .await?;

    let empty_cmd = CoreCommand::EmptyTrash {
        session_id: pc_a.session_id.clone(),
    };
    let volumes_cmd = CoreCommand::ListVolumes {
        session_id: pc_b.session_id.clone(),
    };
    let (empty_res, concurrent_volumes) =
        tokio::join!(pc_a.execute(&empty_cmd), pc_b.execute(&volumes_cmd));
    assert!(matches!(
        empty_res?,
        CoreEvent::TrashEmptied {
            removed_count: 26,
            ..
        }
    ));
    assert!(matches!(
        concurrent_volumes?,
        CoreEvent::VolumesListed { .. }
    ));

    let listed = pc_a
        .execute(&CoreCommand::ListTrash {
            session_id: pc_a.session_id.clone(),
        })
        .await?;
    assert!(matches!(listed, CoreEvent::TrashListed { items, .. } if items.is_empty()));

    let mut phone_paths = Vec::new();
    for idx in 0..10 {
        let name = format!("phone_trash_{idx:02}.txt");
        fs::write(storage.join(&name), b"phone-trash-data")?;
        phone_paths.push(name);
    }
    let phone_session = SessionId::new("android-main")?;
    let _ = server
        .execute_phone_command(CoreCommand::MoveToTrash {
            session_id: phone_session.clone(),
            paths: phone_paths,
        })
        .await?;
    let phone_emptied = server
        .execute_phone_command(CoreCommand::EmptyTrash {
            session_id: phone_session.clone(),
        })
        .await?;
    assert!(matches!(
        phone_emptied,
        CoreEvent::TrashEmptied {
            removed_count: 10,
            ..
        }
    ));
    let phone_listed = server
        .execute_phone_command(CoreCommand::ListTrash {
            session_id: phone_session,
        })
        .await?;
    assert!(matches!(phone_listed, CoreEvent::TrashListed { items, .. } if items.is_empty()));

    let _ = server.disable().await;
    Ok(())
}
