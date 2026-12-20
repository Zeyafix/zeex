use std::io::{self, BufRead, Read, Write};

use tokio::sync::mpsc;
use zeex_client::{Client, DownloadProgress, Endpoint, RemoteError, RemoteFailure, SessionUpdate};
use zeex_core::{CoreCommand, CoreEvent, SessionId, StorageRoot};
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

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Download {
    DownloadFile {
        path: String,
        destination: String,
        offset: Option<u64>,
    },
    DownloadFolder {
        path: String,
        destination: String,
    },
}

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Transfer {
    CancelDownload,
    #[serde(rename_all = "camelCase")]
    UploadFile {
        path: String,
        destination: String,
        on_conflict: Option<zeex_core::ConflictPolicy>,
    },
    #[serde(rename_all = "camelCase")]
    UploadFolder {
        path: String,
        destination: String,
        on_conflict: Option<zeex_core::ConflictPolicy>,
    },
    #[serde(rename_all = "camelCase")]
    UploadEntries {
        sources: Vec<String>,
        destination_dir: String,
        conflict_resolution: Option<zeex_core::ConflictResolution>,
    },
    CancelUpload,
}

enum Command {
    Core(CoreCommand),
    Download(Download),
    Transfer(Transfer),
}

fn parse_command(line: &str, session: &SessionId) -> Result<Command, RemoteFailure> {
    let invalid = || {
        failure(
            "invalid_command",
            "expected a JSON command on each input line",
        )
    };
    let mut value: serde_json::Value = serde_json::from_str(line).map_err(|_| invalid())?;
    let object = value.as_object_mut().ok_or_else(invalid)?;
    let kind = object.get("type").and_then(serde_json::Value::as_str);
    if matches!(kind, Some("download_file" | "download_folder")) {
        return serde_json::from_value(value)
            .map(Command::Download)
            .map_err(|_| invalid());
    }
    if matches!(
        kind,
        Some(
            "cancel_download"
                | "upload_file"
                | "upload_folder"
                | "upload_entries"
                | "cancel_upload"
        )
    ) {
        return serde_json::from_value(value)
            .map(Command::Transfer)
            .map_err(|_| invalid());
    }
    object
        .entry("sessionId")
        .or_insert_with(|| session.as_str().into());
    serde_json::from_value(value)
        .map(Command::Core)
        .map_err(|_| invalid())
}

#[derive(serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Notification {
    SessionUpdate {
        update: SessionUpdate,
    },
    DownloadProgress {
        progress: DownloadProgress,
    },
    FileDownloaded {
        progress: DownloadProgress,
    },
    FolderDownloaded {
        progress: DownloadProgress,
    },
    DownloadCancelled,
    UploadProgress {
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        progress: zeex_client::UploadProgress,
    },
    UploadFinished {
        outcome: zeex_core::UploadOutcome,
    },
    UploadsFinished {
        outcome: zeex_client::BatchUploadOutcome,
    },
    UploadCancelled,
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

struct SessionInput {
    lines: mpsc::Receiver<Result<String, RemoteFailure>>,
    pending: Option<Result<String, RemoteFailure>>,
}

impl SessionInput {
    async fn next(&mut self) -> Option<Result<String, RemoteFailure>> {
        if let Some(line) = self.pending.take() {
            return Some(line);
        }
        self.lines.recv().await
    }

    async fn transfer<T>(
        &mut self,
        future: impl Future<Output = Result<T, RemoteFailure>>,
        cancel: impl FnOnce(Transfer) -> bool,
    ) -> Result<Option<T>, RemoteFailure> {
        tokio::pin!(future);
        tokio::select! {
            biased;
            item = self.lines.recv() => {
                if let Some(Ok(line)) = &item && let Ok(command) = serde_json::from_str(line) && cancel(command) {
                    return Ok(None);
                }
                self.pending = item;
                future.await.map(Some)
            }
            result = &mut future => result.map(Some),
        }
    }
}

impl Download {
    async fn run(
        self,
        client: &Client,
        root: &StorageRoot,
        report: impl FnMut(DownloadProgress) -> Result<(), RemoteFailure>,
    ) -> Result<Notification, RemoteFailure> {
        match self {
            Self::DownloadFile {
                path,
                destination,
                offset,
            } => {
                let progress = client
                    .download_file(&path, root, &destination, offset, report)
                    .await?;
                Ok(Notification::FileDownloaded { progress })
            }
            Self::DownloadFolder { path, destination } => {
                let progress = client
                    .download_folder(&path, root, &destination, report)
                    .await?;
                Ok(Notification::FolderDownloaded { progress })
            }
        }
    }
}

async fn run_single_upload<F>(
    input: &mut SessionInput,
    json_mode: bool,
    events: bool,
    run: impl FnOnce(Box<dyn FnMut(zeex_client::UploadProgress) -> Result<(), RemoteFailure>>) -> F,
) -> Result<Notification, RemoteFailure>
where
    F: Future<Output = Result<zeex_core::UploadOutcome, RemoteFailure>>,
{
    let finished = std::rc::Rc::new(std::cell::Cell::new(false));
    let done = std::rc::Rc::clone(&finished);
    let mut next = 0_u64;
    let upload = run(Box::new(move |progress| {
        done.set(progress.sent_bytes == progress.total_bytes);
        if events && progress.sent_bytes >= next {
            write_line(
                &Notification::UploadProgress {
                    source: None,
                    progress,
                },
                json_mode,
            )?;
            next = progress.sent_bytes.saturating_add(1024 * 1024);
        }
        Ok(())
    }));
    match input
        .transfer(upload, |cmd| {
            matches!(cmd, Transfer::CancelUpload) && !finished.get()
        })
        .await?
    {
        Some(outcome) => Ok(Notification::UploadFinished { outcome }),
        None => Ok(Notification::UploadCancelled),
    }
}

