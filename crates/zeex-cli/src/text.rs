use std::path::PathBuf;

use clap::Args;
use zeex_core::{CoreCommand, TextDocumentSaveMode};

use crate::{execute_local_command, parse_session_id};

#[derive(Args)]
pub(crate) struct TextOpenArgs {
    #[arg(long, alias = "local")]
    pub(crate) root: PathBuf,
    #[arg(long, default_value = "cli-session")]
    pub(crate) session_id: String,
    #[arg(long)]
    pub(crate) path: String,
    #[arg(long)]
    pub(crate) max_editable_bytes: Option<u64>,
    #[arg(long)]
    pub(crate) window_bytes: Option<u64>,
}

#[derive(Args)]
pub(crate) struct TextWindowArgs {
    #[arg(long, alias = "local")]
    pub(crate) root: PathBuf,
    #[arg(long, default_value = "cli-session")]
    pub(crate) session_id: String,
    #[arg(long)]
    pub(crate) path: String,
    #[arg(long, default_value_t = 0)]
    pub(crate) offset_bytes: u64,
    #[arg(long)]
    pub(crate) max_bytes: Option<u64>,
}

#[derive(Args)]
pub(crate) struct TextEditArgs {
    #[arg(long, alias = "local")]
    pub(crate) root: PathBuf,
    #[arg(long, default_value = "cli-session")]
    pub(crate) session_id: String,
    #[arg(long)]
    pub(crate) document_id: String,
    #[arg(long)]
    pub(crate) content: String,
}

#[derive(Args)]
pub(crate) struct TextDocumentArgs {
    #[arg(long, alias = "local")]
    pub(crate) root: PathBuf,
    #[arg(long, default_value = "cli-session")]
    pub(crate) session_id: String,
    #[arg(long)]
    pub(crate) document_id: String,
}

#[derive(Args)]
pub(crate) struct TextSaveArgs {
    #[arg(long, alias = "local")]
    pub(crate) root: PathBuf,
    #[arg(long, default_value = "cli-session")]
    pub(crate) session_id: String,
    #[arg(long)]
    pub(crate) document_id: String,
    #[arg(long)]
    pub(crate) force: bool,
}

pub(crate) fn run_text_open(args: TextOpenArgs, json_mode: bool) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    execute_local_command(
        &args.root,
        CoreCommand::OpenTextDocument {
            session_id: session,
            path: args.path,
            max_editable_bytes: args.max_editable_bytes,
            window_bytes: args.window_bytes,
        },
        json_mode,
    )
}

pub(crate) fn run_text_window(args: TextWindowArgs, json_mode: bool) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    execute_local_command(
        &args.root,
        CoreCommand::ReadTextWindow {
            session_id: session,
            path: args.path,
            offset_bytes: args.offset_bytes,
            max_bytes: args.max_bytes,
        },
        json_mode,
    )
}

pub(crate) fn run_text_edit(args: TextEditArgs, json_mode: bool) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    execute_local_command(
        &args.root,
        CoreCommand::UpdateTextDocument {
            session_id: session,
            document_id: args.document_id,
            content: args.content,
        },
        json_mode,
    )
}

pub(crate) fn run_text_undo(args: TextDocumentArgs, json_mode: bool) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    execute_local_command(
        &args.root,
        CoreCommand::UndoTextDocument {
            session_id: session,
            document_id: args.document_id,
        },
        json_mode,
    )
}

pub(crate) fn run_text_redo(args: TextDocumentArgs, json_mode: bool) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    execute_local_command(
        &args.root,
        CoreCommand::RedoTextDocument {
            session_id: session,
            document_id: args.document_id,
        },
        json_mode,
    )
}

pub(crate) fn run_text_save(args: TextSaveArgs, json_mode: bool) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    let mode = if args.force {
        TextDocumentSaveMode::ForceOverwrite
    } else {
        TextDocumentSaveMode::StrictRevision
    };
    execute_local_command(
        &args.root,
        CoreCommand::SaveTextDocument {
            session_id: session,
            document_id: args.document_id,
            mode,
        },
        json_mode,
    )
}

pub(crate) fn run_text_close(args: TextDocumentArgs, json_mode: bool) -> Result<(), String> {
    let session = parse_session_id(&args.session_id, json_mode)?;
    execute_local_command(
        &args.root,
        CoreCommand::CloseTextDocument {
            session_id: session,
            document_id: args.document_id,
        },
        json_mode,
    )
}
