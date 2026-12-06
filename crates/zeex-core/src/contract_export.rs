use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use schemars::{JsonSchema, schema_for};
use serde::Serialize;
use thiserror::Error;
use ts_rs::{Config, TS};

use crate::contracts::{
    ConflictPolicy, ConflictResolution, ContextAction, ContractVersion, CoreCommand, CoreEvent,
    PcAccessTransportSettings, PcPairingCodeSnapshot, PcSessionInfo, SessionId, StorageEntryKind,
    TabId, TransportSecurityMode, ZeexError,
};
use crate::fs::{CopyReport, MoveReport, StorageEntryMetadata};
use crate::image::{
    ExifOrientation, ImageChangeEvent, ImageFormat, ImageMetadata, ImagePreview,
    ImageRotationReport, JpegRotationMode, PreviewRequest, RotationDirection,
};
use crate::session::{ClipboardMode, SessionClipboard};
use crate::text::{
    ConflictActualState, LineEndingStyle, OpenedTextDocument, ReadOnlyTextDocument,
    TextDocumentSaveMode, TextEditorSnapshot, TextRevision, TextSaveReport, TextWindow,
};
use crate::trash::{
    ConflictOperation, ConflictPrompt, RestoreEntryOutcome, RestoreOutcome, TransferEntryOutcome,
    TrashItemId, TrashItemMetadata, TrashReason,
};

pub const TYPESCRIPT_CONTRACTS_REL_DIR: &str = "web/src/contracts";
pub const JSON_SCHEMA_REL_DIR: &str = "contracts/schema";

#[derive(Debug, Error)]
pub enum ContractExportError {
    #[error("failed to export TypeScript contract {name}: {message}")]
    TypeScriptExport { name: String, message: String },

    #[error("failed to serialize JSON schema {name}: {source}")]
    JsonSchemaSerialize {
        name: String,
        #[source]
        source: serde_json::Error,
    },

    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("generated contract drift detected:\n{}", .differences.join("\n"))]
    DriftDetected { differences: Vec<String> },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SchemaManifest {
    contract_version: ContractVersion,
    schemas: Vec<String>,
}

fn normalize_newlines(raw: &str) -> String {
    let lf = raw.replace("\r\n", "\n");
    let trimmed = lf.trim_end_matches('\n');
    format!("{trimmed}\n")
}

fn sanitize_typescript_output(raw: &str) -> String {
    let lf = raw.replace("\r\n", "\n");
    let mut lines = lf.lines().peekable();
    while let Some(line) = lines.peek() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || trimmed.is_empty() {
            lines.next();
        } else {
            break;
        }
    }
    let joined = lines.collect::<Vec<_>>().join("\n");
    normalize_newlines(&joined)
}

fn export_ts_type<T: TS + 'static>(
    config: &Config,
    file_name: &str,
    out: &mut BTreeMap<String, String>,
) -> Result<(), ContractExportError> {
    let rendered =
        T::export_to_string(config).map_err(|error| ContractExportError::TypeScriptExport {
            name: file_name.to_owned(),
            message: error.to_string(),
        })?;
    out.insert(file_name.to_owned(), sanitize_typescript_output(&rendered));
    Ok(())
}

fn export_json_schema<T: JsonSchema>(
    file_name: &str,
    out: &mut BTreeMap<String, String>,
) -> Result<(), ContractExportError> {
    let schema = schema_for!(T);
    let rendered = serde_json::to_string_pretty(&schema).map_err(|source| {
        ContractExportError::JsonSchemaSerialize {
            name: file_name.to_owned(),
            source,
        }
    })?;
    out.insert(file_name.to_owned(), normalize_newlines(&rendered));
    Ok(())
}

