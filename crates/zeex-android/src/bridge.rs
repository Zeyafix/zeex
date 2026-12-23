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

use crate::phone::{Phone, internal};

const VERSION: i32 = 2;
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
    Style,
    Folder {
        first: u32,
        visible: u32,
        revision: Option<String>,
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
            } => phone.folder(first, visible, revision).await,
            Request::Style => Ok(json!(zeex_ui::ROW_STYLE)),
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

    #[test]
    fn incompatible_or_malformed_requests_never_initialize_the_runtime() {
        assert!(dispatch(VERSION + 1, br#"{"op":"close"}"#).is_err());
        assert!(dispatch(VERSION, br#"{"op":"network","key":"wifi","ips":["bad"]}"#).is_err());
        assert!(serde_json::from_slice::<Request>(br#"{"op":"unexpected"}"#).is_err());
    }

    #[test]
    fn process_reopen_keeps_the_active_tab_until_storage_access_is_revoked()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = crate::tests::Fixture::new("bridge")?;
        let storage = fixture.0.join("storage");
        std::fs::create_dir(storage.join("новая"))?;
        let open = serde_json::to_vec(
            &json!({"op":"open","state":fixture.0.join("state"),"storage":storage}),
        )?;
        assert_eq!(dispatch(VERSION, &open)?, json!({"version":VERSION}));
        let first = dispatch(VERSION, br#"{"op":"folder","first":0,"visible":1}"#)?;
        assert_eq!(first.pointer("/rows/0/entry/selected"), Some(&json!(false)));
        assert_eq!(first.pointer("/actions/selectionActions"), Some(&json!([])));
        let toggle = first
            .pointer("/rows/0/actions/toggle")
            .ok_or("missing toggle")?;
        let select = json!({"op":"command","command":{"type":"session","sessionId":"android-main","action":toggle}});
        let refresh = json!({"op":"folder","first":0,"visible":1,"revision":first.get("revision")});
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
            assert_eq!(page.get("revision"), first.get("revision"));
        }
        let action = json!({"op":"command","command":{"type":"session","sessionId":"android-main",
            "action":{"type":"navigate_to","path":"новая"}}});
        dispatch(VERSION, &serde_json::to_vec(&action)?)?;
        dispatch(VERSION, &open)?;
        let page = br#"{"op":"folder","first":0,"visible":16}"#;
        assert_eq!(dispatch(VERSION, page)?.get("path"), Some(&json!("новая")));
        let close = br#"{"op":"close"}"#;
        dispatch(VERSION, close)?;
        assert!(dispatch(VERSION, page).is_err());
        dispatch(VERSION, &open)?;
        assert_eq!(dispatch(VERSION, page)?.get("path"), Some(&json!("")));
        dispatch(VERSION, close)?;
        Ok(())
    }
}
