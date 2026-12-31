#![forbid(unsafe_code)]

mod clipboard;
mod entries;
mod image;
mod pairing;
mod remote;
mod session;
mod storage;
mod text;
mod thumbnail_cache;
mod update;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};
use serde_json::Value;
use zeex_client::RemoteFailure;
use zeex_core::contract_export::render_json_schema_files;
use zeex_core::{
    ClipboardMode, ConflictPolicy, ConflictResolution, ContractVersion, CoreCommand, CoreEvent,
    CoreRuntime, MountedVolumeSpec, PcAccessTransportSettings, PreviewRequest, RotationDirection,
    SessionAction, SessionId, VolumeId, ZeexError,
};
use zeex_protocol::{ApiEnvelope, ApiErrorResponse, health_snapshot};

use crate::remote::{
    RemoteConfig, SessionConnectConfig, SessionTarget, execute_command_with_session,
};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliConflictPolicy {
    Overwrite,
    Skip,
    Rename,
}

impl From<CliConflictPolicy> for ConflictPolicy {
    fn from(value: CliConflictPolicy) -> Self {
        match value {
            CliConflictPolicy::Overwrite => Self::Overwrite,
            CliConflictPolicy::Skip => Self::Skip,
            CliConflictPolicy::Rename => Self::Rename,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliClipboardMode {
    Copy,
    Cut,
}

impl From<CliClipboardMode> for ClipboardMode {
    fn from(value: CliClipboardMode) -> Self {
        match value {
            CliClipboardMode::Copy => Self::Copy,
            CliClipboardMode::Cut => Self::Cut,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliRotationDirection {
    #[value(alias = "left90")]
    Left,
    #[value(alias = "right90")]
    Right,
}

impl From<CliRotationDirection> for RotationDirection {
    fn from(value: CliRotationDirection) -> Self {
        match value {
            CliRotationDirection::Left => Self::Left90,
            CliRotationDirection::Right => Self::Right90,
        }
    }
}

#[derive(Args)]
#[command(group(
    ArgGroup::new("execution_target")
        .required(true)
        .args(["root", "server_url"])
))]
pub(crate) struct CommandTargetArgs {
    #[arg(long, alias = "local")]
    root: Option<PathBuf>,
    #[arg(
        long = "volume",
        requires = "root",
        value_name = "ID[:LABEL]=PATH",
        help = "Additional local mounted storage volume."
    )]
    volumes: Vec<String>,
    #[command(flatten)]
    remote: RemoteArgs,
}

#[derive(Args)]
#[command(group(ArgGroup::new("credentials").args(["token", "token_stdin"])))]
struct RemoteArgs {
    #[arg(long, requires = "credentials")]
    server_url: Option<String>,
    #[arg(
        long,
        requires = "server_url",
        help = "Legacy bearer token argument. Prefer --token-stdin to keep credentials out of process listings."
    )]
    token: Option<String>,
    #[arg(
        long,
        requires = "server_url",
        conflicts_with = "ws_binding_token",
        help = "Read one JSON line with bearerToken and optional wsBindingToken from stdin."
    )]
    token_stdin: bool,
    #[arg(long, requires = "server_url")]
    tls_fingerprint: Option<String>,
    #[arg(long, requires = "server_url")]
    ws_binding_token: Option<String>,
}

pub(crate) enum ExecutionTarget {
    Local { root: PathBuf, volumes: Vec<String> },
    Remote(RemoteConfig),
}

impl RemoteArgs {
    fn config(self, json: bool) -> Result<Option<RemoteConfig>, String> {
        let Some(server_url) = self.server_url else {
            return Ok(None);
        };
        let credentials = if self.token_stdin {
            remote::read_credentials().map_err(|err| format_remote_failure(&err, json))?
        } else {
            remote::Credentials {
                bearer_token: self
                    .token
                    .ok_or_else(|| format_cli_error("invalid_arguments", "missing token", json))?,
                ws_binding_token: self.ws_binding_token,
            }
        };
        Ok(Some(RemoteConfig {
            server_url,
            credentials,
            tls_fingerprint: self.tls_fingerprint,
        }))
    }
}

