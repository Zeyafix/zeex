use zeex_core::{
    CoreCommand, CoreEvent, CoreRuntime, SessionEvent, SessionId, ZeexError, execute_seed_command,
};
pub use zeex_protocol::{ApiEnvelope, HealthSnapshot, health_snapshot};

pub fn dispatch_command(command: CoreCommand) -> Result<CoreEvent, ZeexError> {
    execute_seed_command(command)
}

pub fn dispatch_runtime_command(
    runtime: &mut CoreRuntime,
    command: CoreCommand,
) -> Result<CoreEvent, ZeexError> {
    let mut response = runtime.execute(command)?;
    if let CoreEvent::SessionEvents { session_id, events } = &mut response {
        for event in events {
            if let SessionEvent::FsChanged(change) = event
                && change.origin_session_id != *session_id
            {
                change.origin_session_id = SessionId::new(zeex_protocol::OTHER_SESSION_ORIGIN)?;
            }
        }
    }
    Ok(response)
}
