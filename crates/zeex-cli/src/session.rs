use std::io::{self, BufRead, Read, Write};

use zeex_client::{RemoteError, RemoteFailure};
use zeex_core::{CoreCommand, SessionId};
use zeex_protocol::ApiEnvelope;

pub(crate) fn failure(code: &'static str, message: &str) -> RemoteFailure {
    RemoteError {
        code,
        message: message.to_owned(),
    }
    .into()
}

pub(crate) fn read_line(
    reader: &mut impl BufRead,
    limit: usize,
) -> Result<Option<String>, RemoteFailure> {
    let mut line = String::new();
    let len = reader
        .take(limit as u64 + 1)
        .read_line(&mut line)
        .map_err(|_| failure("stdin_error", "cannot read UTF-8 input"))?;
    if len > limit {
        return Err(failure(
            "input_too_large",
            "input line exceeds the size limit",
        ));
    }
    Ok((len > 0).then_some(line))
}

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Download {
    DownloadFile {
        path: String,
        destination: String,
        offset: Option<u64>,
    },
    DownloadFolder {
        path: String,
        destination: String,
    },
}

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Transfer {
    CancelDownload,
    #[serde(rename_all = "camelCase")]
    UploadFile {
        path: String,
        destination: String,
        on_conflict: Option<zeex_core::ConflictPolicy>,
    },
    #[serde(rename_all = "camelCase")]
    UploadFolder {
        path: String,
        destination: String,
        on_conflict: Option<zeex_core::ConflictPolicy>,
    },
    #[serde(rename_all = "camelCase")]
    UploadEntries {
        sources: Vec<String>,
        destination_dir: String,
        conflict_resolution: Option<zeex_core::ConflictResolution>,
    },
    CancelUpload,
}

pub(crate) enum Command {
    Disconnect,
    Core(CoreCommand),
    Download(Download),
    Transfer(Transfer),
}

pub(crate) fn local_command(line: &str, session: &SessionId) -> Result<CoreCommand, RemoteFailure> {
    let Command::Core(command) = parse_command(line, session)? else {
        return Err(failure(
            "invalid_command",
            "transfers and disconnect require a remote session",
        ));
    };
    if command.session_id().is_some_and(|id| id != session) {
        return Err(failure(
            "permission_denied",
            "command belongs to a different session",
        ));
    }
    Ok(command)
}

pub(crate) fn parse_command(line: &str, session: &SessionId) -> Result<Command, RemoteFailure> {
    let invalid = || {
        failure(
            "invalid_command",
            "expected a JSON command on each input line",
        )
    };
    let mut value: serde_json::Value = serde_json::from_str(line).map_err(|_| invalid())?;
    let object = value.as_object_mut().ok_or_else(invalid)?;
    let kind = object.get("type").and_then(serde_json::Value::as_str);
    if kind == Some("disconnect") {
        return (object.len() == 1)
            .then_some(Command::Disconnect)
            .ok_or_else(invalid);
    }
    if matches!(kind, Some("download_file" | "download_folder")) {
        return serde_json::from_value(value)
            .map(Command::Download)
            .map_err(|_| invalid());
    }
    if matches!(
        kind,
        Some(
            "cancel_download"
                | "upload_file"
                | "upload_folder"
                | "upload_entries"
                | "cancel_upload"
        )
    ) {
        return serde_json::from_value(value)
            .map(Command::Transfer)
            .map_err(|_| invalid());
    }
    object
        .entry("sessionId")
        .or_insert_with(|| session.as_str().into());
    serde_json::from_value(value)
        .map(Command::Core)
        .map_err(|_| invalid())
}

pub(crate) fn write_line(
    value: &impl serde::Serialize,
    json_mode: bool,
) -> Result<(), RemoteFailure> {
    let output = if json_mode {
        serde_json::to_string(&ApiEnvelope::new(value))
    } else {
        serde_json::to_string(value)
    }
    .map_err(|_| failure("serialization_error", "cannot serialize session event"))?;
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{output}")
        .and_then(|()| stdout.flush())
        .map_err(|_| failure("stdout_error", "cannot write session event"))
}