pub fn render_typescript_files() -> Result<BTreeMap<String, String>, ContractExportError> {
    let config = Config::default();
    let mut files = BTreeMap::new();

    export_ts_type::<ContractVersion>(&config, "ContractVersion.ts", &mut files)?;
    export_ts_type::<SessionId>(&config, "SessionId.ts", &mut files)?;
    export_ts_type::<TabId>(&config, "TabId.ts", &mut files)?;
    export_ts_type::<TrashItemId>(&config, "TrashItemId.ts", &mut files)?;
    export_ts_type::<StorageEntryKind>(&config, "StorageEntryKind.ts", &mut files)?;
    export_ts_type::<StorageEntryMetadata>(&config, "StorageEntryMetadata.ts", &mut files)?;
    export_ts_type::<CopyReport>(&config, "CopyReport.ts", &mut files)?;
    export_ts_type::<MoveReport>(&config, "MoveReport.ts", &mut files)?;
    export_ts_type::<ClipboardMode>(&config, "ClipboardMode.ts", &mut files)?;
    export_ts_type::<SessionClipboard>(&config, "SessionClipboard.ts", &mut files)?;
    export_ts_type::<TrashReason>(&config, "TrashReason.ts", &mut files)?;
    export_ts_type::<TrashItemMetadata>(&config, "TrashItemMetadata.ts", &mut files)?;
    export_ts_type::<ConflictOperation>(&config, "ConflictOperation.ts", &mut files)?;
    export_ts_type::<ConflictPolicy>(&config, "ConflictPolicy.ts", &mut files)?;
    export_ts_type::<ConflictResolution>(&config, "ConflictResolution.ts", &mut files)?;
    export_ts_type::<ConflictPrompt>(&config, "ConflictPrompt.ts", &mut files)?;
    export_ts_type::<TransferEntryOutcome>(&config, "TransferEntryOutcome.ts", &mut files)?;
    export_ts_type::<RestoreEntryOutcome>(&config, "RestoreEntryOutcome.ts", &mut files)?;
    export_ts_type::<RestoreOutcome>(&config, "RestoreOutcome.ts", &mut files)?;
    export_ts_type::<ImageFormat>(&config, "ImageFormat.ts", &mut files)?;
    export_ts_type::<RotationDirection>(&config, "RotationDirection.ts", &mut files)?;
    export_ts_type::<ExifOrientation>(&config, "ExifOrientation.ts", &mut files)?;
    export_ts_type::<JpegRotationMode>(&config, "JpegRotationMode.ts", &mut files)?;
    export_ts_type::<PreviewRequest>(&config, "PreviewRequest.ts", &mut files)?;
    export_ts_type::<ImageMetadata>(&config, "ImageMetadata.ts", &mut files)?;
    export_ts_type::<ImagePreview>(&config, "ImagePreview.ts", &mut files)?;
    export_ts_type::<ImageChangeEvent>(&config, "ImageChangeEvent.ts", &mut files)?;
    export_ts_type::<ImageRotationReport>(&config, "ImageRotationReport.ts", &mut files)?;
    export_ts_type::<LineEndingStyle>(&config, "LineEndingStyle.ts", &mut files)?;
    export_ts_type::<TextRevision>(&config, "TextRevision.ts", &mut files)?;
    export_ts_type::<ConflictActualState>(&config, "ConflictActualState.ts", &mut files)?;
    export_ts_type::<TextDocumentSaveMode>(&config, "TextDocumentSaveMode.ts", &mut files)?;
    export_ts_type::<TextEditorSnapshot>(&config, "TextEditorSnapshot.ts", &mut files)?;
    export_ts_type::<ReadOnlyTextDocument>(&config, "ReadOnlyTextDocument.ts", &mut files)?;
    export_ts_type::<TextWindow>(&config, "TextWindow.ts", &mut files)?;
    export_ts_type::<OpenedTextDocument>(&config, "OpenedTextDocument.ts", &mut files)?;
    export_ts_type::<TextSaveReport>(&config, "TextSaveReport.ts", &mut files)?;
    export_ts_type::<TransportSecurityMode>(&config, "TransportSecurityMode.ts", &mut files)?;
    export_ts_type::<PcAccessTransportSettings>(
        &config,
        "PcAccessTransportSettings.ts",
        &mut files,
    )?;
    export_ts_type::<PcPairingCodeSnapshot>(&config, "PcPairingCodeSnapshot.ts", &mut files)?;
    export_ts_type::<PcSessionInfo>(&config, "PcSessionInfo.ts", &mut files)?;
    export_ts_type::<ContextAction>(&config, "ContextAction.ts", &mut files)?;
    export_ts_type::<ZeexError>(&config, "ZeexError.ts", &mut files)?;
    export_ts_type::<CoreCommand>(&config, "CoreCommand.ts", &mut files)?;
    export_ts_type::<CoreEvent>(&config, "CoreEvent.ts", &mut files)?;

    let mut index_lines = Vec::new();
    for file_name in files.keys() {
        if let Some(stem) = file_name.strip_suffix(".ts") {
            index_lines.push(format!("export type {{ {stem} }} from \"./{stem}\";"));
        }
    }
    files.insert(
        String::from("index.ts"),
        normalize_newlines(&index_lines.join("\n")),
    );

    Ok(files)
}