impl CommandTargetArgs {
    pub(crate) fn into_target(self, json: bool) -> Result<ExecutionTarget, String> {
        if let Some(root) = self.root {
            return Ok(ExecutionTarget::Local {
                root,
                volumes: self.volumes,
            });
        }
        self.remote
            .config(json)?
            .map(ExecutionTarget::Remote)
            .ok_or_else(|| format_cli_error("invalid_arguments", "missing target", json))
    }
}

#[derive(Args)]
#[command(group(ArgGroup::new("session_target").required(true).args(["root", "server_url", "discover"])))]
struct SessionArgs {
    #[arg(long)]
    server_url: Option<String>,
    #[arg(
        long,
        help = "Discover a phone on the local network automatically before pairing."
    )]
    discover: bool,
    #[arg(long, requires = "discover", default_value_t = 1500)]
    discovery_timeout_ms: u64,
    #[arg(
        long,
        alias = "local",
        help = "Keep one offline runtime open. Other local commands on this root return local_runtime_busy until EOF."
    )]
    root: Option<PathBuf>,
    #[arg(
        long = "volume",
        requires = "root",
        value_name = "ID[:LABEL]=PATH",
        help = "Additional local mounted storage volume."
    )]
    volumes: Vec<String>,
    #[arg(
        long,
        requires = "root",
        help = "Local session identity (default cli-session)."
    )]
    session_id: Option<String>,
    #[arg(
        long,
        conflicts_with = "root",
        help = "Display a certificate-bound QR code (or emit qrPayload in --json mode) and wait for phone approval."
    )]
    qr: bool,
    #[arg(
        long,
        conflicts_with = "root",
        help = "Optional expected TLS SHA-256 certificate fingerprint to verify during pairing."
    )]
    tls_fingerprint: Option<String>,
    #[arg(
        long,
        conflicts_with = "root",
        help = "Include session_update lines. On resync_required, refresh the session snapshot and directory listings."
    )]
    events: bool,
    #[arg(
        long,
        conflicts_with = "root",
        help = "Allow download_file (optional byte offset) and download_folder (Stored ZIP) with path and destination relative to this existing folder. Send cancel_download to stop the current download. --events includes progress."
    )]
    download_root: Option<PathBuf>,
    #[arg(
        long,
        conflicts_with = "root",
        help = "Allow upload_file, upload_folder, and upload_entries commands with paths relative to this existing folder, destination or destinationDir on the phone, and optional conflict policy (overwrite, skip, rename, applyToAll). Send cancel_upload before the final block to cancel. --events includes progress."
    )]
    upload_root: Option<PathBuf>,
}

#[derive(Args)]
struct DispatchArgs {
    #[command(flatten)]
    target: CommandTargetArgs,
    #[arg(long)]
    command_json: String,
}

#[derive(Args)]
struct ListVolumesArgs {
    #[command(flatten)]
    target: CommandTargetArgs,
    #[arg(long)]
    session_id: Option<String>,
}

#[derive(Args)]
struct SwitchVolumeArgs {
    #[command(flatten)]
    target: CommandTargetArgs,
    #[arg(long)]
    session_id: Option<String>,
    #[arg(long)]
    volume_id: String,
}

#[derive(Args)]
struct ImageInspectArgs {
    #[command(flatten)]
    target: CommandTargetArgs,
    #[arg(long)]
    session_id: Option<String>,
    #[arg(long)]
    path: String,
}

#[derive(Args)]
struct ImagePreviewArgs {
    #[command(flatten)]
    target: CommandTargetArgs,
    #[arg(long)]
    session_id: Option<String>,
    #[arg(long)]
    path: String,
    #[arg(long, default_value_t = 1024)]
    max_width: u32,
    #[arg(long, default_value_t = 1024)]
    max_height: u32,
}

#[derive(Args)]
struct ImageAnimationArgs {
    #[command(flatten)]
    target: CommandTargetArgs,
    #[arg(long)]
    session_id: Option<String>,
    #[arg(long)]
    path: String,
    #[arg(long, default_value_t = 800)]
    max_width: u32,
    #[arg(long, default_value_t = 800)]
    max_height: u32,
    #[arg(long, default_value_t = false)]
    reduced_motion: bool,
}

