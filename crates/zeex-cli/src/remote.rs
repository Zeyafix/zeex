use std::io::{self, BufRead, Read, Write};

use tokio::sync::mpsc;
use zeex_client::{Client, Endpoint, RemoteError, RemoteFailure, SessionUpdate};
use zeex_core::{CoreCommand, CoreEvent, SessionId};
use zeex_protocol::{ApiEnvelope, MAX_COMMANDS_BODY_BYTES};

pub(crate) struct RemoteConfig {
    pub(crate) server_url: String,
    pub(crate) bearer_token: String,
    pub(crate) tls_fingerprint: Option<String>,
    pub(crate) ws_binding_token: Option<String>,
}

fn failure(code: &'static str, message: &str) -> RemoteFailure {
    RemoteError {
        code,
        message: message.to_owned(),
    }
    .into()
}

fn runtime() -> Result<tokio::runtime::Runtime, RemoteFailure> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| failure("runtime_init_failed", "failed to initialize async runtime"))
}

pub(crate) fn execute_command_with_session(
    config: &RemoteConfig,
    explicit_session_id: Option<SessionId>,
    build_command: impl FnOnce(SessionId) -> CoreCommand,
) -> Result<CoreEvent, RemoteFailure> {
    let endpoint = Endpoint::new(&config.server_url, config.tls_fingerprint.as_deref())?;
    runtime()?.block_on(async {
        let client = endpoint
            .connect(config.bearer_token.clone(), config.ws_binding_token.clone())
            .await?;
        let command =
            build_command(explicit_session_id.unwrap_or_else(|| client.session_id().clone()));
        let result = client.execute(&command).await;
        client.disconnect().await;
        result
    })
}

fn read_line(reader: &mut impl BufRead, limit: usize) -> Result<Option<String>, RemoteFailure> {
    let mut line = String::new();
    let len = reader
        .take(limit as u64 + 1)
        .read_line(&mut line)
        .map_err(|_| failure("stdin_error", "cannot read UTF-8 input"))?;
    if len > limit {
        return Err(failure(
            "input_too_large",
            "input line exceeds the size limit",
        ));
    }
    Ok((len > 0).then_some(line))
}

fn commands() -> Result<mpsc::Receiver<Result<String, RemoteFailure>>, RemoteFailure> {
    let (tx, rx) = mpsc::channel(1);
    std::thread::Builder::new()
        .spawn(move || {
            let mut reader = io::stdin().lock();
            loop {
                let line = read_line(&mut reader, MAX_COMMANDS_BODY_BYTES + 2);
                let stop = line.is_err();
                let Some(item) = line.transpose() else {
                    break;
                };
                if tx.blocking_send(item).is_err() || stop {
                    break;
                }
            }
        })
        .map_err(|_| failure("stdin_error", "cannot start input reader"))?;
    Ok(rx)
}

fn parse_command(line: &str, session: &SessionId) -> Result<CoreCommand, RemoteFailure> {
    let invalid = || {
        failure(
            "invalid_command",
            "expected a JSON command on each input line",
        )
    };
    let mut value: serde_json::Value = serde_json::from_str(line).map_err(|_| invalid())?;
    let object = value.as_object_mut().ok_or_else(invalid)?;
    object
        .entry("sessionId")
        .or_insert_with(|| session.as_str().into());
    serde_json::from_value(value).map_err(|_| invalid())
}

#[derive(serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Notification {
    SessionUpdate { update: SessionUpdate },
}

fn write_line(value: &impl serde::Serialize, json_mode: bool) -> Result<(), RemoteFailure> {
    let output = if json_mode {
        serde_json::to_string(&ApiEnvelope::new(value))
    } else {
        serde_json::to_string(value)
    }
    .map_err(|_| failure("serialization_error", "cannot serialize server event"))?;
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{output}")
        .and_then(|()| stdout.flush())
        .map_err(|_| failure("stdout_error", "cannot write server event"))
}

async fn run_commands(client: &Client, json_mode: bool, events: bool) -> Result<(), RemoteFailure> {
    let mut updates = events.then(|| client.subscribe()).transpose()?;
    let mut input = commands()?;
    loop {
        let line = tokio::select! {
            item = input.recv() => item,
            event = async {
                match &mut updates {
                    Some(stream) => stream.recv().await,
                    None => Err(client.closed().await),
                }
            } => {
                write_line(&Notification::SessionUpdate { update: event? }, json_mode)?;
                continue;
            }
        };
        let Some(line) = line else {
            return Ok(());
        };
        let command = parse_command(&line?, client.session_id())?;
        let event = client.execute(&command).await?;
        write_line(&event, json_mode)?;
    }
}

pub(crate) fn run_session(
    url: &str,
    fingerprint: Option<&str>,
    json_mode: bool,
    events: bool,
) -> Result<(), RemoteFailure> {
    let endpoint = Endpoint::new(url, fingerprint)?;
    let code = read_line(&mut io::stdin().lock(), 64)?.ok_or_else(|| {
        failure(
            "missing_pairing_code",
            "expected a pairing code on the first line",
        )
    })?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .map_err(|_| failure("runtime_init_failed", "failed to initialize async runtime"))?;
    runtime.block_on(async {
        let client = endpoint
            .pair_with_code(code.trim().to_owned(), Some("ZeEx CLI".into()))
            .await?;
        let result = run_commands(&client, json_mode, events).await;
        client.disconnect().await;
        result
    })
}
