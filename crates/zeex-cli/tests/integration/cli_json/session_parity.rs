use std::error::Error;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use zeex_core::{CoreCommand, CoreEvent, SessionId};
use zeex_server::server::PcAccessServer;
use zeex_server::transport::NetworkIdentity;

use super::support::{TempTestDir, TestResult, cli_binary, data_str, run_cli_json_err};

struct Session {
    child: Child,
    output: BufReader<ChildStdout>,
}

impl Session {
    fn start(args: &[&str]) -> Result<Self, Box<dyn Error>> {
        let mut child = Command::new(cli_binary())
            .args(["--json", "session"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let output = BufReader::new(child.stdout.take().ok_or("missing stdout")?);
        Ok(Self { child, output })
    }

    fn send(&mut self, line: &str) -> TestResult {
        writeln!(self.child.stdin.as_mut().ok_or("missing stdin")?, "{line}")?;
        Ok(())
    }

    fn request(&mut self, command: &Value) -> Result<Value, Box<dyn Error>> {
        self.send(&command.to_string())?;
        let mut line = String::new();
        if self.output.read_line(&mut line)? == 0 {
            return Err(std::io::read_to_string(
                self.child.stderr.take().ok_or("missing stderr")?,
            )?
            .into());
        }
        let mut event: Value = serde_json::from_str(&line)?;
        Ok(event.get_mut("data").ok_or("missing data")?.take())
    }

    fn end(mut self, code: Option<&str>) -> TestResult {
        drop(self.child.stdin.take());
        let result = self.child.wait_with_output()?;
        let stderr = String::from_utf8(result.stderr)?;
        let remaining = if let Some((first, rest)) = stderr.split_once('\n') {
            if serde_json::from_str::<Value>(first)
                .ok()
                .and_then(|v| data_str(&v, "type").map(str::to_owned))
                .as_deref()
                == Some("pairing_pending")
            {
                rest.trim()
            } else {
                stderr.trim()
            }
        } else if serde_json::from_str::<Value>(stderr.trim())
            .ok()
            .and_then(|v| data_str(&v, "type").map(str::to_owned))
            .as_deref()
            == Some("pairing_pending")
        {
            ""
        } else {
            stderr.trim()
        };
        if let Some(expected) = code {
            assert_eq!(result.status.code(), Some(1));
            let error: Value = serde_json::from_str(remaining)?;
            assert_eq!(data_str(&error, "code"), Some(expected));
        } else {
            assert!(result.status.success(), "{stderr}");
            assert_eq!(remaining, "");
        }
        Ok(())
    }
}

async fn approve_pending_on_server(server: &PcAccessServer, approve: bool) -> TestResult {
    let phone_id = SessionId::new("android-phone")?;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        let CoreEvent::PendingPcPairingsListed { requests, .. } = server
            .execute_phone_command(CoreCommand::ListPendingPcPairings {
                session_id: phone_id.clone(),
            })
            .await?
        else {
            return Err("expected pending list".into());
        };
        if let Some(first) = requests.into_iter().next() {
            if approve {
                server
                    .execute_phone_command(CoreCommand::ApprovePcPairing {
                        session_id: phone_id,
                        challenge_id: first.challenge_id,
                        verification_nonce: None,
                        observed_cert_sha256: None,
                        client_label: None,
                    })
                    .await?;
            } else {
                server
                    .execute_phone_command(CoreCommand::RejectPcPairing {
                        session_id: phone_id,
                        challenge_id: first.challenge_id,
                    })
                    .await?;
            }
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Err("timed out waiting for pending manual pairing".into())
}

fn page(tab: &Value, offset: u32, revision: &Value) -> Value {
    json!({"type":"list_directory_range","tabId":tab,"path":"docs","range":{"offset":offset,"limit":1,"revision":revision}})
}

fn edit_text(session: &mut Session, root: &Path) -> TestResult {
    let opened = session.request(&json!({"type":"open_text_document","path":"new/renamed.txt"}))?;
    let id = opened
        .pointer("/outcome/documentId")
        .ok_or("missing document")?;
    session.request(&json!({"type":"update_text_document","documentId":id,"content":"Правка"}))?;
    for command in ["undo_text_document", "redo_text_document"] {
        session.request(&json!({"type":command,"documentId":id}))?;
    }
    session
        .request(&json!({"type":"save_text_document","documentId":id,"mode":"strict_revision"}))?;
    session.request(&json!({"type":"close_text_document","documentId":id}))?;
    let read = session
        .request(&json!({"type":"read_text_window","path":"new/renamed.txt","offsetBytes":0}))?;
    assert_eq!(read.pointer("/window/content"), Some(&json!("Правка")));
    assert_eq!(fs::read_to_string(root.join("new/renamed.txt"))?, "Правка");
    Ok(())
}

fn navigation_and_selection(session: &mut Session, tab: &Value) -> TestResult {
    let mut action = |input: Value| -> Result<zeex_core::SessionSnapshot, Box<dyn Error>> {
        let event = session.request(&json!({"type":"session","action":input}))?;
        Ok(serde_json::from_value(
            event.get("snapshot").ok_or("missing snapshot")?.clone(),
        )?)
    };
    let all = action(json!({"type":"select_all"}))?;
    let active = all.active_tab().ok_or("no active tab")?;
    assert_eq!(
        active.selection.selected_paths,
        ["docs/a.txt", "docs/b.txt"]
    );
    assert!(
        !all.context_actions
            .selection_actions
            .contains(&zeex_core::SelectionContextAction::Rename)
    );
    let single = action(json!({"type":"toggle_selection","path":"docs/b.txt"}))?;
    assert!(
        single
            .context_actions
            .selection_actions
            .contains(&zeex_core::SelectionContextAction::Rename)
    );
    let back = action(json!({"type":"back"}))?;
    let active = back.active_tab().ok_or("no active tab")?;
    assert!(active.selection.is_empty());
    assert_eq!(active.current_path, "");
    let docs = json!({"type":"navigate_to","path":"docs"});
    action(docs.clone())?;
    let many = action(json!({"type":"select_many","paths":["docs/b.txt","docs/a.txt"]}))?;
    assert_eq!(many.active_tab().ok_or("no active tab")?.selection.len(), 2);
    let cleared = action(json!({"type":"clear_selection"}))?;
    assert_eq!(
        cleared.active_tab().ok_or("no active tab")?.current_path,
        "docs"
    );
    assert!(
        cleared
            .active_tab()
            .ok_or("no active tab")?
            .selection
            .is_empty()
    );
    let parent = action(json!({"type":"navigate_to_breadcrumb","index":0}))?;
    assert_eq!(parent, back);
    action(docs.clone())?;
    assert_eq!(action(json!({"type":"navigate_up"}))?, parent);
    action(docs)?;
    action(json!({"type":"switch_next_tab"}))?;
    let switched = action(json!({"type":"switch_tab","tabId":tab}))?;
    assert_eq!(switched, cleared);
    Ok(())
}

fn overwrite_and_restore(session: &mut Session, root: &Path) -> TestResult {
    let copy = json!({"type":"copy_entries","sources":["docs/a.txt","docs/b.txt"],"destinationDir":"backup"});
    let conflict = session.request(&copy)?;
    let resolved = session.request(&json!({
        "type":"resolve_conflict","conflictId":conflict.get("conflictId").ok_or("missing conflict")?,
        "resolution":{"policy":"overwrite","applyToAll":true}
    }))?;
    assert_eq!(
        resolved.get("appliedToAllPolicy"),
        Some(&json!("overwrite"))
    );
    assert_eq!(fs::read(root.join("backup/a.txt"))?, b"a");
    assert_eq!(fs::read(root.join("backup/b.txt"))?, b"b");
    let trash = session.request(&json!({"type":"list_trash"}))?;
    let CoreEvent::TrashListed { items, .. } = serde_json::from_value(trash)? else {
        return Err("expected replaced files".into());
    };
    assert_eq!(items.len(), 2);
    let ids: Vec<_> = items.iter().map(|item| &item.id).collect();
    session.request(&json!({"type":"restore_from_trash","itemIds":ids,"conflictResolution":{"policy":"overwrite","applyToAll":true}}))?;
    for name in ["a.txt", "b.txt"] {
        assert_eq!(fs::read(root.join("backup").join(name))?, b"old");
    }
    let trash = session.request(&json!({"type":"list_trash"}))?;
    let CoreEvent::TrashListed { items, .. } = serde_json::from_value(trash)? else {
        return Err("expected displaced copies".into());
    };
    assert_eq!(items.len(), 2);
    for item in items {
        session.request(&json!({"type":"delete_trash_item_permanently","itemId":item.id}))?;
    }
    Ok(())
}

fn verify_rename_clears_selection(session: &mut Session) -> TestResult {
    let action = |kind| json!({"type":"session","action":{"type":kind}});
    session.request(&json!({"type":"create_directory","path":"new"}))?;
    session.request(&json!({"type":"create_file","path":"new/name.txt"}))?;
    session.request(&json!({"type":"session","action":{"type":"navigate_to","path":"new"}}))?;
    session.request(
        &json!({"type":"session","action":{"type":"select_only","path":"new/name.txt"}}),
    )?;
    session.request(
        &json!({"type":"rename_entry","fromPath":"new/name.txt","toPath":"new/renamed.txt"}),
    )?;
    let after_rename = session.request(&action("get_snapshot"))?;
    let active_id = after_rename
        .pointer("/snapshot/activeTabId")
        .and_then(Value::as_str)
        .ok_or("missing active tab id after rename")?;
    let active_tab = after_rename
        .pointer("/snapshot/tabs")
        .and_then(Value::as_array)
        .and_then(|tabs| {
            tabs.iter()
                .find(|tab| tab.get("tabId").and_then(Value::as_str) == Some(active_id))
        })
        .ok_or("missing active tab after rename")?;
    assert_eq!(
        active_tab.pointer("/selection/selectedPaths"),
        Some(&json!([]))
    );
    assert_eq!(
        after_rename.pointer("/snapshot/contextActions/selectionActions"),
        Some(&json!([]))
    );
    let reselected = session.request(
        &json!({"type":"session","action":{"type":"select_only","path":"new/renamed.txt"}}),
    )?;
    assert_eq!(
        reselected.pointer("/snapshot/tabs/1/selection/selectedPaths"),
        Some(&json!(["new/renamed.txt"]))
    );
    session.request(&action("clear_selection"))?;
    session.request(&json!({"type":"session","action":{"type":"navigate_to","path":"docs"}}))?;
    Ok(())
}

fn exercise(session: &mut Session, root: &Path) -> TestResult {
    let tab = session
        .request(&json!({"type":"open_tab","path":"docs"}))?
        .get("tabId")
        .ok_or("missing tab")?
        .clone();
    navigation_and_selection(session, &tab)?;
    let first = session.request(&page(&tab, 0, &Value::Null))?;
    assert_eq!(
        first
            .pointer("/page/entries/0/name")
            .ok_or("missing entry")?,
        "a.txt"
    );
    assert_eq!(
        first
            .pointer("/page/nextOffset")
            .ok_or("missing next offset")?,
        1
    );
    let second = session.request(&page(
        &tab,
        1,
        first.pointer("/page/revision").ok_or("missing revision")?,
    ))?;
    assert_eq!(
        second
            .pointer("/page/entries/0/name")
            .ok_or("missing entry")?,
        "b.txt"
    );
    assert!(
        second
            .pointer("/page/nextOffset")
            .ok_or("missing next offset")?
            .is_null()
    );
    let action = |kind| json!({"type":"session","action":{"type":kind}});
    session
        .request(&json!({"type":"session","action":{"type":"select_only","path":"docs/a.txt"}}))?;
    session.request(&action("copy_selected"))?;
    session.request(&action("switch_previous_tab"))?;
    session.request(&json!({"type":"paste_clipboard","destinationDir":""}))?;
    let conflict = session.request(&json!({"type":"paste_clipboard","destinationDir":""}))?;
    session.request(&json!({"type":"cancel_conflict","conflictId":conflict.get("conflictId").ok_or("missing conflict")?}))?;
    session.request(&json!({"type":"clear_clipboard"}))?;
    session.request(&json!({"type":"close_tab","tabId":tab}))?;
    let restored = session.request(&action("reopen_last_closed_tab"))?;
    assert_eq!(
        restored
            .pointer("/snapshot/tabs/1/currentPath")
            .ok_or("missing restored tab")?,
        "docs"
    );
    verify_rename_clears_selection(session)?;
    session
        .request(&json!({"type":"session","action":{"type":"select_only","path":"docs/b.txt"}}))?;
    session.request(&action("cut_selected"))?;
    session.request(&json!({"type":"paste_clipboard","destinationDir":"new"}))?;
    session
        .request(&json!({"type":"move_entries","sources":["new/b.txt"],"destinationDir":"docs"}))?;
    let removed = session.request(&json!({"type":"move_to_trash","paths":["a.txt"]}))?;
    assert!(!root.join("a.txt").exists());
    let trash: CoreEvent = serde_json::from_value(removed)?;
    let CoreEvent::TrashItemsMoved { items, .. } = trash else {
        return Err("expected trash items".into());
    };
    let id = &items.first().ok_or("no trash item")?.id;
    session.request(&json!({"type":"restore_from_trash","itemIds":[id]}))?;
    assert_eq!(fs::read(root.join("a.txt"))?, b"a");
    assert_eq!(fs::read(root.join("docs/b.txt"))?, b"b");
    session.request(&json!({"type":"move_to_trash","paths":["a.txt"]}))?;
    for expected in [1, 0] {
        let cleared = session.request(&json!({"type":"empty_trash"}))?;
        assert_eq!(cleared.get("removedCount"), Some(&json!(expected)));
    }
    assert_eq!(fs::read(root.join("docs/a.txt"))?, b"a");
    overwrite_and_restore(session, root)?;
    edit_text(session, root)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offline_and_https_sessions_page_restore_and_reject_revoked_access() -> TestResult {
    let state = TempTestDir::create("parity-state")?;
    let local = TempTestDir::create("parity-local")?;
    let phone = TempTestDir::create("parity-phone")?;
    for root in [local.path(), phone.path()] {
        fs::create_dir(root.join("docs"))?;
        fs::create_dir(root.join("backup"))?;
        fs::write(root.join("backup/a.txt"), b"old")?;
        fs::write(root.join("backup/b.txt"), b"old")?;
        fs::write(root.join("docs/a.txt"), b"a")?;
        fs::write(root.join("docs/b.txt"), b"b")?;
    }
    let root = &local.path().to_string_lossy();
    let mut offline = Session::start(&["--root", root])?;
    exercise(&mut offline, local.path())?;
    let defaults = zeex_core::PcAccessTransportSettings::secure_default();
    let mut settings = defaults.clone();
    settings.port += 1;
    let updated =
        offline.request(&json!({"type":"update_pc_access_transport","settings":settings}))?;
    assert_eq!(updated.get("settings"), Some(&json!(settings)));
    let reset = offline.request(&json!({"type":"reset_pc_access_transport"}))?;
    assert_eq!(reset.get("settings"), Some(&json!(defaults)));
    let busy = run_cli_json_err(&["--json", "list-trash", "--root", root])?;
    assert_eq!(data_str(&busy, "code"), Some("local_runtime_busy"));
    offline.end(None)?;
    let server = PcAccessServer::with_state_and_storage_dir(state.path(), phone.path())?;
    server
        .enable_with_ephemeral_port(NetworkIdentity::new(
            "wifi:parity",
            vec!["192.168.8.18".parse()?],
        )?)
        .await?;
    let url = format!(
        "https://127.0.0.1:{}",
        server.local_addr().await.ok_or("no listener")?.port()
    );
    let pin = server.leaf_sha256_fingerprint().await.ok_or("no pin")?;
    let remote_args = ["--server-url", &url, "--tls-fingerprint", &pin];
    let mut remote = Session::start(&remote_args)?;
    approve_pending_on_server(&server, true).await?;
    exercise(&mut remote, phone.path())?;
    let id = server
        .with_auth(|a| a.session_ids().into_iter().next())
        .await
        .ok_or("no session")?;
    assert!(server.revoke_session(&id).await);
    for _ in 0..100 {
        if remote.child.try_wait()?.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    remote.end(Some("session_revoked"))?;
    let retry = Session::start(&remote_args)?;
    approve_pending_on_server(&server, false).await?;
    retry.end(Some("pairing_rejected"))?;
    let mut fresh = Session::start(&remote_args)?;
    approve_pending_on_server(&server, true).await?;
    let snapshot = fresh.request(&json!({"type":"session","action":{"type":"get_snapshot"}}))?;
    assert_ne!(
        snapshot
            .pointer("/snapshot/sessionId")
            .ok_or("missing session")?,
        id.as_str()
    );
    let disconnected = fresh.request(&json!({"type":"disconnect"}))?;
    assert_eq!(disconnected, json!({"type":"disconnected"}));
    fresh.end(None)?;
    server.disable().await;
    Ok(())
}

#[test]
fn local_pages_expire_on_mutation_and_process_exit_without_losing_tabs() -> TestResult {
    let temp = TempTestDir::create("offline-pages")?;
    fs::create_dir(temp.path().join("docs"))?;
    let root = temp.path().to_string_lossy();
    let args = ["--local", &root, "--session-id", "agent"];
    let mut session = Session::start(&args)?;
    let tab = session
        .request(&json!({"type":"open_tab","path":"docs"}))?
        .get("tabId")
        .ok_or("missing tab")?
        .clone();
    let first = session.request(&page(&tab, 0, &Value::Null))?;
    let old = page(
        &tab,
        0,
        first.pointer("/page/revision").ok_or("missing revision")?,
    );
    session.request(&json!({"type":"create_file","path":"docs/new.txt"}))?;
    session.send(&old.to_string())?;
    session.end(Some("stale_directory"))?;
    let mut next = Session::start(&args)?;
    let current = next.request(&page(&tab, 0, &Value::Null))?;
    assert_eq!(
        current
            .pointer("/page/entries/0/name")
            .ok_or("missing entry")?,
        "new.txt"
    );
    let stale = page(
        &tab,
        0,
        current
            .pointer("/page/revision")
            .ok_or("missing revision")?,
    );
    next.end(None)?;
    let mut restarted = Session::start(&args)?;
    restarted.send(&stale.to_string())?;
    restarted.end(Some("stale_directory"))?;
    let mut wrong = Session::start(&args)?;
    wrong.send(r#"{"type":"create_file","sessionId":"someone","path":"forbidden"}"#)?;
    wrong.end(Some("permission_denied"))?;
    assert!(!temp.path().join("forbidden").exists());
    Ok(())
}
