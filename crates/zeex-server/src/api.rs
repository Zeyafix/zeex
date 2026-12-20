use zeex_core::{CoreCommand, CoreEvent, CoreRuntime, ZeexError, execute_seed_command};
pub use zeex_protocol::{ApiEnvelope, HealthSnapshot, health_snapshot};

pub fn dispatch_command(command: CoreCommand) -> Result<CoreEvent, ZeexError> {
    execute_seed_command(command)
}

pub fn dispatch_runtime_command(
    runtime: &mut CoreRuntime,
    command: CoreCommand,
) -> Result<CoreEvent, ZeexError> {
    runtime.execute(command)
}
