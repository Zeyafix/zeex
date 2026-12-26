#![forbid(unsafe_code)]

mod entries;
mod pairing;
mod remote;
mod session;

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
    SessionAction, SessionId, TextDocumentSaveMode, TrashItemId, VolumeId, ZeexError,
    execute_seed_command,
};
use zeex_protocol::{ApiEnvelope, ApiErrorResponse, health_snapshot};

use crate::remote::{
    RemoteConfig, SessionConnectConfig, SessionTarget, execute_command_with_session,
};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliConflictPolicy {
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
enum CliClipboardMode {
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
        about = "Run JSON commands, one per line. Remote sessions pair via phone confirmation (6-digit visual code by default, or --qr). EOF ends either session. Send {\"type\":\"disconnect\"} to end your remote session without closing stdin.",
        group(ArgGroup::new("session_target").required(true).args(["root", "server_url", "discover"]))
    )]
    Session {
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
    },
    Dispatch {
        #[arg(long, alias = "local", conflicts_with = "server_url")]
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
        #[arg(long)]
        command_json: String,
    },
    ListVolumes {
        #[command(flatten)]
        target: CommandTargetArgs,
        #[arg(long)]
        session_id: Option<String>,
    },
    SwitchVolume {
        #[command(flatten)]
        target: CommandTargetArgs,
        #[arg(long)]
        session_id: Option<String>,
        #[arg(long)]
        volume_id: String,
    },
    InspectEntries(Box<entries::InspectEntriesArgs>),
    EntryThumbnail(Box<entries::EntryThumbnailArgs>),
    Copy {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
        #[arg(long = "source", required = true)]
        sources: Vec<String>,
        #[arg(long, default_value = "")]
        destination_dir: String,
        #[arg(long = "on-conflict", value_enum)]
        on_conflict: Option<CliConflictPolicy>,
        #[arg(long, requires = "on_conflict")]
        apply_to_all: bool,
    },
    Move {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
        #[arg(long = "source", required = true)]
        sources: Vec<String>,
        #[arg(long, default_value = "")]
        destination_dir: String,
        #[arg(long = "on-conflict", value_enum)]
        on_conflict: Option<CliConflictPolicy>,
        #[arg(long, requires = "on_conflict")]
        apply_to_all: bool,
    },
    Trash {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
        #[arg(long = "path", required = true)]
        paths: Vec<String>,
    },
    ListTrash {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
    },
    RestoreTrash {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
        #[arg(long = "item-id", required = true)]
        item_ids: Vec<String>,
        #[arg(long = "on-conflict", value_enum)]
        on_conflict: Option<CliConflictPolicy>,
        #[arg(long, requires = "on_conflict")]
        apply_to_all: bool,
    },
    DeleteTrashPermanent {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
        #[arg(long)]
        item_id: String,
    },
    EmptyTrash {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
    },
    SetClipboard {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
        #[arg(long, value_enum)]
        mode: CliClipboardMode,
        #[arg(long = "path", required = true)]
        paths: Vec<String>,
    },
    ClearClipboard {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
    },
    Paste {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
        #[arg(long, default_value = "")]
        destination_dir: String,
        #[arg(long = "on-conflict", value_enum)]
        on_conflict: Option<CliConflictPolicy>,
        #[arg(long, requires = "on_conflict")]
        apply_to_all: bool,
    },
    ResolveConflict {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
        #[arg(long)]
        conflict_id: String,
        #[arg(long, alias = "on-conflict", value_enum)]
        policy: CliConflictPolicy,
        #[arg(long)]
        apply_to_all: bool,
    },
    CancelConflict {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
        #[arg(long)]
        conflict_id: String,
    },
    ImageInspect(Box<ImageInspectArgs>),
    ImagePreview(Box<ImagePreviewArgs>),
    ImageAnimation(Box<ImageAnimationArgs>),
    ImageRotate(Box<ImageRotateArgs>),
    TextOpen {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
        #[arg(long)]
        path: String,
        #[arg(long)]
        max_editable_bytes: Option<u64>,
        #[arg(long)]
        window_bytes: Option<u64>,
    },
    TextWindow {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
        #[arg(long)]
        path: String,
        #[arg(long, default_value_t = 0)]
        offset_bytes: u64,
        #[arg(long)]
        max_bytes: Option<u64>,
    },
    TextEdit {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
        #[arg(long)]
        document_id: String,
        #[arg(long)]
        content: String,
    },
    TextUndo {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
        #[arg(long)]
        document_id: String,
    },
    TextRedo {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
        #[arg(long)]
        document_id: String,
    },
    TextSave {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
        #[arg(long)]
        document_id: String,
        #[arg(long)]
        force: bool,
    },
    TextClose {
        #[arg(long, alias = "local")]
        root: PathBuf,
        #[arg(long, default_value = "cli-session")]
        session_id: String,
        #[arg(long)]
        document_id: String,
    },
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