#[derive(Args)]
struct ImageRotateArgs {
    #[command(flatten)]
    target: CommandTargetArgs,
    #[arg(long)]
    session_id: Option<String>,
    #[arg(long)]
    path: String,
    #[arg(long, value_enum)]
    direction: CliRotationDirection,
}

#[derive(Parser)]
#[command(name = "zeex-cli", version)]
struct Cli {
    #[arg(
        long,
        global = true,
        help = "Write versioned JSON to stdout, errors to stderr. Exit codes are 0 for success, 1 for command failure and 2 for invalid arguments."
    )]
    json: bool,

    #[command(subcommand)]
    command: CliCommand,
}

#[derive(Subcommand)]
enum CliCommand {
    Version,
    UpdateCheck(Box<update::UpdateCheckArgs>),
    ContractVersion,
    Schema {
        #[arg(long)]
        name: Option<String>,
    },
    TransportDefaults,
    Health,
    #[command(about = "Discover phones running ZeEx PC access on the local network.")]
    Discover {
        #[arg(long, default_value_t = 1500)]
        timeout_ms: u64,
    },
    #[command(
        about = "Run JSON commands, one per line. Remote sessions pair via phone confirmation (6-digit visual code by default, or --qr). EOF ends either session. Send {\"type\":\"disconnect\"} to end your remote session without closing stdin."
    )]
    Session(Box<SessionArgs>),
    Dispatch(Box<DispatchArgs>),
    ListVolumes(Box<ListVolumesArgs>),
    SwitchVolume(Box<SwitchVolumeArgs>),
    InspectEntries(Box<entries::InspectEntriesArgs>),
    EntryThumbnail(Box<entries::EntryThumbnailArgs>),
    Copy(Box<storage::TransferEntriesArgs>),
    Move(Box<storage::TransferEntriesArgs>),
    Trash(Box<storage::TrashArgs>),
    ListTrash(Box<storage::TrashSessionArgs>),
    RestoreTrash(Box<storage::RestoreTrashArgs>),
    DeleteTrashPermanent(Box<storage::DeleteTrashPermanentArgs>),
    EmptyTrash(Box<storage::TrashSessionArgs>),
    SetClipboard(Box<clipboard::SetClipboardArgs>),
    GetClipboard(Box<clipboard::GetClipboardArgs>),
    RemoveClipboardEntry(Box<clipboard::RemoveClipboardEntryArgs>),
    ClearClipboard(Box<clipboard::ClearClipboardArgs>),
    Paste(Box<clipboard::PasteArgs>),
    StartTransfer(Box<clipboard::StartTransferArgs>),
    TransferProgress(Box<clipboard::TransferControlArgs>),
    CancelTransfer(Box<clipboard::TransferControlArgs>),
    ResolveConflict(Box<clipboard::ResolveConflictArgs>),
    CancelConflict(Box<clipboard::CancelConflictArgs>),
    ImageInspect(Box<ImageInspectArgs>),
    ImagePreview(Box<ImagePreviewArgs>),
    ImageAnimation(Box<ImageAnimationArgs>),
    ImageRotate(Box<ImageRotateArgs>),
    ImageSiblings(Box<image::ImageSiblingsArgs>),
    ImageStep(Box<image::ImageStepArgs>),
    TextOpen(Box<text::TextOpenArgs>),
    TextGet(Box<text::TextGetArgs>),
    TextWindow(Box<text::TextWindowArgs>),
    TextEdit(Box<text::TextEditArgs>),
    TextUndo(Box<text::TextDocumentArgs>),
    TextRedo(Box<text::TextDocumentArgs>),
    TextSave(Box<text::TextSaveArgs>),
    TextClose(Box<text::TextDocumentArgs>),
    TextSearch(Box<text::TextSearchArgs>),
    OpenImageView(Box<text::OpenImageViewArgs>),
    ReturnToFolder(Box<text::ReturnToFolderArgs>),
    ThumbnailCache(Box<thumbnail_cache::ThumbnailCacheArgs>),
}

