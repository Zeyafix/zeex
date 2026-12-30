use std::path::PathBuf;

use clap::{ArgGroup, Args};
use zeex_core::{CoreCommand, TextDocumentSaveMode, TextSearchTarget};

use crate::{
    CommandTargetArgs, execute_local_command, execute_target_session_command, format_cli_error,
    parse_session_id,
};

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

#[derive(Args)]
pub(crate) struct TextGetArgs {
    #[command(flatten)]
    pub(crate) target: CommandTargetArgs,
    #[arg(long)]
    pub(crate) session_id: Option<String>,
    #[arg(long)]
    pub(crate) document_id: String,
}

#[derive(Args)]
#[command(group(
    ArgGroup::new("search_source")
        .required(true)
        .args(["document_id", "path"])
))]
pub(crate) struct TextSearchArgs {
    #[command(flatten)]
    pub(crate) target: CommandTargetArgs,
    #[arg(long)]
    pub(crate) session_id: Option<String>,
    #[arg(long, conflicts_with_all = ["offset_bytes", "max_bytes"])]
    pub(crate) document_id: Option<String>,
    #[arg(long)]
    pub(crate) path: Option<String>,
    #[arg(long)]
    pub(crate) query: String,
    #[arg(long)]
    pub(crate) offset_bytes: Option<u64>,
    #[arg(long)]
    pub(crate) max_bytes: Option<u64>,
    #[arg(long)]
    pub(crate) max_matches: Option<u32>,
}

#[derive(Args)]
pub(crate) struct OpenImageViewArgs {
    #[command(flatten)]
    pub(crate) target: CommandTargetArgs,
    #[arg(long)]
    pub(crate) session_id: Option<String>,
    #[arg(long)]
    pub(crate) path: String,
}

#[derive(Args)]
pub(crate) struct ReturnToFolderArgs {
    #[command(flatten)]
    pub(crate) target: CommandTargetArgs,
    #[arg(long)]
    pub(crate) session_id: Option<String>,
}

pub(crate) fn run_text_get(args: TextGetArgs, json_mode: bool) -> Result<(), String> {
    let TextGetArgs {
        target,
        session_id,
        document_id,
    } = args;
    let execution_target = target.into_target(json_mode)?;
    execute_target_session_command(
        &execution_target,
        session_id.as_deref(),
        |session| CoreCommand::GetTextDocument {
            session_id: session,
            document_id,
        },
        json_mode,
    )
}

pub(crate) fn run_text_search(args: TextSearchArgs, json_mode: bool) -> Result<(), String> {
    let TextSearchArgs {
        target,
        session_id,
        document_id,
        path,
        query,
        offset_bytes,
        max_bytes,
        max_matches,
    } = args;
    let search_target = if let Some(document_id) = document_id {
        TextSearchTarget::Document { document_id }
    } else if let Some(path) = path {
        TextSearchTarget::Path {
            path,
            offset_bytes,
            max_bytes,
        }
    } else {
        return Err(format_cli_error(
            "invalid_arguments",
            "expected either --document-id or --path",
            json_mode,
        ));
    };
    let execution_target = target.into_target(json_mode)?;
    execute_target_session_command(
        &execution_target,
        session_id.as_deref(),
        |session| CoreCommand::SearchText {
            session_id: session,
            target: search_target,
            query,
            max_matches,
        },
        json_mode,
    )
}

pub(crate) fn run_open_image_view(args: OpenImageViewArgs, json_mode: bool) -> Result<(), String> {
    let OpenImageViewArgs {
        target,
        session_id,
        path,
    } = args;
    let execution_target = target.into_target(json_mode)?;
    execute_target_session_command(
        &execution_target,
        session_id.as_deref(),
        |session| CoreCommand::Session {
            session_id: session,
            action: zeex_core::SessionAction::OpenImageView { path },
        },
        json_mode,
    )
}

pub(crate) fn run_return_to_folder(
    args: ReturnToFolderArgs,
    json_mode: bool,
) -> Result<(), String> {
    let ReturnToFolderArgs { target, session_id } = args;
    let execution_target = target.into_target(json_mode)?;
    execute_target_session_command(
        &execution_target,
        session_id.as_deref(),
        |session| CoreCommand::Session {
            session_id: session,
            action: zeex_core::SessionAction::ReturnToFolder,
        },
        json_mode,
    )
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
