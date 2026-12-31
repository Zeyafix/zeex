use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use schemars::{JsonSchema, schema_for};
use serde::Serialize;
use thiserror::Error;

use crate::contracts::{
    ConflictPolicy, ConflictResolution, ContextAction, ContractVersion, CoreCommand, CoreEvent,
    PcAccessTransportSettings, PcSessionInfo, PendingPcPairingInfo, SessionId, StorageEntryKind,
    TabId, TransportSecurityMode, ZeexError,
};
use crate::contracts::{DirectoryPage, DirectoryRange, SessionAction};
use crate::fs::{
    AudioDetails, CopyReport, DirectoryChildCounts, DirectoryEntryDetails, ImageDimensions,
    MoveReport, PathProtection, StorageEntryMetadata, StorageVolumeInfo, VideoDetails, VolumeId,
};
use crate::image::{
    EntryThumbnail, ExifOrientation, ImageAnimation, ImageAnimationFrame, ImageChangeEvent,
    ImageFormat, ImageMetadata, ImageNavigationDirection, ImagePreview, ImageRotationReport,
    ImageSiblings, JpegRotationMode, PreviewRequest, RotationDirection, ThumbnailDiskCacheSettings,
    ThumbnailDiskCacheStatus, ThumbnailMediaKind,
};
use crate::session::{
    BackActionOutcome, BreadcrumbSegment, ClientKind, ClipboardMode, ClosedTabRecord,
    FolderContextAction, FsChangeEvent, FsChangeKind, NavigateUpOutcome, SelectionContextAction,
    SelectionState, SessionClipboard, SessionContextActions, SessionEvent, SessionSnapshot,
    TabActiveView, TabSnapshot,
};
use crate::text::{
    ConflictActualState, LineEndingStyle, OpenedTextDocument, ReadOnlyTextDocument,
    TextDocumentSaveMode, TextEditorSnapshot, TextRevision, TextSaveReport, TextSearchMatch,
    TextSearchResult, TextSearchScope, TextSearchTarget, TextWindow,
};
use crate::transfer::{TransferProgress, TransferSource, TransferStatus};
use crate::trash::{
    ConflictOperation, ConflictPrompt, RestoreEntryOutcome, RestoreOutcome, TransferEntryOutcome,
    TrashItemId, TrashItemMetadata, TrashReason,
};

pub const JSON_SCHEMA_REL_DIR: &str = "contracts/schema";