fn print_json<T: serde::Serialize>(value: &T) -> Result<(), String> {
    let encoded = serde_json::to_string_pretty(value).map_err(|error| error.to_string())?;
    println!("{encoded}");
    Ok(())
}

pub(crate) fn format_zeex_error(error: &ZeexError, json_mode: bool) -> String {
    if json_mode {
        serde_json::to_string_pretty(&ApiEnvelope::new(error)).unwrap_or_else(|_| error.to_string())
    } else {
        error.to_string()
    }
}

pub(crate) fn emit_core_result(
    result: Result<CoreEvent, ZeexError>,
    json_mode: bool,
) -> Result<(), String> {
    match result {
        Ok(event) => {
            if json_mode {
                print_json(&ApiEnvelope::new(event))?;
            } else {
                print_json(&event)?;
            }
            Ok(())
        }
        Err(error) => Err(format_zeex_error(&error, json_mode)),
    }
}

fn parse_local_volumes(
    root: &Path,
    extra: &[String],
    json: bool,
) -> Result<Vec<MountedVolumeSpec>, String> {
    let mut specs = Vec::with_capacity(1 + extra.len());
    specs.push(MountedVolumeSpec::primary(root));
    for raw in extra {
        let Some((head, path)) = raw.split_once('=') else {
            return Err(format_cli_error(
                "invalid_arguments",
                "expected --volume in ID=PATH or ID:LABEL=PATH format",
                json,
            ));
        };
        let (raw_id, label) = match head.split_once(':') {
            Some((id, lbl)) => (id, lbl.to_owned()),
            None => (head, head.to_owned()),
        };
        let volume_id = VolumeId::new(raw_id).map_err(|e| format_zeex_error(&e, json))?;
        specs.push(MountedVolumeSpec {
            volume_id,
            label,
            root_path: PathBuf::from(path),
            is_primary: false,
            removable: true,
            capacity: None,
        });
    }
    Ok(specs)
}

pub(crate) fn execute_local_command(
    root: &Path,
    command: CoreCommand,
    json_mode: bool,
) -> Result<(), String> {
    execute_local_command_with_volumes(root, &[], command, json_mode)
}

fn execute_local_command_with_volumes(
    root: &Path,
    extra_volumes: &[String],
    command: CoreCommand,
    json_mode: bool,
) -> Result<(), String> {
    let mut runtime = open_local_with_volumes(root, extra_volumes, json_mode)?;
    let result = execute_persisted(&mut runtime, command);
    emit_core_result(result, json_mode)
}

pub(crate) fn open_local_with_volumes(
    root: &Path,
    extra_volumes: &[String],
    json: bool,
) -> Result<CoreRuntime, String> {
    let opened = if extra_volumes.is_empty() {
        CoreRuntime::try_open_exclusive(root)
    } else {
        let specs = parse_local_volumes(root, extra_volumes, json)?;
        CoreRuntime::try_open_volumes_exclusive(specs)
    };
    let mut runtime = opened
        .map_err(|e| format_zeex_error(&e, json))?
        .ok_or_else(|| {
            format_cli_error(
                "local_runtime_busy",
                "another local session is using this root",
                json,
            )
        })?;
    let _ = runtime.enable_internal_thumbnail_disk_cache();
    Ok(runtime)
}

pub(crate) fn execute_persisted(
    runtime: &mut CoreRuntime,
    command: CoreCommand,
) -> Result<CoreEvent, ZeexError> {
    let event = runtime.execute(command)?;
    if !matches!(
        event,
        CoreEvent::DirectoryRangeListed { .. }
            | CoreEvent::DirectoryEntriesInspected { .. }
            | CoreEvent::EntryThumbnailLoaded { .. }
            | CoreEvent::ThumbnailDiskCacheStatusReported { .. }
            | CoreEvent::ThumbnailDiskCacheCleared { .. }
            | CoreEvent::TextSearched { .. }
            | CoreEvent::TransferProgressReported { .. }
            | CoreEvent::TransferCancelRequested { .. }
    ) {
        runtime.save_persisted_state()?;
    }
    Ok(event)
}

