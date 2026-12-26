use clap::{Args, ValueEnum};
use zeex_core::{CoreCommand, ImageNavigationDirection};

use crate::{CommandTargetArgs, execute_target_session_command};

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum CliImageDirection {
    Previous,
    Next,
}

impl From<CliImageDirection> for ImageNavigationDirection {
    fn from(value: CliImageDirection) -> Self {
        match value {
            CliImageDirection::Previous => Self::Previous,
            CliImageDirection::Next => Self::Next,
        }
    }
}

#[derive(Args)]
pub(crate) struct ImageSiblingsArgs {
    #[command(flatten)]
    target: CommandTargetArgs,
    #[arg(long)]
    session_id: Option<String>,
    #[arg(long)]
    path: String,
}

#[derive(Args)]
pub(crate) struct ImageStepArgs {
    #[command(flatten)]
    target: CommandTargetArgs,
    #[arg(long)]
    session_id: Option<String>,
    #[arg(long)]
    path: String,
    #[arg(long, value_enum)]
    direction: CliImageDirection,
}

pub(crate) fn run_image_siblings(args: ImageSiblingsArgs, json_mode: bool) -> Result<(), String> {
    let execution_target = args.target.into_target(json_mode)?;
    execute_target_session_command(
        &execution_target,
        args.session_id.as_deref(),
        |session| CoreCommand::ResolveImageSiblings {
            session_id: session,
            path: args.path,
        },
        json_mode,
    )
}

pub(crate) fn run_image_step(args: ImageStepArgs, json_mode: bool) -> Result<(), String> {
    let execution_target = args.target.into_target(json_mode)?;
    execute_target_session_command(
        &execution_target,
        args.session_id.as_deref(),
        |session| CoreCommand::StepImageSibling {
            session_id: session,
            current_path: args.path,
            direction: args.direction.into(),
        },
        json_mode,
    )
}
