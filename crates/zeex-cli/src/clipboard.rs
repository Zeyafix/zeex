use std::path::PathBuf;

use clap::Args;
use zeex_core::{ConflictResolution, CoreCommand, TransferSource};

use crate::{
    CliClipboardMode, CliConflictPolicy, CommandTargetArgs, build_conflict_resolution,
    execute_local_command, execute_target_session_command, parse_session_id,
};

#[derive(Args)]
pub(crate) struct SetClipboardArgs {
    #[arg(long, alias = "local")]
    pub(crate) root: PathBuf,
    #[arg(long, default_value = "cli-session")]
    pub(crate) session_id: String,
    #[arg(long, value_enum)]
    pub(crate) mode: CliClipboardMode,
    #[arg(long = "path", required = true)]
    pub(crate) paths: Vec<String>,
}

#[derive(Args)]
pub(crate) struct GetClipboardArgs {
    #[command(flatten)]
    pub(crate) target: CommandTargetArgs,
    #[arg(long)]
    pub(crate) session_id: Option<String>,
}

#[derive(Args)]
pub(crate) struct RemoveClipboardEntryArgs {
    #[command(flatten)]
    pub(crate) target: CommandTargetArgs,
    #[arg(long)]
    pub(crate) session_id: Option<String>,
    #[arg(long)]
    pub(crate) path: String,
}

#[derive(Args)]
pub(crate) struct ClearClipboardArgs {
    #[arg(long, alias = "local")]
    pub(crate) root: PathBuf,
    #[arg(long, default_value = "cli-session")]
    pub(crate) session_id: String,
}

#[derive(Args)]
pub(crate) struct PasteArgs {
    #[arg(long, alias = "local")]
    pub(crate) root: PathBuf,
    #[arg(long, default_value = "cli-session")]
    pub(crate) session_id: String,
    #[arg(long, default_value = "")]
    pub(crate) destination_dir: String,
    #[arg(long = "on-conflict", value_enum)]
    pub(crate) on_conflict: Option<CliConflictPolicy>,
    #[arg(long, requires = "on_conflict")]
    pub(crate) apply_to_all: bool,
}

#[derive(Args)]
pub(crate) struct ResolveConflictArgs {
    #[arg(long, alias = "local")]
    pub(crate) root: PathBuf,
    #[arg(long, default_value = "cli-session")]
    pub(crate) session_id: String,
    #[arg(long)]
    pub(crate) conflict_id: String,
    #[arg(long, alias = "on-conflict", value_enum)]
    pub(crate) policy: CliConflictPolicy,
    #[arg(long)]
    pub(crate) apply_to_all: bool,
}

#[derive(Args)]
pub(crate) struct CancelConflictArgs {
    #[arg(long, alias = "local")]
    pub(crate) root: PathBuf,
    #[arg(long, default_value = "cli-session")]
    pub(crate) session_id: String,
    #[arg(long)]
    pub(crate) conflict_id: String,
}

#[derive(Args)]
pub(crate) struct StartTransferArgs {
    #[command(flatten)]
    pub(crate) target: CommandTargetArgs,
    #[arg(long)]
    pub(crate) session_id: Option<String>,
    #[arg(long, default_value = "")]
    pub(crate) destination_dir: String,
    #[arg(long = "copy")]
    pub(crate) copy_sources: Vec<String>,
    #[arg(long = "move", conflicts_with = "copy_sources")]
    pub(crate) move_sources: Vec<String>,
    #[arg(long = "on-conflict", value_enum)]
    pub(crate) on_conflict: Option<CliConflictPolicy>,
    #[arg(long, requires = "on_conflict")]
    pub(crate) apply_to_all: bool,
}

#[derive(Args)]
pub(crate) struct TransferControlArgs {
    #[command(flatten)]
    pub(crate) target: CommandTargetArgs,
    #[arg(long)]
    pub(crate) session_id: Option<String>,
    #[arg(long)]
    pub(crate) transfer_id: Option<String>,
}

pub(crate) fn run_set_clipboard(args: SetClipboardArgs, json_mode: bool) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    execute_local_command(
        &args.root,
        CoreCommand::SetClipboard {
            session_id: session,
            mode: args.mode.into(),
            paths: args.paths,
        },
        json_mode,
    )
}