fn run_local_session(
    root: &Path,
    extra_volumes: &[String],
    id: Option<&str>,
    json: bool,
) -> Result<(), String> {
    let session = parse_session_id(id.unwrap_or("cli-session"), json)?;
    let runtime = std::sync::Arc::new(std::sync::Mutex::new(open_local_with_volumes(
        root,
        extra_volumes,
        json,
    )?));
    let active_transfers = runtime
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .active_transfers();
    let mut input = std::io::stdin().lock();
    let format = |e| format_remote_failure(&e, json);
    let mut active_worker: Option<std::thread::JoinHandle<()>> = None;
    while let Some(line) =
        session::read_line(&mut input, zeex_protocol::MAX_COMMANDS_BODY_BYTES + 2)
            .map_err(format)?
    {
        let command = session::local_command(&line, &session).map_err(format)?;
        let event = match command {
            CoreCommand::GetTransferProgress {
                session_id,
                transfer_id,
            } => {
                let (progress, result) = active_transfers
                    .query(&session_id, transfer_id.as_deref())
                    .map_err(|e| format_zeex_error(&e, json))?;
                CoreEvent::TransferProgressReported {
                    session_id,
                    progress,
                    result: result.map(Box::new),
                }
            }
            CoreCommand::CancelTransfer {
                session_id,
                transfer_id,
            } => {
                let (resolved_id, cancelled) = active_transfers
                    .request_cancel(&session_id, transfer_id.as_deref())
                    .map_err(|e| format_zeex_error(&e, json))?;
                CoreEvent::TransferCancelRequested {
                    session_id,
                    transfer_id: resolved_id,
                    cancelled,
                }
            }
            CoreCommand::StartTransfer {
                session_id,
                source,
                destination_dir,
                conflict_resolution,
            } => {
                let job = {
                    let mut guard = runtime
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard
                        .begin_transfer_job(
                            session_id.clone(),
                            source,
                            &destination_dir,
                            conflict_resolution,
                        )
                        .map_err(|e| format_zeex_error(&e, json))?
                };
                let progress = job.initial_progress();
                let runtime_bg = std::sync::Arc::clone(&runtime);
                if let Some(prev) = active_worker.take() {
                    let _ = prev.join();
                }
                active_worker = Some(std::thread::spawn(move || {
                    let outcome = job.run();
                    let mut guard = runtime_bg
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if guard.finish_transfer_job(outcome).is_ok() {
                        let _ = guard.save_persisted_state();
                    }
                }));
                CoreEvent::TransferStarted {
                    session_id,
                    progress,
                }
            }
            other => {
                let mut guard = runtime
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                execute_persisted(&mut guard, other).map_err(|e| format_zeex_error(&e, json))?
            }
        };
        session::write_line(&event, json).map_err(format)?;
    }
    if let Some(worker) = active_worker {
        active_transfers.cancel_session_transfers(&session);
        let _ = worker.join();
    }
    Ok(())
}

pub(crate) fn format_cli_error(code: &str, message: &str, json_mode: bool) -> String {
    if !json_mode {
        return message.to_owned();
    }
    let error = ApiErrorResponse {
        code: code.to_owned(),
        message: message.to_owned(),
    };
    serde_json::to_string(&ApiEnvelope::new(error)).unwrap_or_else(|_| message.to_owned())
}

pub(crate) fn format_remote_failure(failure: &RemoteFailure, json_mode: bool) -> String {
    match failure {
        RemoteFailure::Core(error) => format_zeex_error(error, json_mode),
        RemoteFailure::Api { error, .. } if json_mode => {
            format_cli_error(&error.code, &error.message, true)
        }
        RemoteFailure::Transport(error) => format_cli_error(error.code, &error.message, json_mode),
        RemoteFailure::Api { .. } => failure.to_string(),
    }
}

