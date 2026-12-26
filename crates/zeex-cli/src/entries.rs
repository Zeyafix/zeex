use clap::Args;
use zeex_core::{
    CoreCommand, CoreEvent, DEFAULT_THUMBNAIL_MAX_DIMENSION, SessionAction, SessionId, TabId,
};

use crate::{
    CommandTargetArgs, ExecutionTarget, emit_core_result, execute_persisted, format_remote_failure,
    format_zeex_error, open_local_with_volumes, parse_session_id,
};

#[derive(Args)]
pub(crate) struct InspectEntriesArgs {
    #[command(flatten)]
    pub(crate) target: CommandTargetArgs,
    #[arg(long)]
    pub(crate) session_id: Option<String>,
    #[arg(long)]
    pub(crate) tab_id: Option<String>,
    #[arg(long = "path", required = true)]
    pub(crate) paths: Vec<String>,
}

pub(crate) fn run_inspect_entries(args: InspectEntriesArgs, json_mode: bool) -> Result<(), String> {
    let InspectEntriesArgs {
        target,
        session_id,
        tab_id,
        paths,
    } = args;
    let parsed_session = session_id
        .as_deref()
        .map(|raw| parse_session_id(raw, json_mode))
        .transpose()?;
    let parsed_tab = tab_id
        .map(|raw| TabId::new(raw).map_err(|error| format_zeex_error(&error, json_mode)))
        .transpose()?;
    let execution_target = target.into_target(json_mode)?;
    match execution_target {
        ExecutionTarget::Local { root, volumes } => {
            let session = match parsed_session {
                Some(session) => session,
                None => parse_session_id("cli-session", json_mode)?,
            };
            let mut runtime = open_local_with_volumes(&root, &volumes, json_mode)?;
            let resolved_tab = resolve_local_tab(&mut runtime, &session, parsed_tab, json_mode)?;
            let result = execute_persisted(
                &mut runtime,
                CoreCommand::InspectDirectoryEntries {
                    session_id: session,
                    tab_id: resolved_tab,
                    paths,
                },
            );
            emit_core_result(result, json_mode)
        }
        ExecutionTarget::Remote(config) => {
            let resolved_tab = if let Some(tab) = parsed_tab {
                tab
            } else {
                let event = crate::remote::execute_command_with_session(
                    &config,
                    parsed_session.clone(),
                    |session| CoreCommand::Session {
                        session_id: session,
                        action: SessionAction::GetSnapshot,
                    },
                )
                .map_err(|failure| format_remote_failure(&failure, json_mode))?;
                match event {
                    CoreEvent::SessionState { snapshot } => snapshot.active_tab_id,
                    _ => {
                        return Err(crate::format_cli_error(
                            "unexpected_response",
                            "expected session snapshot before inspecting entries",
                            json_mode,
                        ));
                    }
                }
            };
            let event =
                crate::remote::execute_command_with_session(&config, parsed_session, |session| {
                    CoreCommand::InspectDirectoryEntries {
                        session_id: session,
                        tab_id: resolved_tab,
                        paths,
                    }
                })
                .map_err(|failure| format_remote_failure(&failure, json_mode))?;
            emit_core_result(Ok(event), json_mode)
        }
    }
}

#[derive(Args)]
pub(crate) struct EntryThumbnailArgs {
    #[command(flatten)]
    pub(crate) target: CommandTargetArgs,
    #[arg(long)]
    pub(crate) session_id: Option<String>,
    #[arg(long)]
    pub(crate) tab_id: Option<String>,
    #[arg(long)]
    pub(crate) path: String,
    #[arg(long, default_value_t = DEFAULT_THUMBNAIL_MAX_DIMENSION)]
    pub(crate) max_size: u32,
}

pub(crate) fn run_entry_thumbnail(args: EntryThumbnailArgs, json_mode: bool) -> Result<(), String> {
    let EntryThumbnailArgs {
        target,
        session_id,
        tab_id,
        path,
        max_size,
    } = args;
    let parsed_session = session_id
        .as_deref()
        .map(|raw| parse_session_id(raw, json_mode))
        .transpose()?;
    let parsed_tab = tab_id
        .map(|raw| TabId::new(raw).map_err(|error| format_zeex_error(&error, json_mode)))
        .transpose()?;
    let execution_target = target.into_target(json_mode)?;
    match execution_target {
        ExecutionTarget::Local { root, volumes } => {
            let session = match parsed_session {
                Some(session) => session,
                None => parse_session_id("cli-session", json_mode)?,
            };
            let mut runtime = open_local_with_volumes(&root, &volumes, json_mode)?;
            let resolved_tab = resolve_local_tab(&mut runtime, &session, parsed_tab, json_mode)?;
            let result = execute_persisted(
                &mut runtime,
                CoreCommand::LoadEntryThumbnail {
                    session_id: session,
                    tab_id: resolved_tab,
                    path,
                    max_size,
                },
            );
            emit_core_result(result, json_mode)
        }
        ExecutionTarget::Remote(config) => {
            let resolved_tab = if let Some(tab) = parsed_tab {
                tab
            } else {
                let event = crate::remote::execute_command_with_session(
                    &config,
                    parsed_session.clone(),
                    |session| CoreCommand::Session {
                        session_id: session,
                        action: SessionAction::GetSnapshot,
                    },
                )
                .map_err(|failure| format_remote_failure(&failure, json_mode))?;
                match event {
                    CoreEvent::SessionState { snapshot } => snapshot.active_tab_id,
                    _ => {
                        return Err(crate::format_cli_error(
                            "unexpected_response",
                            "expected session snapshot before loading entry thumbnail",
                            json_mode,
                        ));
                    }
                }
            };
            let event =
                crate::remote::execute_command_with_session(&config, parsed_session, |session| {
                    CoreCommand::LoadEntryThumbnail {
                        session_id: session,
                        tab_id: resolved_tab,
                        path,
                        max_size,
                    }
                })
                .map_err(|failure| format_remote_failure(&failure, json_mode))?;
            emit_core_result(Ok(event), json_mode)
        }
    }
}

fn resolve_local_tab(
    runtime: &mut zeex_core::CoreRuntime,
    session: &SessionId,
    explicit: Option<TabId>,
    json_mode: bool,
) -> Result<TabId, String> {
    if let Some(tab) = explicit {
        return Ok(tab);
    }
    let event = runtime
        .execute(CoreCommand::Session {
            session_id: session.clone(),
            action: SessionAction::GetSnapshot,
        })
        .map_err(|error| format_zeex_error(&error, json_mode))?;
    match event {
        CoreEvent::SessionState { snapshot } => Ok(snapshot.active_tab_id),
        _ => Err(crate::format_cli_error(
            "unexpected_response",
            "expected session snapshot before inspecting entries",
            json_mode,
        )),
    }
}
