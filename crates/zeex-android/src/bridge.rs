use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Mutex;

use jni::JNIEnv;
use jni::objects::{JByteArray, JObject};
use jni::sys::{jbyteArray, jint};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::runtime::{Builder, Runtime};
use zeex_core::{CoreCommand, ZeexError};
use zeex_ui::{FocusKey, RowFocusPart};

use crate::phone::{FolderQuery, Phone, internal};

const VERSION: i32 = 4;
static PROCESS: Mutex<Option<Process>> = Mutex::new(None);

struct Process {
    phone: Phone,
    runtime: Runtime,
}

impl Drop for Process {
    fn drop(&mut self) {
        self.runtime.block_on(self.phone.disable());
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Open {
        state: PathBuf,
        storage: PathBuf,
    },
    Close,
    Command {
        command: Box<CoreCommand>,
    },
    Navigate {
        action: zeex_ui::NavigationAction,
        first: u32,
    },
    Style,
    Trash,
    Folder {
        first: u32,
        visible: u32,
        revision: Option<String>,
        #[serde(default)]
        width: Option<u32>,
        #[serde(default)]
        height: Option<u32>,
        #[serde(default, rename = "fontScalePct")]
        font_scale_pct: Option<u16>,
        #[serde(default, rename = "reducedMotion")]
        reduced_motion: Option<bool>,
        #[serde(default, rename = "forceReload")]
        force_reload: bool,
    },
    Focus {
        #[serde(default)]
        key: Option<FocusKey>,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        part: Option<RowFocusPart>,
    },
    Changed,
    Network {
        key: String,
        ips: Vec<IpAddr>,
    },
    Disable,
    Status,
}

impl Process {
    fn dispatch(slot: &mut Option<Self>, request: Request) -> Result<Value, ZeexError> {
        match request {
            Request::Open { state, storage } => {
                if slot.is_none() {
                    let runtime = Builder::new_multi_thread()
                        .worker_threads(2)
                        .enable_all()
                        .build()
                        .map_err(|e| internal(&e.to_string()))?;
                    *slot = Some(Self {
                        phone: Phone::open(&state, &storage)?,
                        runtime,
                    });
                }
                Ok(json!({"version": VERSION}))
            }
            Request::Close => {
                *slot = None;
                Ok(json!({}))
            }
            operation => {
                let process = slot.as_mut().ok_or_else(|| internal("phone is closed"))?;
                process
                    .runtime
                    .block_on(Self::run(&mut process.phone, operation))
            }
        }
    }

    async fn run(phone: &mut Phone, operation: Request) -> Result<Value, ZeexError> {
        match operation {
            Request::Command { command } => serde_json::to_value(phone.execute(*command).await?)
                .map_err(|e| internal(&e.to_string())),
            Request::Folder {
                first,
                visible,
                revision,
                width,
                height,
                font_scale_pct,
                reduced_motion,
                force_reload,
            } => {
                phone
                    .folder(FolderQuery {
                        first,
                        visible,
                        revision,
                        width,
                        height,
                        font_scale_pct,
                        reduced_motion,
                        force_reload,
                    })
                    .await
            }
            Request::Focus { key, path, part } => Ok(phone.focus(key, path.as_deref(), part)),
            Request::Navigate { action, first } => phone.navigate(action, first).await,
            Request::Style => {
                let mut value = serde_json::to_value(&zeex_ui::ROW_STYLE)
                    .map_err(|e| internal(&e.to_string()))?;
                if let Some(map) = value.as_object_mut() {
                    map.insert("actionIcons".into(), json!(zeex_ui::ACTION_ICONS));
                }
                Ok(value)
            }
            Request::Trash => phone.trash().await,
            Request::Changed => Ok(json!({"changed": phone.changed().await?})),
            Request::Network { key, ips } => {
                phone.network(key, ips).await?;
                Ok(phone.status().await)
            }
            Request::Disable => {
                phone.disable().await;
                Ok(phone.status().await)
            }
            Request::Status => Ok(phone.status().await),
            Request::Open { .. } | Request::Close => {
                Err(internal("unexpected lifecycle operation"))
            }
        }
    }
}

fn dispatch(version: i32, input: &[u8]) -> Result<Value, ZeexError> {
    if version != VERSION {
        return Err(internal("incompatible Android binding"));
    }
    let request = serde_json::from_slice(input).map_err(|e| internal(&e.to_string()))?;
    let mut slot = PROCESS
        .lock()
        .map_err(|_| internal("phone lock poisoned"))?;
    Process::dispatch(&mut slot, request)
}

#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_zeex_app_NativeBridge_exchange__I_3B(
    env: JNIEnv<'_>,
    _object: JObject<'_>,
    version: jint,
    bytes: JByteArray<'_>,
) -> jbyteArray {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let input = env.convert_byte_array(bytes).ok()?;
        let response = dispatch(version, &input).unwrap_or_else(|error| json!({"error": error}));
        let output = serde_json::to_vec(&response).ok()?;
        Some(env.byte_array_from_slice(&output).ok()?.into_raw())
    }))
    .ok()
    .flatten()
    .unwrap_or(std::ptr::null_mut())
}

#[cfg(test)]
mod tests {
    use super::*;

    static BRIDGE_TEST_LOCK: Mutex<()> = Mutex::new(());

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
        assert_eq!(first.pointer("/metrics/rowHeight"), Some(&json!(53)));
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
    fn bridge_exposes_toolbar_icons_trash_and_conflict_flow()
    -> Result<(), Box<dyn std::error::Error>> {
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
        assert!(style.pointer("/light/danger").is_some());
        assert!(style.pointer("/dark/danger").is_some());

        let page = br#"{"op":"folder","first":0,"visible":16,"forceReload":true}"#;
        let initial = dispatch(VERSION, page)?;
        assert_eq!(
            initial.pointer("/toolbar/selectionMode"),
            Some(&json!(false))
        );
        assert_eq!(initial.pointer("/toolbar/danger"), Some(&json!(null)));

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
            sel_page.pointer("/toolbar/danger/id"),
            Some(&json!("delete"))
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
}