pub(crate) fn execute_target_session_command(
    target: &ExecutionTarget,
    session_id: Option<&str>,
    build_command: impl FnOnce(SessionId) -> CoreCommand,
    json_mode: bool,
) -> Result<(), String> {
    let parsed_session = session_id
        .map(|raw| parse_session_id(raw, json_mode))
        .transpose()?;
    match target {
        ExecutionTarget::Local { root, volumes } => {
            let session = match parsed_session {
                Some(session) => session,
                None => parse_session_id("cli-session", json_mode)?,
            };
            execute_local_command_with_volumes(root, volumes, build_command(session), json_mode)
        }
        ExecutionTarget::Remote(config) => {
            match execute_command_with_session(config, parsed_session, build_command) {
                Ok(event) => emit_core_result(Ok(event), json_mode),
                Err(failure) => Err(format_remote_failure(&failure, json_mode)),
            }
        }
    }
}

pub(crate) fn build_conflict_resolution(
    on_conflict: Option<CliConflictPolicy>,
    apply_to_all: bool,
) -> Option<ConflictResolution> {
    on_conflict.map(|policy| ConflictResolution {
        policy: policy.into(),
        apply_to_all,
    })
}

fn run_schema(name: Option<String>, json_mode: bool) -> Result<(), String> {
    let mut files = render_json_schema_files().map_err(|error| error.to_string())?;
    for (name, schema) in
        zeex_protocol::render_protocol_schemas().map_err(|error| error.to_string())?
    {
        files.insert(name.to_owned(), schema);
    }
    if let Some(requested_name) = name {
        let Some(raw) = files.get(&requested_name) else {
            return Err(format_cli_error(
                "unknown_schema",
                &format!("unknown schema: {requested_name}"),
                json_mode,
            ));
        };
        if json_mode {
            let parsed: Value = serde_json::from_str(raw).map_err(|error| error.to_string())?;
            print_json(&ApiEnvelope::new(parsed))?;
        } else {
            print!("{raw}");
        }
    } else {
        let mut parsed_schemas = BTreeMap::new();
        for (schema_name, raw) in files {
            let parsed: Value = serde_json::from_str(&raw).map_err(|error| error.to_string())?;
            parsed_schemas.insert(schema_name, parsed);
        }
        if json_mode {
            print_json(&ApiEnvelope::new(parsed_schemas))?;
        } else {
            print_json(&parsed_schemas)?;
        }
    }
    Ok(())
}

pub(crate) fn parse_session_id(raw: &str, json_mode: bool) -> Result<SessionId, String> {
    SessionId::new(raw).map_err(|error| format_zeex_error(&error, json_mode))
}

fn run_discover(timeout_ms: u64, json_mode: bool) -> Result<(), String> {
    let phones = remote::discover_phones(Duration::from_millis(timeout_ms.max(50)))
        .map_err(|e| format_remote_failure(&e, json_mode))?;
    if json_mode {
        print_json(&ApiEnvelope::new(phones))?;
    } else if phones.is_empty() {
        println!("No phones discovered on the local network.");
    } else {
        for phone in phones {
            println!(
                "{}\t{:?}\t{}",
                phone.device_name, phone.transport_mode, phone.url
            );
        }
    }
    Ok(())
}

fn run_session(args: SessionArgs, json_mode: bool) -> Result<(), String> {
    if let Some(root) = args.root {
        return run_local_session(&root, &args.volumes, args.session_id.as_deref(), json_mode);
    }
    let target = if let Some(url) = args.server_url.as_deref() {
        SessionTarget::Url(url)
    } else if args.discover {
        SessionTarget::Discover(Duration::from_millis(args.discovery_timeout_ms.max(50)))
    } else {
        return Err(format_cli_error(
            "invalid_arguments",
            "missing server URL or --discover",
            json_mode,
        ));
    };
    remote::run_session(&SessionConnectConfig {
        target,
        fingerprint: args.tls_fingerprint.as_deref(),
        qr: args.qr,
        json_mode,
        events: args.events,
        download_root: args.download_root.as_deref(),
        upload_root: args.upload_root.as_deref(),
    })
    .map_err(|e| format_remote_failure(&e, json_mode))
}