pub fn render_json_schema_files() -> Result<BTreeMap<String, String>, ContractExportError> {
    let mut files = BTreeMap::new();

    export_json_schema::<ContractVersion>("contract-version.schema.json", &mut files)?;
    export_json_schema::<SessionId>("session-id.schema.json", &mut files)?;
    export_json_schema::<TabId>("tab-id.schema.json", &mut files)?;
    export_json_schema::<TrashItemId>("trash-item-id.schema.json", &mut files)?;
    export_json_schema::<StorageEntryKind>("storage-entry-kind.schema.json", &mut files)?;
    export_json_schema::<StorageEntryMetadata>("storage-entry-metadata.schema.json", &mut files)?;
    export_json_schema::<CopyReport>("copy-report.schema.json", &mut files)?;
    export_json_schema::<MoveReport>("move-report.schema.json", &mut files)?;
    export_json_schema::<ClipboardMode>("clipboard-mode.schema.json", &mut files)?;
    export_json_schema::<SessionClipboard>("session-clipboard.schema.json", &mut files)?;
    export_json_schema::<TrashReason>("trash-reason.schema.json", &mut files)?;
    export_json_schema::<TrashItemMetadata>("trash-item-metadata.schema.json", &mut files)?;
    export_json_schema::<ConflictOperation>("conflict-operation.schema.json", &mut files)?;
    export_json_schema::<ConflictPolicy>("conflict-policy.schema.json", &mut files)?;
    export_json_schema::<ConflictResolution>("conflict-resolution.schema.json", &mut files)?;
    export_json_schema::<ConflictPrompt>("conflict-prompt.schema.json", &mut files)?;
    export_json_schema::<TransferEntryOutcome>("transfer-entry-outcome.schema.json", &mut files)?;
    export_json_schema::<RestoreEntryOutcome>("restore-entry-outcome.schema.json", &mut files)?;
    export_json_schema::<RestoreOutcome>("restore-outcome.schema.json", &mut files)?;
    export_json_schema::<ImageFormat>("image-format.schema.json", &mut files)?;
    export_json_schema::<RotationDirection>("rotation-direction.schema.json", &mut files)?;
    export_json_schema::<ExifOrientation>("exif-orientation.schema.json", &mut files)?;
    export_json_schema::<JpegRotationMode>("jpeg-rotation-mode.schema.json", &mut files)?;
    export_json_schema::<PreviewRequest>("preview-request.schema.json", &mut files)?;
    export_json_schema::<ImageMetadata>("image-metadata.schema.json", &mut files)?;
    export_json_schema::<ImagePreview>("image-preview.schema.json", &mut files)?;
    export_json_schema::<ImageChangeEvent>("image-change-event.schema.json", &mut files)?;
    export_json_schema::<ImageRotationReport>("image-rotation-report.schema.json", &mut files)?;
    export_json_schema::<LineEndingStyle>("line-ending-style.schema.json", &mut files)?;
    export_json_schema::<TextRevision>("text-revision.schema.json", &mut files)?;
    export_json_schema::<ConflictActualState>("conflict-actual-state.schema.json", &mut files)?;
    export_json_schema::<TextDocumentSaveMode>("text-document-save-mode.schema.json", &mut files)?;
    export_json_schema::<TextEditorSnapshot>("text-editor-snapshot.schema.json", &mut files)?;
    export_json_schema::<ReadOnlyTextDocument>("read-only-text-document.schema.json", &mut files)?;
    export_json_schema::<TextWindow>("text-window.schema.json", &mut files)?;
    export_json_schema::<OpenedTextDocument>("opened-text-document.schema.json", &mut files)?;
    export_json_schema::<TextSaveReport>("text-save-report.schema.json", &mut files)?;
    export_json_schema::<TransportSecurityMode>("transport-security-mode.schema.json", &mut files)?;
    export_json_schema::<PcAccessTransportSettings>(
        "pc-access-transport-settings.schema.json",
        &mut files,
    )?;
    export_json_schema::<PcPairingCodeSnapshot>(
        "pc-pairing-code-snapshot.schema.json",
        &mut files,
    )?;
    export_json_schema::<PcSessionInfo>("pc-session-info.schema.json", &mut files)?;
    export_json_schema::<ContextAction>("context-action.schema.json", &mut files)?;
    export_json_schema::<ZeexError>("zeex-error.schema.json", &mut files)?;
    export_json_schema::<CoreCommand>("core-command.schema.json", &mut files)?;
    export_json_schema::<CoreEvent>("core-event.schema.json", &mut files)?;

    let manifest = SchemaManifest {
        contract_version: ContractVersion::current(),
        schemas: files.keys().cloned().collect(),
    };
    let manifest_json = serde_json::to_string_pretty(&manifest).map_err(|source| {
        ContractExportError::JsonSchemaSerialize {
            name: String::from("manifest.json"),
            source,
        }
    })?;
    files.insert(
        String::from("manifest.json"),
        normalize_newlines(&manifest_json),
    );

    Ok(files)
}