#[derive(Debug, Error)]
pub enum ContractExportError {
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

fn export_media_text_and_transport_schemas(
    files: &mut BTreeMap<String, String>,
) -> Result<(), ContractExportError> {
    export_json_schema::<ImageFormat>("image-format.schema.json", files)?;
    export_json_schema::<ImageNavigationDirection>(
        "image-navigation-direction.schema.json",
        files,
    )?;
    export_json_schema::<ImageSiblings>("image-siblings.schema.json", files)?;
    export_json_schema::<RotationDirection>("rotation-direction.schema.json", files)?;
    export_json_schema::<ExifOrientation>("exif-orientation.schema.json", files)?;
    export_json_schema::<JpegRotationMode>("jpeg-rotation-mode.schema.json", files)?;
    export_json_schema::<PreviewRequest>("preview-request.schema.json", files)?;
    export_json_schema::<ImageMetadata>("image-metadata.schema.json", files)?;
    export_json_schema::<ImagePreview>("image-preview.schema.json", files)?;
    export_json_schema::<ThumbnailMediaKind>("thumbnail-media-kind.schema.json", files)?;
    export_json_schema::<EntryThumbnail>("entry-thumbnail.schema.json", files)?;
    export_json_schema::<ThumbnailDiskCacheSettings>(
        "thumbnail-disk-cache-settings.schema.json",
        files,
    )?;
    export_json_schema::<ThumbnailDiskCacheStatus>(
        "thumbnail-disk-cache-status.schema.json",
        files,
    )?;
    export_json_schema::<ImageAnimationFrame>("image-animation-frame.schema.json", files)?;
    export_json_schema::<ImageAnimation>("image-animation.schema.json", files)?;
    export_json_schema::<ImageChangeEvent>("image-change-event.schema.json", files)?;
    export_json_schema::<ImageRotationReport>("image-rotation-report.schema.json", files)?;
    export_json_schema::<LineEndingStyle>("line-ending-style.schema.json", files)?;
    export_json_schema::<TextRevision>("text-revision.schema.json", files)?;
    export_json_schema::<ConflictActualState>("conflict-actual-state.schema.json", files)?;
    export_json_schema::<TextDocumentSaveMode>("text-document-save-mode.schema.json", files)?;
    export_json_schema::<TextEditorSnapshot>("text-editor-snapshot.schema.json", files)?;
    export_json_schema::<ReadOnlyTextDocument>("read-only-text-document.schema.json", files)?;
    export_json_schema::<TextWindow>("text-window.schema.json", files)?;
    export_json_schema::<OpenedTextDocument>("opened-text-document.schema.json", files)?;
    export_json_schema::<TextSaveReport>("text-save-report.schema.json", files)?;
    export_json_schema::<TextSearchMatch>("text-search-match.schema.json", files)?;
    export_json_schema::<TextSearchTarget>("text-search-target.schema.json", files)?;
    export_json_schema::<TextSearchScope>("text-search-scope.schema.json", files)?;
    export_json_schema::<TextSearchResult>("text-search-result.schema.json", files)?;
    export_json_schema::<TransportSecurityMode>("transport-security-mode.schema.json", files)?;
    export_json_schema::<PcAccessTransportSettings>(
        "pc-access-transport-settings.schema.json",
        files,
    )?;
    export_json_schema::<PendingPcPairingInfo>("pending-pc-pairing-info.schema.json", files)?;
    export_json_schema::<PcSessionInfo>("pc-session-info.schema.json", files)?;
    export_json_schema::<ContextAction>("context-action.schema.json", files)?;
    export_json_schema::<ZeexError>("zeex-error.schema.json", files)?;
    export_json_schema::<CoreCommand>("core-command.schema.json", files)?;
    export_json_schema::<CoreEvent>("core-event.schema.json", files)?;
    Ok(())
}

pub fn render_json_schema_files() -> Result<BTreeMap<String, String>, ContractExportError> {
    let mut files = BTreeMap::new();

    export_json_schema::<ContractVersion>("contract-version.schema.json", &mut files)?;
    export_json_schema::<SessionId>("session-id.schema.json", &mut files)?;
    export_json_schema::<TabId>("tab-id.schema.json", &mut files)?;
    export_json_schema::<VolumeId>("volume-id.schema.json", &mut files)?;
    export_json_schema::<StorageVolumeInfo>("storage-volume-info.schema.json", &mut files)?;
    export_json_schema::<TrashItemId>("trash-item-id.schema.json", &mut files)?;
    export_json_schema::<StorageEntryKind>("storage-entry-kind.schema.json", &mut files)?;
    export_json_schema::<PathProtection>("path-protection.schema.json", &mut files)?;
    export_json_schema::<StorageEntryMetadata>("storage-entry-metadata.schema.json", &mut files)?;
    export_json_schema::<DirectoryRange>("directory-range.schema.json", &mut files)?;
    export_json_schema::<DirectoryPage>("directory-page.schema.json", &mut files)?;
    export_json_schema::<ImageDimensions>("image-dimensions.schema.json", &mut files)?;
    export_json_schema::<VideoDetails>("video-details.schema.json", &mut files)?;
    export_json_schema::<AudioDetails>("audio-details.schema.json", &mut files)?;
    export_json_schema::<DirectoryChildCounts>("directory-child-counts.schema.json", &mut files)?;
    export_json_schema::<DirectoryEntryDetails>("directory-entry-details.schema.json", &mut files)?;
    export_json_schema::<CopyReport>("copy-report.schema.json", &mut files)?;
    export_json_schema::<MoveReport>("move-report.schema.json", &mut files)?;
    export_json_schema::<ClipboardMode>("clipboard-mode.schema.json", &mut files)?;
    export_json_schema::<SessionClipboard>("session-clipboard.schema.json", &mut files)?;
    export_json_schema::<ClientKind>("client-kind.schema.json", &mut files)?;
    export_json_schema::<BreadcrumbSegment>("breadcrumb-segment.schema.json", &mut files)?;
    export_json_schema::<SelectionState>("selection-state.schema.json", &mut files)?;
    export_json_schema::<FolderContextAction>("folder-context-action.schema.json", &mut files)?;
    export_json_schema::<SelectionContextAction>(
        "selection-context-action.schema.json",
        &mut files,
    )?;
    export_json_schema::<SessionContextActions>("session-context-actions.schema.json", &mut files)?;
    export_json_schema::<ClosedTabRecord>("closed-tab-record.schema.json", &mut files)?;
    export_json_schema::<TabActiveView>("tab-active-view.schema.json", &mut files)?;
    export_json_schema::<TabSnapshot>("tab-snapshot.schema.json", &mut files)?;
    export_json_schema::<SessionSnapshot>("session-snapshot.schema.json", &mut files)?;
    export_json_schema::<NavigateUpOutcome>("navigate-up-outcome.schema.json", &mut files)?;
    export_json_schema::<BackActionOutcome>("back-action-outcome.schema.json", &mut files)?;
    export_json_schema::<FsChangeKind>("fs-change-kind.schema.json", &mut files)?;
    export_json_schema::<FsChangeEvent>("fs-change-event.schema.json", &mut files)?;
    export_json_schema::<SessionEvent>("session-event.schema.json", &mut files)?;
    export_json_schema::<SessionAction>("session-action.schema.json", &mut files)?;
    export_json_schema::<TrashReason>("trash-reason.schema.json", &mut files)?;
    export_json_schema::<TrashItemMetadata>("trash-item-metadata.schema.json", &mut files)?;
    export_json_schema::<ConflictOperation>("conflict-operation.schema.json", &mut files)?;
    export_json_schema::<ConflictPolicy>("conflict-policy.schema.json", &mut files)?;
    export_json_schema::<ConflictResolution>("conflict-resolution.schema.json", &mut files)?;
    export_json_schema::<ConflictPrompt>("conflict-prompt.schema.json", &mut files)?;
    export_json_schema::<TransferEntryOutcome>("transfer-entry-outcome.schema.json", &mut files)?;
    export_json_schema::<TransferStatus>("transfer-status.schema.json", &mut files)?;
    export_json_schema::<TransferProgress>("transfer-progress.schema.json", &mut files)?;
    export_json_schema::<TransferSource>("transfer-source.schema.json", &mut files)?;
    export_json_schema::<RestoreEntryOutcome>("restore-entry-outcome.schema.json", &mut files)?;
    export_json_schema::<RestoreOutcome>("restore-outcome.schema.json", &mut files)?;
    export_media_text_and_transport_schemas(&mut files)?;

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
    let schema_files = render_json_schema_files()?;

    write_directory_files(&repo_root.join(JSON_SCHEMA_REL_DIR), &schema_files)
}

pub fn check_contracts(repo_root: &Path) -> Result<(), ContractExportError> {
    let schema_files = render_json_schema_files()?;

    let mut differences = Vec::new();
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
