use std::path::PathBuf;

use clap::Args;
use zeex_core::{CoreCommand, TrashItemId};

use crate::{
    CliConflictPolicy, build_conflict_resolution, execute_local_command, format_zeex_error,
    parse_session_id,
};

#[derive(Args)]
pub(crate) struct TransferEntriesArgs {
    #[arg(long, alias = "local")]
    pub(crate) root: PathBuf,
    #[arg(long, default_value = "cli-session")]
    pub(crate) session_id: String,
    #[arg(long = "source", required = true)]
    pub(crate) sources: Vec<String>,
    #[arg(long, default_value = "")]
    pub(crate) destination_dir: String,
    #[arg(long = "on-conflict", value_enum)]
    pub(crate) on_conflict: Option<CliConflictPolicy>,
    #[arg(long, requires = "on_conflict")]
    pub(crate) apply_to_all: bool,
}

#[derive(Args)]
pub(crate) struct TrashArgs {
    #[arg(long, alias = "local")]
    pub(crate) root: PathBuf,
    #[arg(long, default_value = "cli-session")]
    pub(crate) session_id: String,
    #[arg(long = "path", required = true)]
    pub(crate) paths: Vec<String>,
}

#[derive(Args)]
pub(crate) struct TrashSessionArgs {
    #[arg(long, alias = "local")]
    pub(crate) root: PathBuf,
    #[arg(long, default_value = "cli-session")]
    pub(crate) session_id: String,
}

#[derive(Args)]
pub(crate) struct RestoreTrashArgs {
    #[arg(long, alias = "local")]
    pub(crate) root: PathBuf,
    #[arg(long, default_value = "cli-session")]
    pub(crate) session_id: String,
    #[arg(long = "item-id", required = true)]
    pub(crate) item_ids: Vec<String>,
    #[arg(long = "on-conflict", value_enum)]
    pub(crate) on_conflict: Option<CliConflictPolicy>,
    #[arg(long, requires = "on_conflict")]
    pub(crate) apply_to_all: bool,
}

#[derive(Args)]
pub(crate) struct DeleteTrashPermanentArgs {
    #[arg(long, alias = "local")]
    pub(crate) root: PathBuf,
    #[arg(long, default_value = "cli-session")]
    pub(crate) session_id: String,
    #[arg(long)]
    pub(crate) item_id: String,
}

pub(crate) fn run_copy(args: TransferEntriesArgs, json_mode: bool) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    execute_local_command(
        &args.root,
        CoreCommand::CopyEntries {
            session_id: session,
            sources: args.sources,
            destination_dir: args.destination_dir,
            conflict_resolution: build_conflict_resolution(args.on_conflict, args.apply_to_all),
        },
        json_mode,
    )
}

pub(crate) fn run_move(args: TransferEntriesArgs, json_mode: bool) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    execute_local_command(
        &args.root,
        CoreCommand::MoveEntries {
            session_id: session,
            sources: args.sources,
            destination_dir: args.destination_dir,
            conflict_resolution: build_conflict_resolution(args.on_conflict, args.apply_to_all),
        },
        json_mode,
    )
}

pub(crate) fn run_trash(args: TrashArgs, json_mode: bool) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    execute_local_command(
        &args.root,
        CoreCommand::MoveToTrash {
            session_id: session,
            paths: args.paths,
        },
        json_mode,
    )
}

pub(crate) fn run_list_trash(args: &TrashSessionArgs, json_mode: bool) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    execute_local_command(
        &args.root,
        CoreCommand::ListTrash {
            session_id: session,
        },
        json_mode,
    )
}

pub(crate) fn run_restore_trash(args: RestoreTrashArgs, json_mode: bool) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    let parsed_ids = args
        .item_ids
        .into_iter()
        .map(|raw| TrashItemId::new(raw).map_err(|error| format_zeex_error(&error, json_mode)))
        .collect::<Result<Vec<_>, _>>()?;
    execute_local_command(
        &args.root,
        CoreCommand::RestoreFromTrash {
            session_id: session,
            item_ids: parsed_ids,
            conflict_resolution: build_conflict_resolution(args.on_conflict, args.apply_to_all),
        },
        json_mode,
    )
}

pub(crate) fn run_delete_trash_permanent(
    args: DeleteTrashPermanentArgs,
    json_mode: bool,
) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    let parsed_id =
        TrashItemId::new(args.item_id).map_err(|error| format_zeex_error(&error, json_mode))?;
    execute_local_command(
        &args.root,
        CoreCommand::DeleteTrashItemPermanently {
            session_id: session,
            item_id: parsed_id,
        },
        json_mode,
    )
}

pub(crate) fn run_empty_trash(args: &TrashSessionArgs, json_mode: bool) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    execute_local_command(
        &args.root,
        CoreCommand::EmptyTrash {
            session_id: session,
        },
        json_mode,
    )
}