async fn run_upload(
    client: &Client,
    input: &mut SessionInput,
    root: &StorageRoot,
    transfer: Transfer,
    json_mode: bool,
    events: bool,
) -> Result<Notification, RemoteFailure> {
    match transfer {
        Transfer::UploadFile {
            path,
            destination,
            on_conflict,
        } => {
            run_single_upload(input, json_mode, events, |report| {
                client.upload_file(root, &path, &destination, on_conflict, report)
            })
            .await
        }
        Transfer::UploadFolder {
            path,
            destination,
            on_conflict,
        } => {
            run_single_upload(input, json_mode, events, |report| {
                client.upload_folder(root, &path, &destination, on_conflict, report)
            })
            .await
        }
        Transfer::UploadEntries {
            sources,
            destination_dir,
            conflict_resolution,
        } => {
            let finished = std::cell::Cell::new(false);
            let total = sources.len();
            let mut started = 0_usize;
            let mut next = 0_u64;
            let upload = client.upload_entries(
                root,
                &sources,
                &destination_dir,
                conflict_resolution,
                |source, progress| {
                    if progress.sent_bytes == 0 {
                        started += 1;
                        next = 0;
                    }
                    finished.set(started >= total && progress.sent_bytes == progress.total_bytes);
                    if events && progress.sent_bytes >= next {
                        write_line(
                            &Notification::UploadProgress {
                                source: Some(source.to_owned()),
                                progress,
                            },
                            json_mode,
                        )?;
                        next = progress.sent_bytes.saturating_add(1024 * 1024);
                    }
                    Ok(())
                },
            );
            match input
                .transfer(upload, |cmd| {
                    matches!(cmd, Transfer::CancelUpload) && !finished.get()
                })
                .await?
            {
                Some(outcome) => Ok(Notification::UploadsFinished { outcome }),
                None => Ok(Notification::UploadCancelled),
            }
        }
        Transfer::CancelDownload | Transfer::CancelUpload => {
            Err(failure("no_active_upload", "no upload to cancel"))
        }
    }
}

async fn run_commands(
    client: &Client,
    json_mode: bool,
    events: bool,
    download_root: Option<&StorageRoot>,
    upload_root: Option<&StorageRoot>,
) -> Result<(), RemoteFailure> {
    let mut updates = events.then(|| client.subscribe()).transpose()?;
    let mut input = SessionInput {
        lines: commands()?,
        pending: None,
    };
    loop {
        let line = tokio::select! {
            item = input.next() => item,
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
        let Some(line) = line else { return Ok(()) };
        let mut next = 0;
        let notification = match parse_command(&line?, client.session_id())? {
            Command::Core(command) => {
                let event = client.execute(&command).await?;
                write_line(&event, json_mode)?;
                continue;
            }
            Command::Transfer(Transfer::CancelDownload) => {
                return Err(failure("no_active_download", "no download to cancel"));
            }
            Command::Transfer(Transfer::CancelUpload) => {
                return Err(failure("no_active_upload", "no upload to cancel"));
            }
            Command::Transfer(transfer) => {
                let root = upload_root.ok_or_else(|| {
                    failure("missing_upload_root", "uploads require --upload-root")
                })?;
                run_upload(client, &mut input, root, transfer, json_mode, events).await?
            }
            Command::Download(command) => {
                let root = download_root.ok_or_else(|| {
                    failure("missing_download_root", "downloads require --download-root")
                })?;
                let report = |progress: DownloadProgress| {
                    if events && progress.received_bytes >= next {
                        write_line(&Notification::DownloadProgress { progress }, json_mode)?;
                        next = progress.received_bytes.saturating_add(1024 * 1024);
                    }
                    Ok(())
                };
                let download = command.run(client, root, report);
                input
                    .transfer(download, |cmd| matches!(cmd, Transfer::CancelDownload))
                    .await?
                    .unwrap_or(Notification::DownloadCancelled)
            }
        };
        write_line(&notification, json_mode)?;
    }
}

pub(crate) fn run_session(
    url: &str,
    fingerprint: Option<&str>,
    json_mode: bool,
    events: bool,
    download_root: Option<&std::path::Path>,
    upload_root: Option<&std::path::Path>,
) -> Result<(), RemoteFailure> {
    let endpoint = Endpoint::new(url, fingerprint)?;
    let upload = upload_root
        .map(StorageRoot::new)
        .transpose()
        .map_err(RemoteFailure::Core)?;
    let root = download_root
        .map(StorageRoot::new)
        .transpose()
        .map_err(RemoteFailure::Core)?;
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
        let result = run_commands(&client, json_mode, events, root.as_ref(), upload.as_ref()).await;
        client.disconnect().await;
        result
    })
}