pub(crate) fn run_get_clipboard(args: GetClipboardArgs, json_mode: bool) -> Result<(), String> {
    let execution_target = args.target.into_target(json_mode)?;
    execute_target_session_command(
        &execution_target,
        args.session_id.as_deref(),
        |session| CoreCommand::GetClipboard {
            session_id: session,
        },
        json_mode,
    )
}

pub(crate) fn run_remove_clipboard_entry(
    args: RemoveClipboardEntryArgs,
    json_mode: bool,
) -> Result<(), String> {
    let RemoveClipboardEntryArgs {
        target,
        session_id,
        path,
    } = args;
    let execution_target = target.into_target(json_mode)?;
    execute_target_session_command(
        &execution_target,
        session_id.as_deref(),
        |session| CoreCommand::RemoveClipboardEntry {
            session_id: session,
            path,
        },
        json_mode,
    )
}

pub(crate) fn run_clear_clipboard(
    args: &ClearClipboardArgs,
    json_mode: bool,
) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    execute_local_command(
        &args.root,
        CoreCommand::ClearClipboard {
            session_id: session,
        },
        json_mode,
    )
}

pub(crate) fn run_paste(args: PasteArgs, json_mode: bool) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    execute_local_command(
        &args.root,
        CoreCommand::PasteClipboard {
            session_id: session,
            destination_dir: args.destination_dir,
            conflict_resolution: build_conflict_resolution(args.on_conflict, args.apply_to_all),
        },
        json_mode,
    )
}

pub(crate) fn run_resolve_conflict(
    args: ResolveConflictArgs,
    json_mode: bool,
) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    execute_local_command(
        &args.root,
        CoreCommand::ResolveConflict {
            session_id: session,
            conflict_id: args.conflict_id,
            resolution: ConflictResolution {
                policy: args.policy.into(),
                apply_to_all: args.apply_to_all,
            },
        },
        json_mode,
    )
}

pub(crate) fn run_cancel_conflict(args: CancelConflictArgs, json_mode: bool) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    execute_local_command(
        &args.root,
        CoreCommand::CancelConflict {
            session_id: session,
            conflict_id: args.conflict_id,
        },
        json_mode,
    )
}

pub(crate) fn run_start_transfer(args: StartTransferArgs, json_mode: bool) -> Result<(), String> {
    let StartTransferArgs {
        target,
        session_id,
        destination_dir,
        copy_sources,
        move_sources,
        on_conflict,
        apply_to_all,
    } = args;
    let source = if !copy_sources.is_empty() {
        TransferSource::CopyEntries {
            sources: copy_sources,
        }
    } else if !move_sources.is_empty() {
        TransferSource::MoveEntries {
            sources: move_sources,
        }
    } else {
        TransferSource::Clipboard
    };
    let conflict_resolution = build_conflict_resolution(on_conflict, apply_to_all);
    let execution_target = target.into_target(json_mode)?;
    execute_target_session_command(
        &execution_target,
        session_id.as_deref(),
        |session| CoreCommand::StartTransfer {
            session_id: session,
            source,
            destination_dir,
            conflict_resolution,
        },
        json_mode,
    )
}

pub(crate) fn run_transfer_progress(
    args: TransferControlArgs,
    json_mode: bool,
) -> Result<(), String> {
    let TransferControlArgs {
        target,
        session_id,
        transfer_id,
    } = args;
    let execution_target = target.into_target(json_mode)?;
    execute_target_session_command(
        &execution_target,
        session_id.as_deref(),
        |session| CoreCommand::GetTransferProgress {
            session_id: session,
            transfer_id,
        },
        json_mode,
    )
}

pub(crate) fn run_cancel_transfer(
    args: TransferControlArgs,
    json_mode: bool,
) -> Result<(), String> {
    let TransferControlArgs {
        target,
        session_id,
        transfer_id,
    } = args;
    let execution_target = target.into_target(json_mode)?;
    execute_target_session_command(
        &execution_target,
        session_id.as_deref(),
        |session| CoreCommand::CancelTransfer {
            session_id: session,
            transfer_id,
        },
        json_mode,
    )
}