fn run_dispatch(args: DispatchArgs, json_mode: bool) -> Result<(), String> {
    let command: CoreCommand = serde_json::from_str(&args.command_json).map_err(|error| {
        if json_mode {
            format_cli_error("invalid_command", "expected a JSON command", true)
        } else {
            error.to_string()
        }
    })?;
    match args.target.into_target(json_mode)? {
        ExecutionTarget::Local { root, volumes } => {
            execute_local_command_with_volumes(&root, &volumes, command, json_mode)
        }
        ExecutionTarget::Remote(remote_config) => {
            let event = execute_command_with_session(&remote_config, None, |_| command)
                .map_err(|e| format_remote_failure(&e, json_mode))?;
            emit_core_result(Ok(event), json_mode)
        }
    }
}

fn run_image_inspect(args: ImageInspectArgs, json_mode: bool) -> Result<(), String> {
    let execution_target = args.target.into_target(json_mode)?;
    execute_target_session_command(
        &execution_target,
        args.session_id.as_deref(),
        |session| CoreCommand::InspectImage {
            session_id: session,
            path: args.path,
        },
        json_mode,
    )
}

fn run_image_preview(args: ImagePreviewArgs, json_mode: bool) -> Result<(), String> {
    let execution_target = args.target.into_target(json_mode)?;
    execute_target_session_command(
        &execution_target,
        args.session_id.as_deref(),
        |session| CoreCommand::LoadImagePreview {
            session_id: session,
            path: args.path,
            request: PreviewRequest::new(args.max_width, args.max_height),
        },
        json_mode,
    )
}

fn run_image_animation(args: ImageAnimationArgs, json_mode: bool) -> Result<(), String> {
    let execution_target = args.target.into_target(json_mode)?;
    execute_target_session_command(
        &execution_target,
        args.session_id.as_deref(),
        |session| CoreCommand::LoadImageAnimation {
            session_id: session,
            path: args.path,
            request: PreviewRequest::new(args.max_width, args.max_height),
            reduced_motion: args.reduced_motion,
        },
        json_mode,
    )
}

fn run_image_rotate(args: ImageRotateArgs, json_mode: bool) -> Result<(), String> {
    let execution_target = args.target.into_target(json_mode)?;
    execute_target_session_command(
        &execution_target,
        args.session_id.as_deref(),
        |session| CoreCommand::RotateImage {
            session_id: session,
            path: args.path,
            direction: args.direction.into(),
        },
        json_mode,
    )
}

fn run_text_or_image(command: CliCommand, json_mode: bool) -> Result<(), String> {
    match command {
        CliCommand::ImageInspect(args) => run_image_inspect(*args, json_mode),
        CliCommand::ImagePreview(args) => run_image_preview(*args, json_mode),
        CliCommand::ImageAnimation(args) => run_image_animation(*args, json_mode),
        CliCommand::ImageRotate(args) => run_image_rotate(*args, json_mode),
        CliCommand::ImageSiblings(args) => image::run_image_siblings(*args, json_mode),
        CliCommand::ImageStep(args) => image::run_image_step(*args, json_mode),
        CliCommand::TextOpen(args) => text::run_text_open(*args, json_mode),
        CliCommand::TextGet(args) => text::run_text_get(*args, json_mode),
        CliCommand::TextWindow(args) => text::run_text_window(*args, json_mode),
        CliCommand::TextEdit(args) => text::run_text_edit(*args, json_mode),
        CliCommand::TextUndo(args) => text::run_text_undo(*args, json_mode),
        CliCommand::TextRedo(args) => text::run_text_redo(*args, json_mode),
        CliCommand::TextSave(args) => text::run_text_save(*args, json_mode),
        CliCommand::TextClose(args) => text::run_text_close(*args, json_mode),
        CliCommand::TextSearch(args) => text::run_text_search(*args, json_mode),
        CliCommand::OpenImageView(args) => text::run_open_image_view(*args, json_mode),
        CliCommand::ReturnToFolder(args) => text::run_return_to_folder(*args, json_mode),
        _ => Ok(()),
    }
}

