use super::*;

pub(super) static BRIDGE_TEST_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn incompatible_or_malformed_requests_never_initialize_the_runtime() {
    assert!(dispatch(VERSION + 1, br#"{"op":"close"}"#).is_err());
    assert!(dispatch(VERSION, br#"{"op":"network","key":"wifi","ips":["bad"]}"#).is_err());
    assert!(serde_json::from_slice::<Request>(br#"{"op":"unexpected"}"#).is_err());
}

fn verify_tab_navigation(page: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    let navigate = |action: Value| -> Result<Value, Box<dyn std::error::Error>> {
        let request = json!({"op":"navigate","action":action,"first":0});
        dispatch(VERSION, &serde_json::to_vec(&request)?)?;
        Ok(dispatch(VERSION, page)?)
    };
    let root = navigate(json!({"type":"new"}))?;
    assert_eq!(root.get("path"), Some(&json!("")));
    let tabs = root
        .pointer("/navigation/tabs")
        .and_then(Value::as_array)
        .ok_or("missing tabs")?;
    assert_eq!(tabs.len(), 2);
    let id = tabs
        .first()
        .and_then(|tab| tab.get("id"))
        .ok_or("missing tab id")?;
    let nested = navigate(json!({"type":"switch","id":id}))?;
    assert_eq!(
        nested.pointer("/navigation/breadcrumbs"),
        Some(&json!(["Internal storage", "новая"]))
    );
    let closed = navigate(json!({"type":"close","id":id}))?;
    assert_eq!(closed.pointer("/navigation/canRestore"), Some(&json!(true)));
    let restored = navigate(json!({"type":"restore"}))?;
    assert_eq!(restored.get("path"), Some(&json!("новая")));
    let parent = navigate(json!({"type":"breadcrumb","index":0}))?;
    assert_eq!(parent.get("path"), Some(&json!("")));
    Ok(())
}

#[test]
fn process_reopen_keeps_the_active_tab_and_recovers_focus_across_revisions()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = BRIDGE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = crate::tests::Fixture::new("bridge")?;
    let storage = fixture.0.join("storage");
    std::fs::create_dir(storage.join("новая"))?;
    for idx in 1..=25_u32 {
        std::fs::write(storage.join(format!("item-{idx:02}.txt")), b"z")?;
    }
    let open = serde_json::to_vec(
        &json!({"op":"open","state":fixture.0.join("state"),"storage":storage}),
    )?;
    assert_eq!(dispatch(VERSION, &open)?, json!({"version":VERSION}));
    let first = dispatch(
        VERSION,
        br#"{"op":"folder","first":0,"visible":8,"width":360,"height":640,"fontScalePct":150,"reducedMotion":true}"#,
    )?;
    assert_eq!(first.pointer("/rows/0/entry/selected"), Some(&json!(false)));
    assert_eq!(first.pointer("/actions/selectionActions"), Some(&json!([])));
    assert_eq!(first.pointer("/metrics/rowHeight"), Some(&json!(75)));
    assert_eq!(
        first.pointer("/metrics/secondaryTextSize"),
        Some(&json!(18))
    );
    assert_eq!(first.pointer("/metrics/transitionMs"), Some(&json!(0)));
    assert_eq!(
        first.pointer("/rows/0/rowId/stableId"),
        Some(&json!("row:новая"))
    );
    assert_eq!(
        first.pointer("/rows/0/toggleId/stableId"),
        Some(&json!("toggle:новая"))
    );
    assert_ne!(
        first.pointer("/rows/0/rowId/virtualId"),
        first.pointer("/rows/0/toggleId/virtualId")
    );

    let focus_move = dispatch(VERSION, br#"{"op":"focus","key":"down"}"#)?;
    assert_eq!(
        focus_move.pointer("/focus/path"),
        Some(&json!("item-01.txt"))
    );
    let focus_toggle = dispatch(VERSION, br#"{"op":"focus","key":"right"}"#)?;
    assert_eq!(focus_toggle.pointer("/focus/part"), Some(&json!("toggle")));

    std::fs::write(storage.join("000-before.txt"), b"x")?;
    let after_insert = dispatch(
        VERSION,
        br#"{"op":"folder","first":0,"visible":8,"width":360,"height":640,"forceReload":true}"#,
    )?;
    assert_eq!(
        after_insert.pointer("/focus/path"),
        Some(&json!("item-01.txt"))
    );
    assert_eq!(after_insert.pointer("/focus/part"), Some(&json!("toggle")));
    assert_eq!(
        after_insert.pointer("/focus/fallbackIndex"),
        Some(&json!(2))
    );

    let toggle = first
        .pointer("/rows/0/actions/toggle")
        .ok_or("missing toggle")?;
    let select = json!({"op":"command","command":{"type":"session","sessionId":"android-main","action":toggle}});
    let refresh =
        json!({"op":"folder","first":0,"visible":8,"revision":after_insert.get("revision")});
    for selected in [true, false] {
        dispatch(VERSION, &serde_json::to_vec(&select)?)?;
        let page = dispatch(VERSION, &serde_json::to_vec(&refresh)?)?;
        assert_eq!(
            page.pointer("/rows/0/entry/selected"),
            Some(&json!(selected))
        );
        assert_eq!(
            page.pointer("/actions/selectionActions")
                .and_then(Value::as_array)
                .is_some_and(|actions| !actions.is_empty()),
            selected
        );
        assert_eq!(page.get("revision"), after_insert.get("revision"));
    }

    let action = json!({"op":"command","command":{"type":"session","sessionId":"android-main",
        "action":{"type":"navigate_to","path":"новая"}}});
    dispatch(VERSION, &serde_json::to_vec(&action)?)?;
    dispatch(VERSION, &open)?;
    let page = br#"{"op":"folder","first":0,"visible":16}"#;
    let nested = dispatch(VERSION, page)?;
    assert_eq!(nested.get("path"), Some(&json!("новая")));
    assert_eq!(nested.get("total"), Some(&json!(0)));
    assert_eq!(nested.get("focus"), Some(&json!(null)));
    verify_tab_navigation(page)?;
    let close = br#"{"op":"close"}"#;
    dispatch(VERSION, close)?;
    assert!(dispatch(VERSION, page).is_err());
    dispatch(VERSION, &open)?;
    assert_eq!(dispatch(VERSION, page)?.get("path"), Some(&json!("")));
    dispatch(VERSION, close)?;
    Ok(())
}

#[test]
fn bridge_exposes_toolbar_icons_trash_and_conflict_flow() -> Result<(), Box<dyn std::error::Error>>
{
    let _guard = BRIDGE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = crate::tests::Fixture::new("ops")?;
    let storage = fixture.0.join("storage");
    std::fs::create_dir(storage.join("Inbox"))?;
    std::fs::write(storage.join("Inbox/note.txt"), b"incoming")?;
    std::fs::write(storage.join("note.txt"), b"existing")?;
    let open = serde_json::to_vec(
        &json!({"op":"open","state":fixture.0.join("state"),"storage":storage}),
    )?;
    assert_eq!(dispatch(VERSION, &open)?, json!({"version":VERSION}));

    let style = dispatch(VERSION, br#"{"op":"style"}"#)?;
    assert!(style.pointer("/actionIcons/file_plus").is_some());
    assert!(style.pointer("/actionIcons/settings").is_some());
    assert!(style.pointer("/actionIcons/pc_access").is_some());
    assert!(style.pointer("/actionIcons/qr_code").is_some());
    assert!(style.pointer("/actionIcons/key_round").is_some());
    assert!(style.pointer("/actionIcons/tabs").is_some());
    assert!(style.pointer("/actionIcons/scissors").is_some());
    assert!(style.pointer("/light/danger").is_some());
    assert!(style.pointer("/dark/danger").is_some());
    assert_eq!(
        style.get("undoBannerTimeoutMs"),
        Some(&json!(zeex_ui::UNDO_BANNER_TIMEOUT_MS))
    );

    let page = br#"{"op":"folder","first":0,"visible":16,"forceReload":true}"#;
    let initial = dispatch(VERSION, page)?;
    assert_eq!(
        initial.pointer("/toolbar/selectionMode"),
        Some(&json!(false))
    );
    assert_eq!(initial.pointer("/toolbar/renameSelection"), None);
    assert_eq!(initial.pointer("/toolbar/danger"), Some(&json!(null)));
    assert_eq!(
        initial.pointer("/toolbar/primaryGroups/0/kind"),
        Some(&json!("create"))
    );
    assert_eq!(
        initial.pointer("/toolbar/primaryGroups/1/kind"),
        Some(&json!("selection"))
    );

    let select = json!({"op":"command","command":{"type":"session","sessionId":"android-main","action":{"type":"select_only","path":"Inbox/note.txt"}}});
    let nav_inbox = json!({"op":"command","command":{"type":"session","sessionId":"android-main","action":{"type":"navigate_to","path":"Inbox"}}});
    dispatch(VERSION, &serde_json::to_vec(&nav_inbox)?)?;
    dispatch(VERSION, &serde_json::to_vec(&select)?)?;
    let sel_page = dispatch(VERSION, page)?;
    assert_eq!(
        sel_page.pointer("/toolbar/selectionMode"),
        Some(&json!(true))
    );
    assert_eq!(
        sel_page.pointer("/toolbar/renameSelection"),
        Some(&json!({ "start": 0, "end": 4 }))
    );
    assert_eq!(
        sel_page.pointer("/toolbar/danger/id"),
        Some(&json!("delete"))
    );
    assert_eq!(
        sel_page.pointer("/toolbar/primaryGroups/0/kind"),
        Some(&json!("file_actions"))
    );
    assert_eq!(
        sel_page.pointer("/toolbar/primaryGroups/1/kind"),
        Some(&json!("selection"))
    );

    let copy = json!({"op":"command","command":{"type":"session","sessionId":"android-main","action":{"type":"copy_selected"}}});
    dispatch(VERSION, &serde_json::to_vec(&copy)?)?;
    let up = json!({"op":"command","command":{"type":"session","sessionId":"android-main","action":{"type":"navigate_up"}}});
    dispatch(VERSION, &serde_json::to_vec(&up)?)?;
    let paste = json!({"op":"command","command":{"type":"paste_clipboard","sessionId":"android-main","destinationDir":"","conflictResolution":null}});
    let conflict = dispatch(VERSION, &serde_json::to_vec(&paste)?)?;
    assert_eq!(conflict.get("type"), Some(&json!("conflict_required")));
    let conflict_id = conflict
        .get("conflictId")
        .and_then(Value::as_str)
        .ok_or("missing conflict id")?;
    let resolve = json!({"op":"command","command":{"type":"resolve_conflict","sessionId":"android-main","conflictId":conflict_id,"resolution":{"policy":"overwrite","applyToAll":false}}});
    let resolved = dispatch(VERSION, &serde_json::to_vec(&resolve)?)?;
    assert_eq!(resolved.get("type"), Some(&json!("transfer_completed")));

    let trash = dispatch(VERSION, br#"{"op":"trash"}"#)?;
    let items = trash
        .get("items")
        .and_then(Value::as_array)
        .ok_or("missing trash items")?;
    assert_eq!(items.len(), 1);
    assert_eq!(
        items.first().and_then(|item| item.get("reasonLabel")),
        Some(&json!("Overwritten"))
    );

    let close = br#"{"op":"close"}"#;
    dispatch(VERSION, close)?;
    Ok(())
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut s1 = 1_u32;
    let mut s2 = 0_u32;
    for &byte in bytes {
        s1 = (s1 + u32::from(byte)) % MOD;
        s2 = (s2 + s1) % MOD;
    }
    (s2 << 16) | s1
}

fn push_png_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).unwrap_or(0);
    out.extend_from_slice(&len.to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let checksum = crc32(out.get(crc_start..).unwrap_or(&[]));
    out.extend_from_slice(&checksum.to_be_bytes());
}

fn make_rgb_png(width: u32, height: u32) -> Vec<u8> {
    let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_png_chunk(&mut out, *b"IHDR", &ihdr);

    let mut raw = Vec::new();
    for y in 0..height {
        raw.push(0);
        for x in 0..width {
            raw.push(u8::try_from((x * 40) % 256).unwrap_or(0));
            raw.push(u8::try_from((y * 60) % 256).unwrap_or(0));
            raw.push(180);
        }
    }
    let raw_len = u16::try_from(raw.len()).unwrap_or(0);
    let mut zlib = Vec::with_capacity(raw.len() + 11);
    zlib.extend_from_slice(&[0x78, 0x01, 0x01]);
    zlib.extend_from_slice(&raw_len.to_le_bytes());
    zlib.extend_from_slice(&(!raw_len).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    push_png_chunk(&mut out, *b"IDAT", &zlib);
    push_png_chunk(&mut out, *b"IEND", &[]);
    out
}

fn decode_binary_frame(frame: &[u8]) -> Result<(Value, &[u8]), Box<dyn std::error::Error>> {
    assert_eq!(frame.first().copied(), Some(BINARY_FRAME_MAGIC));
    let len_bytes: [u8; 4] = frame
        .get(1..5)
        .ok_or("missing binary frame header length")?
        .try_into()?;
    let meta_len = usize::try_from(u32::from_be_bytes(len_bytes))?;
    let meta_end = 5 + meta_len;
    let meta = serde_json::from_slice(frame.get(5..meta_end).ok_or("truncated metadata")?)?;
    let bytes = frame.get(meta_end..).ok_or("missing binary payload")?;
    Ok((meta, bytes))
}

fn verify_text_edit_and_conflict(
    storage: &std::path::Path,
    doc_id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let update = json!({"op":"command","command":{"type":"update_text_document","sessionId":"android-main","documentId":doc_id,"content":"first\nupdated"}});
    let updated = dispatch(VERSION, &serde_json::to_vec(&update)?)?;
    assert_eq!(updated.pointer("/snapshot/isDirty"), Some(&json!(true)));
    assert_eq!(updated.pointer("/snapshot/canUndo"), Some(&json!(true)));

    let undo = json!({"op":"command","command":{"type":"undo_text_document","sessionId":"android-main","documentId":doc_id}});
    let undone = dispatch(VERSION, &serde_json::to_vec(&undo)?)?;
    assert_eq!(
        undone.pointer("/snapshot/content"),
        Some(&json!("first\nsecond"))
    );
    assert_eq!(undone.pointer("/snapshot/canRedo"), Some(&json!(true)));

    let redo = json!({"op":"command","command":{"type":"redo_text_document","sessionId":"android-main","documentId":doc_id}});
    let redone = dispatch(VERSION, &serde_json::to_vec(&redo)?)?;
    assert_eq!(
        redone.pointer("/snapshot/content"),
        Some(&json!("first\nupdated"))
    );

    let save = json!({"op":"command","command":{"type":"save_text_document","sessionId":"android-main","documentId":doc_id,"mode":"strict_revision"}});
    let saved = dispatch(VERSION, &serde_json::to_vec(&save)?)?;
    assert_eq!(saved.get("type"), Some(&json!("text_document_saved")));
    assert_eq!(
        std::fs::read(storage.join("notes.txt"))?,
        b"first\r\nupdated"
    );

    std::fs::write(storage.join("notes.txt"), b"external\r\nchange")?;
    let conflicting_edit = json!({"op":"command","command":{"type":"update_text_document","sessionId":"android-main","documentId":doc_id,"content":"local\nwin"}});
    dispatch(VERSION, &serde_json::to_vec(&conflicting_edit)?)?;
    let conflict = dispatch(VERSION, &serde_json::to_vec(&save)?)?;
    assert_eq!(
        conflict.get("type"),
        Some(&json!("text_document_external_conflict"))
    );
    let force_save = json!({"op":"command","command":{"type":"save_text_document","sessionId":"android-main","documentId":doc_id,"mode":"force_overwrite"}});
    let forced = dispatch(VERSION, &serde_json::to_vec(&force_save)?)?;
    assert_eq!(forced.get("type"), Some(&json!("text_document_saved")));
    assert_eq!(std::fs::read(storage.join("notes.txt"))?, b"local\r\nwin");
    Ok(())
}

#[test]
fn bridge_edits_text_files_and_handles_binary_oversized_and_conflicts()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = BRIDGE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = crate::tests::Fixture::new("text-editors")?;
    let storage = fixture.0.join("storage");
    std::fs::write(storage.join("notes.txt"), b"first\r\nsecond")?;
    std::fs::write(storage.join("binary.txt"), b"bad\0data")?;
    std::fs::write(
        storage.join("oversized.txt"),
        vec![b'a'; 2 * 1024 * 1024 + 128],
    )?;

    let open = serde_json::to_vec(
        &json!({"op":"open","state":fixture.0.join("state"),"storage":storage}),
    )?;
    assert_eq!(dispatch(VERSION, &open)?, json!({"version":VERSION}));

    let folder = dispatch(
        VERSION,
        br#"{"op":"folder","first":0,"visible":16,"forceReload":true}"#,
    )?;
    let rows = folder
        .get("rows")
        .and_then(Value::as_array)
        .ok_or("missing rows")?;
    assert!(rows.iter().any(|row| {
        row.pointer("/entry/name") == Some(&json!("notes.txt"))
            && row.get("viewer") == Some(&json!("text"))
    }));

    let select_txt = json!({"op":"command","command":{"type":"session","sessionId":"android-main","action":{"type":"select_only","path":"notes.txt"}}});
    dispatch(VERSION, &serde_json::to_vec(&select_txt)?)?;
    let with_selection = dispatch(VERSION, br#"{"op":"folder","first":0,"visible":16}"#)?;
    assert!(
        with_selection
            .pointer("/toolbar/primary")
            .and_then(Value::as_array)
            .is_some_and(|items| items
                .iter()
                .any(|item| item.get("id") == Some(&json!("edit_text"))))
    );

    let opened = dispatch(VERSION, br#"{"op":"open_text","path":"notes.txt"}"#)?;
    assert_eq!(opened.get("mode"), Some(&json!("editable")));
    assert_eq!(
        opened.pointer("/meta/lineEndingLabel"),
        Some(&json!("CRLF"))
    );
    let doc_id = opened
        .get("documentId")
        .and_then(Value::as_str)
        .ok_or("missing documentId")?
        .to_owned();
    verify_text_edit_and_conflict(&storage, &doc_id)?;

    let close_doc = json!({"op":"command","command":{"type":"close_text_document","sessionId":"android-main","documentId":doc_id}});
    dispatch(VERSION, &serde_json::to_vec(&close_doc)?)?;

    let binary_err = dispatch(VERSION, br#"{"op":"open_text","path":"binary.txt"}"#);
    assert!(binary_err.is_err());
    if let Err(err) = binary_err {
        assert!(error_payload(&err).get("message").is_some());
    }

    let oversized = dispatch(VERSION, br#"{"op":"open_text","path":"oversized.txt"}"#)?;
    assert_eq!(oversized.get("mode"), Some(&json!("read_only_too_large")));
    let next_offset = oversized
        .pointer("/window/nextByteOffset")
        .and_then(Value::as_u64)
        .ok_or("missing nextByteOffset")?;
    let page2 = dispatch(
        VERSION,
        &serde_json::to_vec(
            &json!({"op":"text_window","path":"oversized.txt","offsetBytes":next_offset}),
        )?,
    )?;
    assert_eq!(
        page2.pointer("/window/byteOffset"),
        Some(&json!(next_offset))
    );

    dispatch(VERSION, br#"{"op":"close"}"#)?;
    Ok(())
}

#[test]
fn bridge_renders_and_rotates_images_in_binary_frames() -> Result<(), Box<dyn std::error::Error>> {
    let _guard = BRIDGE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = crate::tests::Fixture::new("image-viewer")?;
    let storage = fixture.0.join("storage");
    std::fs::write(storage.join("photo.png"), make_rgb_png(4, 2))?;

    let open = serde_json::to_vec(
        &json!({"op":"open","state":fixture.0.join("state"),"storage":storage}),
    )?;
    assert_eq!(dispatch(VERSION, &open)?, json!({"version":VERSION}));

    let folder = dispatch(
        VERSION,
        br#"{"op":"folder","first":0,"visible":16,"forceReload":true}"#,
    )?;
    assert!(
        folder
            .get("rows")
            .and_then(Value::as_array)
            .is_some_and(|rows| rows.iter().any(|row| {
                row.pointer("/entry/name") == Some(&json!("photo.png"))
                    && row.get("viewer") == Some(&json!("image"))
            }))
    );

    let preview_payload = dispatch_payload(
        VERSION,
        br#"{"op":"image_preview","path":"photo.png","maxWidth":512,"maxHeight":512}"#,
    )?;
    let preview_frame = encode_payload(preview_payload).ok_or("encode preview failed")?;
    let (meta, rgba) = decode_binary_frame(&preview_frame)?;
    assert_eq!(meta.get("width"), Some(&json!(4)));
    assert_eq!(meta.get("height"), Some(&json!(2)));
    assert_eq!(rgba.len(), 4 * 2 * 4);

    let rot_right = dispatch_payload(
        VERSION,
        br#"{"op":"rotate_image","path":"photo.png","direction":"right90","maxWidth":512,"maxHeight":512}"#,
    )?;
    let right_frame = encode_payload(rot_right).ok_or("encode right failed")?;
    let (right_meta, right_rgba) = decode_binary_frame(&right_frame)?;
    assert_eq!(right_meta.get("width"), Some(&json!(2)));
    assert_eq!(right_meta.get("height"), Some(&json!(4)));
    assert_eq!(right_rgba.len(), 2 * 4 * 4);

    let rot_left = dispatch_payload(
        VERSION,
        br#"{"op":"rotate_image","path":"photo.png","direction":"left90","maxWidth":512,"maxHeight":512}"#,
    )?;
    let left_frame = encode_payload(rot_left).ok_or("encode left failed")?;
    let (left_meta, _) = decode_binary_frame(&left_frame)?;
    assert_eq!(left_meta.get("width"), Some(&json!(4)));
    assert_eq!(left_meta.get("height"), Some(&json!(2)));

    std::fs::write(storage.join("corrupt.png"), b"not-a-png")?;
    let corrupt_err = dispatch_payload(
        VERSION,
        br#"{"op":"image_preview","path":"corrupt.png","maxWidth":512,"maxHeight":512}"#,
    );
    assert!(corrupt_err.is_err());
    if let Err(err) = corrupt_err {
        assert!(
            error_payload(&err)
                .get("message")
                .and_then(Value::as_str)
                .is_some_and(|msg| msg.contains("damaged or unreadable"))
        );
    }
    let limit_payload = error_payload(&ZeexError::ImageMemoryLimitExceeded {
        path: "photo-48mp.png".to_owned(),
        required_bytes: 192 * 1024 * 1024,
        limit_bytes: 64 * 1024 * 1024,
    });
    assert!(
        limit_payload
            .get("message")
            .and_then(Value::as_str)
            .is_some_and(|msg| msg.contains("64.0 MB"))
    );

    dispatch(VERSION, br#"{"op":"close"}"#)?;
    Ok(())
}

fn encode_binary_request(
    header: &Value,
    payload: &[u8],
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let meta = serde_json::to_vec(header)?;
    let meta_len = u32::try_from(meta.len())?;
    let mut out = Vec::with_capacity(5 + meta.len() + payload.len());
    out.push(BINARY_FRAME_MAGIC);
    out.extend_from_slice(&meta_len.to_be_bytes());
    out.extend_from_slice(&meta);
    out.extend_from_slice(payload);
    Ok(out)
}

fn scan_rendered_qr(
    qr: &qrcodegen::QrCode,
    padding: usize,
) -> Result<Value, Box<dyn std::error::Error>> {
    let (w, h, stride, pixels) =
        crate::qr_decode::test_support::render_qr_grayscale(qr, 6, 4, padding);
    let req = encode_binary_request(
        &json!({"op":"scan_qr_frame","width":w,"height":h,"rowStride":stride}),
        &pixels,
    )?;
    Ok(dispatch(VERSION, &req)?)
}

fn start_tls_pc_access() -> Result<String, Box<dyn std::error::Error>> {
    let port = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port();
    let update_port = json!({
        "op":"command",
        "command":{
            "type":"update_pc_access_transport",
            "sessionId":"android-main",
            "settings":{
                "securityMode":"tls",
                "bindHost":"127.0.0.1",
                "port":port,
                "allowHttpOverrideAcknowledged":false,
                "autoResetHttpToTlsOnDisable":true,
                "autoResetHttpToTlsOnNetworkChange":true
            }
        }
    });
    dispatch(VERSION, &serde_json::to_vec(&update_port)?)?;
    let status = dispatch(
        VERSION,
        br#"{"op":"network","key":"wifi-qr","ips":["127.0.0.1"],"deviceName":"Test Phone"}"#,
    )?;
    let url = status
        .get("url")
        .and_then(Value::as_str)
        .ok_or("missing url")?;
    Ok(url.to_owned())
}

#[test]
fn bridge_scans_qr_frames_verifies_cert_without_leaking_secrets_and_requires_confirmation()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = BRIDGE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = crate::tests::Fixture::new("qr-bridge")?;
    let storage = fixture.0.join("storage");
    let open = serde_json::to_vec(
        &json!({"op":"open","state":fixture.0.join("state"),"storage":storage}),
    )?;
    assert_eq!(dispatch(VERSION, &open)?, json!({"version":VERSION}));

    let blank_frame = encode_binary_request(
        &json!({"op":"scan_qr_frame","width":64,"height":64,"rowStride":64}),
        &vec![240_u8; 64 * 64],
    )?;
    assert_eq!(
        dispatch(VERSION, &blank_frame)?,
        json!({"status":"pc_access_disabled"})
    );

    let url = start_tls_pc_access()?;
    let rt = Builder::new_current_thread().enable_all().build()?;

    let challenge_reject = rt.block_on(zeex_client::Endpoint::start_qr_pairing(
        &url,
        None,
        Some("Desk PC".into()),
    ))?;
    let tampered_payload = {
        let mut parsed = zeex_server::auth::QrPairingPayload::parse(challenge_reject.qr_payload())?;
        parsed.cert_sha256 = Some("00".repeat(32));
        parsed.encode()
    };
    let qr_tampered = crate::qr_decode::test_support::encode_windows_style_qr(&tampered_payload)
        .ok_or("encode qr tampered")?;
    assert_eq!(
        scan_rendered_qr(&qr_tampered, 16)?,
        json!({"status":"certificate_mismatch"})
    );

    let qr_reject =
        crate::qr_decode::test_support::encode_windows_style_qr(challenge_reject.qr_payload())
            .ok_or("encode qr reject")?;
    let scanned_reject = scan_rendered_qr(&qr_reject, 16)?;
    let serialized_reject = serde_json::to_string(&scanned_reject)?;
    assert!(!serialized_reject.contains("nonce"));
    assert!(!serialized_reject.contains("zeex-pair://"));
    assert!(!serialized_reject.contains("zx_clm_"));
    assert_eq!(
        scanned_reject.get("status"),
        Some(&json!("pending_challenge"))
    );
    assert_eq!(scanned_reject.get("clientLabel"), Some(&json!("Desk PC")));
    assert_eq!(scanned_reject.get("transportMode"), Some(&json!("tls")));
    assert_eq!(
        scanned_reject.get("challengeId"),
        Some(&json!(challenge_reject.challenge_id()))
    );
    assert!(rt.block_on(challenge_reject.claim())?.is_none());

    let reject_cmd = json!({
        "op":"confirm_qr_pairing",
        "challengeId":challenge_reject.challenge_id(),
        "approve":false
    });
    let rejected = dispatch(VERSION, &serde_json::to_vec(&reject_cmd)?)?;
    assert_eq!(rejected.get("type"), Some(&json!("pc_pairing_rejected")));
    assert!(rt.block_on(challenge_reject.claim()).is_err());

    let challenge_ok = rt.block_on(zeex_client::Endpoint::start_qr_pairing(
        &url,
        None,
        Some("Workstation".into()),
    ))?;
    let qr_ok = crate::qr_decode::test_support::encode_cli_qr(challenge_ok.qr_payload())
        .ok_or("encode qr ok")?;
    let scanned_ok = scan_rendered_qr(&qr_ok, 24)?;
    assert_eq!(scanned_ok.get("status"), Some(&json!("pending_challenge")));
    assert_eq!(scanned_ok.get("clientLabel"), Some(&json!("Workstation")));

    let approve_cmd = json!({
        "op":"confirm_qr_pairing",
        "challengeId":challenge_ok.challenge_id(),
        "approve":true
    });
    let approved = dispatch(VERSION, &serde_json::to_vec(&approve_cmd)?)?;
    assert_eq!(approved.get("type"), Some(&json!("pc_pairing_approved")));
    let client = rt
        .block_on(challenge_ok.claim())?
        .ok_or("expected approved client")?;
    rt.block_on(client.execute(&CoreCommand::GetContractVersion))?;
    rt.block_on(client.disconnect());

    dispatch(VERSION, br#"{"op":"close"}"#)?;
    Ok(())
}

#[test]
fn bridge_exposes_hidden_and_read_only_protection_for_critical_paths()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = BRIDGE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = crate::tests::Fixture::new("readonly-bridge")?;
    let storage = fixture.0.join("storage");
    std::fs::write(storage.join(".nomedia"), b"")?;
    std::fs::create_dir_all(storage.join(".zeex-temp"))?;
    std::fs::write(storage.join(".zeex-temp/audit.txt"), b"protected text")?;
    std::fs::write(storage.join(".zeex-temp/pic.png"), make_rgb_png(8, 4))?;

    let open = serde_json::to_vec(
        &json!({"op":"open","state":fixture.0.join("state"),"storage":storage}),
    )?;
    assert_eq!(dispatch(VERSION, &open)?, json!({"version":VERSION}));

    let style = dispatch(VERSION, br#"{"op":"style"}"#)?;
    assert!(style.pointer("/actionIcons/lock").is_some());

    let root_page = dispatch(
        VERSION,
        br#"{"op":"folder","first":0,"visible":16,"forceReload":true}"#,
    )?;
    assert_eq!(root_page.get("readonly"), Some(&json!(false)));
    let rows = root_page
        .get("rows")
        .and_then(Value::as_array)
        .ok_or("missing rows")?;
    assert!(rows.iter().any(|row| {
        row.pointer("/entry/name") == Some(&json!(".nomedia"))
            && row.pointer("/entry/hidden") == Some(&json!(true))
            && row.pointer("/entry/readonly") == Some(&json!(false))
    }));
    assert!(rows.iter().any(|row| {
        row.pointer("/entry/name") == Some(&json!(".zeex-temp"))
            && row.pointer("/entry/hidden") == Some(&json!(true))
            && row.pointer("/entry/readonly") == Some(&json!(true))
            && row.pointer("/entry/protected") == Some(&json!(true))
    }));

    let nav_temp = json!({"op":"command","command":{"type":"session","sessionId":"android-main","action":{"type":"navigate_to","path":".zeex-temp"}}});
    dispatch(VERSION, &serde_json::to_vec(&nav_temp)?)?;
    let temp_page = dispatch(
        VERSION,
        br#"{"op":"folder","first":0,"visible":16,"forceReload":true}"#,
    )?;
    assert_eq!(temp_page.get("readonly"), Some(&json!(true)));
    assert_eq!(temp_page.pointer("/toolbar/readonly"), Some(&json!(true)));

    let opened_text = dispatch(
        VERSION,
        br#"{"op":"open_text","path":".zeex-temp/audit.txt"}"#,
    )?;
    assert_eq!(opened_text.get("mode"), Some(&json!("read_only_protected")));
    assert!(opened_text.pointer("/meta/readOnlyBanner").is_some());

    let preview_payload = dispatch_payload(
        VERSION,
        br#"{"op":"image_preview","path":".zeex-temp/pic.png","maxWidth":256,"maxHeight":256}"#,
    )?;
    let encoded = encode_payload(preview_payload).ok_or("encode preview")?;
    let (preview_meta, _) = decode_binary_frame(&encoded)?;
    assert_eq!(preview_meta.pointer("/meta/readonly"), Some(&json!(true)));
    assert!(preview_meta.pointer("/meta/readOnlyBanner").is_some());

    let rotate_err = dispatch_payload(
        VERSION,
        br#"{"op":"rotate_image","path":".zeex-temp/pic.png","direction":"right90","maxWidth":256,"maxHeight":256}"#,
    );
    assert!(matches!(rotate_err, Err(ZeexError::ReadOnlyPath { .. })));

    let create_err = dispatch(
        VERSION,
        br#"{"op":"command","command":{"type":"create_file","sessionId":"android-main","path":".zeex-temp/nope.txt"}}"#,
    );
    assert!(matches!(create_err, Err(ZeexError::ReadOnlyPath { .. })));
    if let Err(err) = create_err {
        assert!(error_payload(&err).get("message").is_some());
    }

    dispatch(VERSION, br#"{"op":"close"}"#)?;
    Ok(())
}

fn volume_entry_json(
    id: &str,
    label: &str,
    path: &std::path::Path,
    is_primary: bool,
    removable: bool,
    total_bytes: u64,
    free_bytes: u64,
) -> Value {
    json!({
        "volumeId": id,
        "label": label,
        "path": path,
        "isPrimary": is_primary,
        "removable": removable,
        "totalBytes": total_bytes,
        "freeBytes": free_bytes
    })
}

fn assert_folder_volume_entry(page: &Value, volume_id: &str, name: &str) {
    assert_eq!(page.get("activeVolumeId"), Some(&json!(volume_id)));
    assert!(
        page.get("rows")
            .and_then(Value::as_array)
            .is_some_and(|rows| rows
                .iter()
                .any(|r| r.pointer("/entry/name") == Some(&json!(name))))
    );
}

#[test]
fn bridge_lists_switches_and_heals_storage_volumes() -> Result<(), Box<dyn std::error::Error>> {
    let _guard = BRIDGE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = crate::tests::Fixture::new("volumes-bridge")?;
    let primary = fixture.0.join("primary");
    let sd = fixture.0.join("sd");
    std::fs::create_dir_all(&primary)?;
    std::fs::create_dir_all(&sd)?;
    std::fs::write(primary.join("internal.txt"), b"internal")?;
    std::fs::write(sd.join("card.txt"), b"sd-card")?;

    let p_json = volume_entry_json(
        "primary",
        "Internal storage",
        &primary,
        true,
        false,
        128_000_000_000,
        48_000_000_000,
    );
    let sd_json = volume_entry_json(
        "sd-card",
        "SD Card",
        &sd,
        false,
        true,
        64_000_000_000,
        4_000_000_000,
    );
    let open = serde_json::to_vec(&json!({
        "op": "open",
        "state": fixture.0.join("state"),
        "storage": primary,
        "volumes": [p_json.clone(), sd_json]
    }))?;
    assert_eq!(dispatch(VERSION, &open)?, json!({"version": VERSION}));

    let style = dispatch(VERSION, br#"{"op":"style"}"#)?;
    assert!(style.pointer("/actionIcons/hard_drive").is_some());
    assert!(style.pointer("/actionIcons/sd_card").is_some());

    let page1 = dispatch(
        VERSION,
        br#"{"op":"folder","first":0,"visible":16,"forceReload":true}"#,
    )?;
    assert_folder_volume_entry(&page1, "primary", "internal.txt");
    let vols = page1
        .get("volumes")
        .and_then(Value::as_array)
        .ok_or("missing volumes")?;
    assert_eq!(vols.len(), 2);
    assert_eq!(
        vols.first().and_then(|v| v.get("active")),
        Some(&json!(true))
    );
    assert_eq!(
        vols.get(1).and_then(|v| v.get("highUsage")),
        Some(&json!(true))
    );

    let _ = dispatch(
        VERSION,
        br#"{"op":"navigate","action":{"type":"switch_volume","id":"sd-card"},"first":0}"#,
    )?;
    let page2 = dispatch(
        VERSION,
        br#"{"op":"folder","first":0,"visible":16,"forceReload":false}"#,
    )?;
    assert_folder_volume_entry(&page2, "sd-card", "card.txt");

    let sync = serde_json::to_vec(&json!({"op": "sync_volumes", "volumes": [p_json]}))?;
    let sync_res = dispatch(VERSION, &sync)?;
    assert_eq!(sync_res.get("activeVolumeId"), Some(&json!("primary")));
    assert_eq!(
        sync_res
            .get("volumes")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );

    let healed = dispatch(
        VERSION,
        br#"{"op":"folder","first":0,"visible":16,"forceReload":false}"#,
    )?;
    assert_folder_volume_entry(&healed, "primary", "internal.txt");

    dispatch(VERSION, br#"{"op":"close"}"#)?;
    Ok(())
}

#[test]
fn bridge_style_and_search_text_expose_shared_icons_tokens_and_unicode_matches()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = BRIDGE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let style = dispatch(VERSION, br#"{"op":"style"}"#)?;
    assert!(
        style
            .pointer("/actionIcons/search")
            .and_then(Value::as_array)
            .is_some_and(|strokes| !strokes.is_empty())
    );
    assert!(
        style
            .pointer("/actionIcons/chevron_up")
            .and_then(Value::as_array)
            .is_some_and(|strokes| !strokes.is_empty())
    );
    assert!(
        style
            .pointer("/actionIcons/chevron_down")
            .and_then(Value::as_array)
            .is_some_and(|strokes| !strokes.is_empty())
    );
    assert!(style.pointer("/editorSearch/light/activeMatchBg").is_some());
    assert!(style.pointer("/editorSearch/dark/activeMatchBg").is_some());

    let search_req = serde_json::to_vec(&json!({
        "op": "search_text",
        "content": "Привет 🚀\nПРИВЕТ мир\nStraße",
        "query": "привет",
        "caretUtf16": 0,
        "windowScoped": true,
    }))?;
    let search_response = dispatch(VERSION, &search_req)?;
    assert_eq!(
        search_response.get("counterLabel"),
        Some(&json!("1 / 2 · Window"))
    );
    assert_eq!(
        search_response.get("accessibleStatus"),
        Some(&json!("Match 1 of 2 in current window"))
    );
    assert_eq!(search_response.get("noMatch"), Some(&json!(false)));
    assert_eq!(
        search_response
            .pointer("/matches/1/utf16Start")
            .and_then(Value::as_u64),
        Some(10)
    );

    let miss_req = serde_json::to_vec(&json!({
        "op": "search_text",
        "content": "Привет",
        "query": "missing",
    }))?;
    let miss_response = dispatch(VERSION, &miss_req)?;
    assert_eq!(miss_response.get("counterLabel"), Some(&json!("0 / 0")));
    assert_eq!(miss_response.get("noMatch"), Some(&json!(true)));
    assert!(miss_response.get("activeIndex").is_some_and(Value::is_null));
    Ok(())
}
