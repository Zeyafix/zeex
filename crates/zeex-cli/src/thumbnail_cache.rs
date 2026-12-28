use clap::{Args, Subcommand};
use zeex_core::{CoreCommand, CoreEvent, ThumbnailDiskCacheSettings};

use crate::{
    CommandTargetArgs, ExecutionTarget, emit_core_result, execute_persisted,
    execute_target_session_command, format_cli_error, format_remote_failure,
    open_local_with_volumes, parse_session_id,
};

#[derive(Args)]
pub(crate) struct ThumbnailCacheArgs {
    #[command(subcommand)]
    pub(crate) action: ThumbnailCacheAction,
}

#[derive(Subcommand)]
pub(crate) enum ThumbnailCacheAction {
    Status(ThumbnailCacheStatusArgs),
    Set(ThumbnailCacheSetArgs),
    Clear(ThumbnailCacheStatusArgs),
}

#[derive(Args)]
pub(crate) struct ThumbnailCacheStatusArgs {
    #[command(flatten)]
    pub(crate) target: CommandTargetArgs,
    #[arg(long)]
    pub(crate) session_id: Option<String>,
}

#[derive(Args)]
pub(crate) struct ThumbnailCacheSetArgs {
    #[command(flatten)]
    pub(crate) target: CommandTargetArgs,
    #[arg(long)]
    pub(crate) session_id: Option<String>,
    #[arg(long)]
    pub(crate) enabled: Option<bool>,
    #[arg(long, conflicts_with = "max_mib")]
    pub(crate) max_bytes: Option<u64>,
    #[arg(long, conflicts_with = "max_bytes")]
    pub(crate) max_mib: Option<u64>,
}

pub(crate) fn run_thumbnail_cache(args: ThumbnailCacheArgs, json_mode: bool) -> Result<(), String> {
    match args.action {
        ThumbnailCacheAction::Status(status_args) => {
            let execution_target = status_args.target.into_target(json_mode)?;
            execute_target_session_command(
                &execution_target,
                status_args.session_id.as_deref(),
                |session| CoreCommand::GetThumbnailDiskCacheStatus {
                    session_id: session,
                },
                json_mode,
            )
        }
        ThumbnailCacheAction::Clear(clear_args) => {
            let execution_target = clear_args.target.into_target(json_mode)?;
            execute_target_session_command(
                &execution_target,
                clear_args.session_id.as_deref(),
                |session| CoreCommand::ClearThumbnailDiskCache {
                    session_id: session,
                },
                json_mode,
            )
        }
        ThumbnailCacheAction::Set(set_args) => run_thumbnail_cache_set(set_args, json_mode),
    }
}

fn run_thumbnail_cache_set(args: ThumbnailCacheSetArgs, json_mode: bool) -> Result<(), String> {
    let requested_max_bytes = args
        .max_bytes
        .or_else(|| args.max_mib.map(|mib| mib.saturating_mul(1024 * 1024)));
    if args.enabled.is_none() && requested_max_bytes.is_none() {
        return Err(format_cli_error(
            "invalid_arguments",
            "specify at least one of --enabled, --max-bytes, or --max-mib",
            json_mode,
        ));
    }
    let parsed_session = args
        .session_id
        .as_deref()
        .map(|raw| parse_session_id(raw, json_mode))
        .transpose()?;
    let execution_target = args.target.into_target(json_mode)?;
    match execution_target {
        ExecutionTarget::Local { root, volumes } => {
            let session = match parsed_session {
                Some(session) => session,
                None => parse_session_id("cli-session", json_mode)?,
            };
            let mut runtime = open_local_with_volumes(&root, &volumes, json_mode)?;
            let current = runtime.thumbnail_disk_cache_settings();
            let next = ThumbnailDiskCacheSettings {
                enabled: args.enabled.unwrap_or(current.enabled),
                max_bytes: requested_max_bytes.unwrap_or(current.max_bytes),
            };
            let result = execute_persisted(
                &mut runtime,
                CoreCommand::UpdateThumbnailDiskCacheSettings {
                    session_id: session,
                    settings: next,
                },
            );
            emit_core_result(result, json_mode)
        }
        ExecutionTarget::Remote(config) => {
            let current = if args.enabled.is_none() || requested_max_bytes.is_none() {
                let status_event = crate::remote::execute_command_with_session(
                    &config,
                    parsed_session.clone(),
                    |session| CoreCommand::GetThumbnailDiskCacheStatus {
                        session_id: session,
                    },
                )
                .map_err(|failure| format_remote_failure(&failure, json_mode))?;
                match status_event {
                    CoreEvent::ThumbnailDiskCacheStatusReported { status, .. } => {
                        ThumbnailDiskCacheSettings {
                            enabled: status.enabled,
                            max_bytes: status.max_bytes,
                        }
                    }
                    _ => {
                        return Err(format_cli_error(
                            "unexpected_response",
                            "expected thumbnail disk cache status response",
                            json_mode,
                        ));
                    }
                }
            } else {
                ThumbnailDiskCacheSettings::default()
            };
            let next = ThumbnailDiskCacheSettings {
                enabled: args.enabled.unwrap_or(current.enabled),
                max_bytes: requested_max_bytes.unwrap_or(current.max_bytes),
            };
            let event =
                crate::remote::execute_command_with_session(&config, parsed_session, |session| {
                    CoreCommand::UpdateThumbnailDiskCacheSettings {
                        session_id: session,
                        settings: next,
                    }
                })
                .map_err(|failure| format_remote_failure(&failure, json_mode))?;
            emit_core_result(Ok(event), json_mode)
        }
    }
}