fn run(cli: Cli) -> Result<(), String> {
    let json_mode = cli.json;
    match cli.command {
        CliCommand::Version => update::run_version(json_mode),
        CliCommand::UpdateCheck(args) => update::run_update_check(*args, json_mode),
        CliCommand::ContractVersion => {
            let version = ContractVersion::current();
            if json_mode {
                print_json(&ApiEnvelope::new(version))?;
            } else {
                println!("{version}");
            }
            Ok(())
        }
        CliCommand::Schema { name } => run_schema(name, json_mode),
        CliCommand::TransportDefaults => {
            let settings = PcAccessTransportSettings::secure_default();
            if json_mode {
                print_json(&ApiEnvelope::new(settings))?;
            } else {
                println!(
                    "{:?} {}:{}",
                    settings.security_mode, settings.bind_host, settings.port
                );
            }
            Ok(())
        }
        CliCommand::Health => {
            let snapshot = health_snapshot();
            if json_mode {
                print_json(&ApiEnvelope::new(snapshot))?;
            } else {
                println!("{} {}", snapshot.status, snapshot.contract_version);
            }
            Ok(())
        }
        CliCommand::Discover { timeout_ms } => run_discover(timeout_ms, json_mode),
        CliCommand::Session(args) => run_session(*args, json_mode),
        CliCommand::Dispatch(args) => run_dispatch(*args, json_mode),
        CliCommand::ListVolumes(args) => {
            let execution_target = args.target.into_target(json_mode)?;
            execute_target_session_command(
                &execution_target,
                args.session_id.as_deref(),
                |session| CoreCommand::ListVolumes {
                    session_id: session,
                },
                json_mode,
            )
        }
        CliCommand::SwitchVolume(args) => {
            let parsed_volume =
                VolumeId::new(args.volume_id).map_err(|e| format_zeex_error(&e, json_mode))?;
            let execution_target = args.target.into_target(json_mode)?;
            execute_target_session_command(
                &execution_target,
                args.session_id.as_deref(),
                |session| CoreCommand::Session {
                    session_id: session,
                    action: SessionAction::SwitchVolume {
                        volume_id: parsed_volume,
                    },
                },
                json_mode,
            )
        }
        CliCommand::InspectEntries(args) => entries::run_inspect_entries(*args, json_mode),
        CliCommand::EntryThumbnail(args) => entries::run_entry_thumbnail(*args, json_mode),
        CliCommand::ThumbnailCache(args) => thumbnail_cache::run_thumbnail_cache(*args, json_mode),
        CliCommand::Copy(args) => storage::run_copy(*args, json_mode),
        CliCommand::Move(args) => storage::run_move(*args, json_mode),
        CliCommand::Trash(args) => storage::run_trash(*args, json_mode),
        CliCommand::ListTrash(args) => storage::run_list_trash(&args, json_mode),
        CliCommand::RestoreTrash(args) => storage::run_restore_trash(*args, json_mode),
        CliCommand::DeleteTrashPermanent(args) => {
            storage::run_delete_trash_permanent(*args, json_mode)
        }
        CliCommand::EmptyTrash(args) => storage::run_empty_trash(&args, json_mode),
        CliCommand::SetClipboard(args) => clipboard::run_set_clipboard(*args, json_mode),
        CliCommand::GetClipboard(args) => clipboard::run_get_clipboard(*args, json_mode),
        CliCommand::RemoveClipboardEntry(args) => {
            clipboard::run_remove_clipboard_entry(*args, json_mode)
        }
        CliCommand::ClearClipboard(args) => clipboard::run_clear_clipboard(&args, json_mode),
        CliCommand::Paste(args) => clipboard::run_paste(*args, json_mode),
        CliCommand::StartTransfer(args) => clipboard::run_start_transfer(*args, json_mode),
        CliCommand::TransferProgress(args) => clipboard::run_transfer_progress(*args, json_mode),
        CliCommand::CancelTransfer(args) => clipboard::run_cancel_transfer(*args, json_mode),
        CliCommand::ResolveConflict(args) => clipboard::run_resolve_conflict(*args, json_mode),
        CliCommand::CancelConflict(args) => clipboard::run_cancel_conflict(*args, json_mode),
        other => run_text_or_image(other, json_mode),
    }
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) if error.use_stderr() && std::env::args_os().any(|arg| arg == "--json") => {
            eprintln!(
                "{}",
                format_cli_error("invalid_arguments", "invalid arguments, see --help", true)
            );
            return ExitCode::from(2);
        }
        Err(error) => error.exit(),
    };
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}