fn execute_local_command(root: &Path, command: CoreCommand, json_mode: bool) -> Result<(), String> {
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
    opened
        .map_err(|e| format_zeex_error(&e, json))?
        .ok_or_else(|| {
            format_cli_error(
                "local_runtime_busy",
                "another local session is using this root",
                json,
            )
        })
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
    let mut runtime = open_local_with_volumes(root, extra_volumes, json)?;
    let mut input = std::io::stdin().lock();
    let format = |e| format_remote_failure(&e, json);
    while let Some(line) =
        session::read_line(&mut input, zeex_protocol::MAX_COMMANDS_BODY_BYTES + 2)
            .map_err(format)?
    {
        let command = session::local_command(&line, &session).map_err(format)?;
        let event =
            execute_persisted(&mut runtime, command).map_err(|e| format_zeex_error(&e, json))?;
        session::write_line(&event, json).map_err(format)?;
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

fn execute_target_session_command(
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

fn build_conflict_resolution(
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

fn parse_trash_item_ids(raw_ids: Vec<String>, json_mode: bool) -> Result<Vec<TrashItemId>, String> {
    raw_ids
        .into_iter()
        .map(|raw| TrashItemId::new(raw).map_err(|error| format_zeex_error(&error, json_mode)))
        .collect()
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

fn run(cli: Cli) -> Result<(), String> {
    let json_mode = cli.json;
    match cli.command {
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
        CliCommand::Session {
            root: Some(root),
            volumes,
            session_id,
            ..
        } => run_local_session(&root, &volumes, session_id.as_deref(), json_mode),
        CliCommand::Session {
            server_url,
            discover,
            discovery_timeout_ms,
            qr,
            tls_fingerprint,
            events,
            download_root,
            upload_root,
            ..
        } => {
            let target = if let Some(url) = server_url.as_deref() {
                SessionTarget::Url(url)
            } else if discover {
                SessionTarget::Discover(Duration::from_millis(discovery_timeout_ms.max(50)))
            } else {
                return Err(format_cli_error(
                    "invalid_arguments",
                    "missing server URL or --discover",
                    json_mode,
                ));
            };
            remote::run_session(&SessionConnectConfig {
                target,
                fingerprint: tls_fingerprint.as_deref(),
                qr,
                json_mode,
                events,
                download_root: download_root.as_deref(),
                upload_root: upload_root.as_deref(),
            })
            .map_err(|e| format_remote_failure(&e, json_mode))
        }
        CliCommand::Dispatch {
            root,
            volumes,
            remote,
            command_json,
        } => {
            let command: CoreCommand = serde_json::from_str(&command_json).map_err(|error| {
                if json_mode {
                    format_cli_error("invalid_command", "expected a JSON command", true)
                } else {
                    error.to_string()
                }
            })?;
            if let Some(storage_root) = root {
                execute_local_command_with_volumes(&storage_root, &volumes, command, json_mode)
            } else if let Some(remote_config) = remote.config(json_mode)? {
                let event = execute_command_with_session(&remote_config, None, |_| command)
                    .map_err(|e| format_remote_failure(&e, json_mode))?;
                emit_core_result(Ok(event), json_mode)
            } else {
                emit_core_result(execute_seed_command(command), json_mode)
            }
        }
        other => run_local_storage_command(other, json_mode),
    }
}

fn run_local_storage_command(command: CliCommand, json_mode: bool) -> Result<(), String> {
    match command {
        CliCommand::ListVolumes { target, session_id } => {
            let execution_target = target.into_target(json_mode)?;
            execute_target_session_command(
                &execution_target,
                session_id.as_deref(),
                |session| CoreCommand::ListVolumes {
                    session_id: session,
                },
                json_mode,
            )
        }
        CliCommand::SwitchVolume {
            target,
            session_id,
            volume_id,
        } => {
            let parsed_volume =
                VolumeId::new(volume_id).map_err(|e| format_zeex_error(&e, json_mode))?;
            let execution_target = target.into_target(json_mode)?;
            execute_target_session_command(
                &execution_target,
                session_id.as_deref(),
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
        CliCommand::Copy {
            root,
            session_id,
            sources,
            destination_dir,
            on_conflict,
            apply_to_all,
        } => {
            let session = parse_session_id(&session_id, json_mode)?;
            let core_command = CoreCommand::CopyEntries {
                session_id: session,
                sources,
                destination_dir,
                conflict_resolution: build_conflict_resolution(on_conflict, apply_to_all),
            };
            execute_local_command(&root, core_command, json_mode)
        }
        CliCommand::Move {
            root,
            session_id,
            sources,
            destination_dir,
            on_conflict,
            apply_to_all,
        } => {
            let session = parse_session_id(&session_id, json_mode)?;
            let core_command = CoreCommand::MoveEntries {
                session_id: session,
                sources,
                destination_dir,
                conflict_resolution: build_conflict_resolution(on_conflict, apply_to_all),
            };
            execute_local_command(&root, core_command, json_mode)
        }
        other => run_trash_command(other, json_mode),
    }
}

fn run_trash_command(command: CliCommand, json_mode: bool) -> Result<(), String> {
    match command {
        CliCommand::Trash {
            root,
            session_id,
            paths,
        } => {
            let session = parse_session_id(&session_id, json_mode)?;
            execute_local_command(
                &root,
                CoreCommand::MoveToTrash {
                    session_id: session,
                    paths,
                },
                json_mode,
            )
        }
        CliCommand::ListTrash { root, session_id } => {
            let session = parse_session_id(&session_id, json_mode)?;
            execute_local_command(
                &root,
                CoreCommand::ListTrash {
                    session_id: session,
                },
                json_mode,
            )
        }
        CliCommand::RestoreTrash {
            root,
            session_id,
            item_ids,
            on_conflict,
            apply_to_all,
        } => {
            let session = parse_session_id(&session_id, json_mode)?;
            let parsed_ids = parse_trash_item_ids(item_ids, json_mode)?;
            execute_local_command(
                &root,
                CoreCommand::RestoreFromTrash {
                    session_id: session,
                    item_ids: parsed_ids,
                    conflict_resolution: build_conflict_resolution(on_conflict, apply_to_all),
                },
                json_mode,
            )
        }
        CliCommand::DeleteTrashPermanent {
            root,
            session_id,
            item_id,
        } => {
            let session = parse_session_id(&session_id, json_mode)?;
            let parsed_id =
                TrashItemId::new(item_id).map_err(|error| format_zeex_error(&error, json_mode))?;
            execute_local_command(
                &root,
                CoreCommand::DeleteTrashItemPermanently {
                    session_id: session,
                    item_id: parsed_id,
                },
                json_mode,
            )
        }
        CliCommand::EmptyTrash { root, session_id } => {
            let session = parse_session_id(&session_id, json_mode)?;
            execute_local_command(
                &root,
                CoreCommand::EmptyTrash {
                    session_id: session,
                },
                json_mode,
            )
        }
        other => run_clipboard_and_conflict_command(other, json_mode),
    }
}

fn run_clipboard_and_conflict_command(command: CliCommand, json_mode: bool) -> Result<(), String> {
    match command {
        CliCommand::SetClipboard {
            root,
            session_id,
            mode,
            paths,
        } => {
            let session = parse_session_id(&session_id, json_mode)?;
            execute_local_command(
                &root,
                CoreCommand::SetClipboard {
                    session_id: session,
                    mode: mode.into(),
                    paths,
                },
                json_mode,
            )
        }
        CliCommand::ClearClipboard { root, session_id } => {
            let session = parse_session_id(&session_id, json_mode)?;
            execute_local_command(
                &root,
                CoreCommand::ClearClipboard {
                    session_id: session,
                },
                json_mode,
            )
        }
        CliCommand::Paste {
            root,
            session_id,
            destination_dir,
            on_conflict,
            apply_to_all,
        } => {
            let session = parse_session_id(&session_id, json_mode)?;
            execute_local_command(
                &root,
                CoreCommand::PasteClipboard {
                    session_id: session,
                    destination_dir,
                    conflict_resolution: build_conflict_resolution(on_conflict, apply_to_all),
                },
                json_mode,
            )
        }
        CliCommand::ResolveConflict {
            root,
            session_id,
            conflict_id,
            policy,
            apply_to_all,
        } => {
            let session = parse_session_id(&session_id, json_mode)?;
            execute_local_command(
                &root,
                CoreCommand::ResolveConflict {
                    session_id: session,
                    conflict_id,
                    resolution: ConflictResolution {
                        policy: policy.into(),
                        apply_to_all,
                    },
                },
                json_mode,
            )
        }
        CliCommand::CancelConflict {
            root,
            session_id,
            conflict_id,
        } => {
            let session = parse_session_id(&session_id, json_mode)?;
            execute_local_command(
                &root,
                CoreCommand::CancelConflict {
                    session_id: session,
                    conflict_id,
                },
                json_mode,
            )
        }
        other => run_image_command(other, json_mode),
    }
}

fn run_image_command(command: CliCommand, json_mode: bool) -> Result<(), String> {
    match command {
        CliCommand::ImageInspect(args) => {
            let ImageInspectArgs {
                target,
                session_id,
                path,
            } = *args;
            let execution_target = target.into_target(json_mode)?;
            execute_target_session_command(
                &execution_target,
                session_id.as_deref(),
                |session| CoreCommand::InspectImage {
                    session_id: session,
                    path,
                },
                json_mode,
            )
        }
        CliCommand::ImagePreview(args) => {
            let ImagePreviewArgs {
                target,
                session_id,
                path,
                max_width,
                max_height,
            } = *args;
            let execution_target = target.into_target(json_mode)?;
            execute_target_session_command(
                &execution_target,
                session_id.as_deref(),
                |session| CoreCommand::LoadImagePreview {
                    session_id: session,
                    path,
                    request: PreviewRequest::new(max_width, max_height),
                },
                json_mode,
            )
        }
        CliCommand::ImageAnimation(args) => {
            let ImageAnimationArgs {
                target,
                session_id,
                path,
                max_width,
                max_height,
                reduced_motion,
            } = *args;
            let execution_target = target.into_target(json_mode)?;
            execute_target_session_command(
                &execution_target,
                session_id.as_deref(),
                |session| CoreCommand::LoadImageAnimation {
                    session_id: session,
                    path,
                    request: PreviewRequest::new(max_width, max_height),
                    reduced_motion,
                },
                json_mode,
            )
        }
        CliCommand::ImageRotate(args) => {
            let ImageRotateArgs {
                target,
                session_id,
                path,
                direction,
            } = *args;
            let execution_target = target.into_target(json_mode)?;
            execute_target_session_command(
                &execution_target,
                session_id.as_deref(),
                |session| CoreCommand::RotateImage {
                    session_id: session,
                    path,
                    direction: direction.into(),
                },
                json_mode,
            )
        }
        other => run_text_command(other, json_mode),
    }
}

fn run_text_command(command: CliCommand, json_mode: bool) -> Result<(), String> {
    match command {
        CliCommand::TextOpen {
            root,
            session_id,
            path,
            max_editable_bytes,
            window_bytes,
        } => {
            let session = parse_session_id(&session_id, json_mode)?;
            execute_local_command(
                &root,
                CoreCommand::OpenTextDocument {
                    session_id: session,
                    path,
                    max_editable_bytes,
                    window_bytes,
                },
                json_mode,
            )
        }
        CliCommand::TextWindow {
            root,
            session_id,
            path,
            offset_bytes,
            max_bytes,
        } => {
            let session = parse_session_id(&session_id, json_mode)?;
            execute_local_command(
                &root,
                CoreCommand::ReadTextWindow {
                    session_id: session,
                    path,
                    offset_bytes,
                    max_bytes,
                },
                json_mode,
            )
        }
        CliCommand::TextEdit {
            root,
            session_id,
            document_id,
            content,
        } => {
            let session = parse_session_id(&session_id, json_mode)?;
            execute_local_command(
                &root,
                CoreCommand::UpdateTextDocument {
                    session_id: session,
                    document_id,
                    content,
                },
                json_mode,
            )
        }
        other => run_text_history_and_save_command(other, json_mode),
    }
}

fn run_text_history_and_save_command(command: CliCommand, json_mode: bool) -> Result<(), String> {
    match command {
        CliCommand::TextUndo {
            root,
            session_id,
            document_id,
        } => {
            let session = parse_session_id(&session_id, json_mode)?;
            execute_local_command(
                &root,
                CoreCommand::UndoTextDocument {
                    session_id: session,
                    document_id,
                },
                json_mode,
            )
        }
        CliCommand::TextRedo {
            root,
            session_id,
            document_id,
        } => {
            let session = parse_session_id(&session_id, json_mode)?;
            execute_local_command(
                &root,
                CoreCommand::RedoTextDocument {
                    session_id: session,
                    document_id,
                },
                json_mode,
            )
        }
        CliCommand::TextSave {
            root,
            session_id,
            document_id,
            force,
        } => {
            let session = parse_session_id(&session_id, json_mode)?;
            let mode = if force {
                TextDocumentSaveMode::ForceOverwrite
            } else {
                TextDocumentSaveMode::StrictRevision
            };
            execute_local_command(
                &root,
                CoreCommand::SaveTextDocument {
                    session_id: session,
                    document_id,
                    mode,
                },
                json_mode,
            )
        }
        CliCommand::TextClose {
            root,
            session_id,
            document_id,
        } => {
            let session = parse_session_id(&session_id, json_mode)?;
            execute_local_command(
                &root,
                CoreCommand::CloseTextDocument {
                    session_id: session,
                    document_id,
                },
                json_mode,
            )
        }
        CliCommand::ContractVersion
        | CliCommand::Schema { .. }
        | CliCommand::TransportDefaults
        | CliCommand::Health
        | CliCommand::Discover { .. }
        | CliCommand::Session { .. }
        | CliCommand::Dispatch { .. }
        | CliCommand::ListVolumes { .. }
        | CliCommand::SwitchVolume { .. }
        | CliCommand::InspectEntries(_)
        | CliCommand::EntryThumbnail(_)
        | CliCommand::Copy { .. }
        | CliCommand::Move { .. }
        | CliCommand::Trash { .. }
        | CliCommand::ListTrash { .. }
        | CliCommand::RestoreTrash { .. }
        | CliCommand::DeleteTrashPermanent { .. }
        | CliCommand::EmptyTrash { .. }
        | CliCommand::SetClipboard { .. }
        | CliCommand::ClearClipboard { .. }
        | CliCommand::Paste { .. }
        | CliCommand::ResolveConflict { .. }
        | CliCommand::CancelConflict { .. }
        | CliCommand::ImageInspect(_)
        | CliCommand::ImagePreview(_)
        | CliCommand::ImageAnimation(_)
        | CliCommand::ImageRotate(_)
        | CliCommand::TextOpen { .. }
        | CliCommand::TextWindow { .. }
        | CliCommand::TextEdit { .. } => Ok(()),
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
