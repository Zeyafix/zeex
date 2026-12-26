use std::io;
use std::path::Path;
use std::time::Duration;

use tokio::sync::mpsc;
use zeex_client::{
    Client, DiscoveredPhoneEndpoint, DownloadProgress, Endpoint, RemoteFailure, SessionUpdate,
    discover_lan_phones,
};
use zeex_core::{CoreCommand, CoreEvent, SessionId, StorageRoot};
use zeex_protocol::MAX_COMMANDS_BODY_BYTES;

use crate::session::{Command, Download, Transfer, failure, parse_command, read_line, write_line};

#[derive(Clone, Copy)]
pub(crate) enum SessionTarget<'a> {
    Url(&'a str),
    Discover(Duration),
}

pub(crate) struct SessionConnectConfig<'a> {
    pub(crate) target: SessionTarget<'a>,
    pub(crate) fingerprint: Option<&'a str>,
    pub(crate) qr: bool,
    pub(crate) json_mode: bool,
    pub(crate) events: bool,
    pub(crate) download_root: Option<&'a Path>,
    pub(crate) upload_root: Option<&'a Path>,
}

pub(crate) struct RemoteConfig {
    pub(crate) server_url: String,
    pub(crate) tls_fingerprint: Option<String>,
    pub(crate) credentials: Credentials,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Credentials {
    pub(crate) bearer_token: String,
    pub(crate) ws_binding_token: Option<String>,
}

pub(crate) fn read_credentials() -> Result<Credentials, RemoteFailure> {
    let line = read_line(&mut io::stdin().lock(), 8192)?;
    line.and_then(|v| serde_json::from_str(&v).ok())
        .ok_or_else(|| failure("invalid_credentials", "expected one JSON credentials line"))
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
            .connect(
                config.credentials.bearer_token.clone(),
                config.credentials.ws_binding_token.clone(),
            )
            .await?;
        let command =
            build_command(explicit_session_id.unwrap_or_else(|| client.session_id().clone()));
        let result = client.execute(&command).await;
        client.disconnect().await;
        result
    })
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

#[derive(serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Notification {
    Disconnected,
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
) -> Result<Option<Notification>, RemoteFailure> {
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
        let Some(line) = line else { return Ok(None) };
        let mut next = 0;
        let notification = match parse_command(&line?, client.session_id())? {
            Command::Disconnect => return Ok(Some(Notification::Disconnected)),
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

pub(crate) fn discover_phones(
    timeout: Duration,
) -> Result<Vec<DiscoveredPhoneEndpoint>, RemoteFailure> {
    Ok(runtime()?.block_on(discover_lan_phones(timeout))?)
}

async fn resolve_session_url(target: SessionTarget<'_>) -> Result<String, RemoteFailure> {
    match target {
        SessionTarget::Url(url) => {
            let _ = Endpoint::validate_url(url)?;
            Ok(url.to_owned())
        }
        SessionTarget::Discover(timeout) => {
            let phones = discover_lan_phones(timeout).await?;
            match phones.as_slice() {
                [] => Err(failure(
                    "no_discovered_phones",
                    "no ZeEx phones found on the local network; turn on PC access or pass --server-url",
                )),
                [only] => Ok(only.url.clone()),
                many => {
                    let choices = many
                        .iter()
                        .map(|phone| format!("{} ({})", phone.device_name, phone.url))
                        .collect::<Vec<_>>()
                        .join(", ");
                    Err(failure(
                        "multiple_discovered_phones",
                        &format!(
                            "discovered {} phones ({choices}); select one with --server-url",
                            many.len()
                        ),
                    ))
                }
            }
        }
    }
}

pub(crate) fn run_session(config: &SessionConnectConfig<'_>) -> Result<(), RemoteFailure> {
    let upload = config
        .upload_root
        .map(StorageRoot::new)
        .transpose()
        .map_err(RemoteFailure::Core)?;
    let root = config
        .download_root
        .map(StorageRoot::new)
        .transpose()
        .map_err(RemoteFailure::Core)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .map_err(|_| failure("runtime_init_failed", "failed to initialize async runtime"))?;
    runtime.block_on(async {
        let target_url = resolve_session_url(config.target).await?;
        let client =
            crate::pairing::pair(&target_url, config.fingerprint, config.qr, config.json_mode)
                .await?;
        let result = run_commands(
            &client,
            config.json_mode,
            config.events,
            root.as_ref(),
            upload.as_ref(),
        )
        .await;
        client.disconnect().await;
        if let Some(notification) = result? {
            write_line(&notification, config.json_mode)?;
        }
        Ok(())
    })
}