fn write_directory_files(
    directory: &Path,
    expected: &BTreeMap<String, String>,
) -> Result<Vec<PathBuf>, ContractExportError> {
    fs::create_dir_all(directory).map_err(|source| ContractExportError::Io {
        path: directory.to_path_buf(),
        source,
    })?;

    let expected_names: BTreeSet<&str> = expected.keys().map(String::as_str).collect();
    let entries = fs::read_dir(directory).map_err(|source| ContractExportError::Io {
        path: directory.to_path_buf(),
        source,
    })?;

    for entry_result in entries {
        let entry = entry_result.map_err(|source| ContractExportError::Io {
            path: directory.to_path_buf(),
            source,
        })?;
        let entry_path = entry.path();
        if entry_path.is_file() {
            let name = entry.file_name();
            let keep = name
                .to_str()
                .is_some_and(|as_str| expected_names.contains(as_str));
            if !keep {
                fs::remove_file(&entry_path).map_err(|source| ContractExportError::Io {
                    path: entry_path,
                    source,
                })?;
            }
        }
    }

    let mut written = Vec::with_capacity(expected.len());
    for (file_name, content) in expected {
        let target_path = directory.join(file_name);
        fs::write(&target_path, content.as_bytes()).map_err(|source| ContractExportError::Io {
            path: target_path.clone(),
            source,
        })?;
        written.push(target_path);
    }

    Ok(written)
}

fn check_directory_files(
    directory: &Path,
    expected: &BTreeMap<String, String>,
    differences: &mut Vec<String>,
) -> Result<(), ContractExportError> {
    if !directory.exists() {
        differences.push(format!("missing directory: {}", directory.display()));
        return Ok(());
    }

    let mut actual_files = BTreeSet::new();
    let entries = fs::read_dir(directory).map_err(|source| ContractExportError::Io {
        path: directory.to_path_buf(),
        source,
    })?;

    for entry_result in entries {
        let entry = entry_result.map_err(|source| ContractExportError::Io {
            path: directory.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.is_file() {
            let file_name = entry.file_name().to_string_lossy().into_owned();
            actual_files.insert(file_name);
        }
    }

    for (file_name, expected_content) in expected {
        let file_path = directory.join(file_name);
        if !actual_files.remove(file_name) {
            differences.push(format!("missing generated file: {}", file_path.display()));
            continue;
        }
        let actual_raw =
            fs::read_to_string(&file_path).map_err(|source| ContractExportError::Io {
                path: file_path.clone(),
                source,
            })?;
        let actual_normalized = actual_raw.replace("\r\n", "\n");
        if actual_normalized != *expected_content {
            differences.push(format!("outdated generated file: {}", file_path.display()));
        }
    }

    for unexpected in actual_files {
        let file_path = directory.join(unexpected);
        differences.push(format!("stale generated file: {}", file_path.display()));
    }

    Ok(())
}

pub fn write_contracts(repo_root: &Path) -> Result<Vec<PathBuf>, ContractExportError> {
    let ts_files = render_typescript_files()?;
    let schema_files = render_json_schema_files()?;

    let mut written =
        write_directory_files(&repo_root.join(TYPESCRIPT_CONTRACTS_REL_DIR), &ts_files)?;
    let mut written_schemas =
        write_directory_files(&repo_root.join(JSON_SCHEMA_REL_DIR), &schema_files)?;
    written.append(&mut written_schemas);
    Ok(written)
}

pub fn check_contracts(repo_root: &Path) -> Result<(), ContractExportError> {
    let ts_files = render_typescript_files()?;
    let schema_files = render_json_schema_files()?;

    let mut differences = Vec::new();
    check_directory_files(
        &repo_root.join(TYPESCRIPT_CONTRACTS_REL_DIR),
        &ts_files,
        &mut differences,
    )?;
    check_directory_files(
        &repo_root.join(JSON_SCHEMA_REL_DIR),
        &schema_files,
        &mut differences,
    )?;

    if differences.is_empty() {
        Ok(())
    } else {
        Err(ContractExportError::DriftDetected { differences })
    }
}
