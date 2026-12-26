use std::collections::BTreeMap;

use schemars::schema_for;
use serde_json::{Value, json};

use crate::{
    ApiEnvelope, ApiErrorResponse, CancelPairingChallengeRequest, ClaimPairingChallengeRequest,
    ContractVersion, CreatePairingChallengeRequest, DiscoveredPhoneEndpoint, HealthSnapshot,
    IssueDownloadTokenRequest, IssuedDownloadToken, PAIRING_CANCEL_PATH, PAIRING_CHALLENGE_PATH,
    PAIRING_CLAIM_PATH, PAIRING_REVEAL_PATH, PairingCancelOutcome, PairingChallengeCreated,
    PairingChallengeRevealed, PairingClaimOutcome, PcSessionSummary, RevealPairingChallengeRequest,
    SessionUpdate, WS_EVENTS_HEADER, WS_EVENTS_VERSION, WsClientMessage, WsServerMessage,
};

fn protocol_manifest(schemas: &[&'static str]) -> Value {
    json!({
        "contractVersion": ContractVersion::current(),
        "pairing": {
            "challenge": PAIRING_CHALLENGE_PATH,
            "reveal": PAIRING_REVEAL_PATH,
            "claim": PAIRING_CLAIM_PATH,
            "cancel": PAIRING_CANCEL_PATH,
            "lanDiscovery": {
                "serviceType": crate::ZEEX_SERVICE_TYPE,
                "mdnsPort": crate::MDNS_PORT,
                "udpPort": crate::ZEEX_DISCOVERY_PORT
            }
        },
        "fileUpload": {
            "method": "POST", "path": crate::FILE_UPLOAD_PATH, "contentType": crate::FILE_UPLOAD_MEDIA_TYPE,
            "body": "One UTF-8 JSON line (file-upload.schema.json), LF, then exactly sizeBytes raw bytes",
            "maxMetadataBytes": crate::MAX_UPLOAD_METADATA_BYTES,
            "contentLengthRequired": true
        },
        "folderUpload": {
            "method": "POST", "path": crate::FOLDER_UPLOAD_PATH, "contentType": crate::FOLDER_UPLOAD_MEDIA_TYPE,
            "body": "One UTF-8 JSON line (file-upload.schema.json) and LF. sizeBytes counts all subsequent bytes. Each entry is one UTF-8 JSON line (folder-upload-entry.schema.json) and LF, followed for files by exactly sizeBytes raw bytes. Parents precede children.",
            "conflict": "One destination folder. Overwrite moves the entire previous folder to Trash.",
            "maxMetadataBytes": crate::MAX_UPLOAD_METADATA_BYTES,
            "maxPlanBytes": zeex_core::fs::MAX_FOLDER_PLAN_BYTES,
            "contentLengthRequired": true
        },
        "fileDownload": {
            "method": "GET", "path": crate::FILE_DOWNLOAD_PATH, "tokenHeader": crate::DOWNLOAD_TOKEN_HEADER_NAME,
            "range": "one byte range per fresh token"
        },
        "folderDownload": {
            "method": "GET", "path": crate::FOLDER_DOWNLOAD_PATH, "tokenHeader": crate::DOWNLOAD_TOKEN_HEADER_NAME,
            "contentType": "application/zip", "format": "Stored ZIP of directory contents with UTF-8 paths and ZIP64 when needed",
            "range": "unsupported, restart with a fresh directory token",
            "maxPlanBytes": zeex_core::fs::MAX_FOLDER_PLAN_BYTES
        },
        "webSocketEvents": {"header": WS_EVENTS_HEADER, "version": WS_EVENTS_VERSION},
        "drainSessionEvents": {"otherSessionOrigin": crate::OTHER_SESSION_ORIGIN},
        "schemas": schemas,
        "commandRequest": "core-command.schema.json",
        "commandResponseData": "core-event.schema.json",
        "commandErrorData": "zeex-error.schema.json",
    })
}

pub fn render_protocol_schemas() -> serde_json::Result<BTreeMap<&'static str, String>> {
    let mut files = BTreeMap::new();
    for (name, schema) in [
        ("api-envelope.schema.json", schema_for!(ApiEnvelope<Value>)),
        ("file-upload.schema.json", schema_for!(crate::FileUpload)),
        (
            "folder-upload-entry.schema.json",
            schema_for!(crate::FolderUploadEntry),
        ),
        (
            "file-upload-response.schema.json",
            schema_for!(ApiEnvelope<zeex_core::UploadOutcome>),
        ),
        (
            "api-error.schema.json",
            schema_for!(ApiEnvelope<ApiErrorResponse>),
        ),
        (
            "health-response.schema.json",
            schema_for!(ApiEnvelope<HealthSnapshot>),
        ),
        (
            "session-status-response.schema.json",
            schema_for!(ApiEnvelope<PcSessionSummary>),
        ),
        (
            "discovered-phone-endpoint.schema.json",
            schema_for!(DiscoveredPhoneEndpoint),
        ),
        (
            "pairing-challenge-request.schema.json",
            schema_for!(CreatePairingChallengeRequest),
        ),
        (
            "pairing-challenge-response.schema.json",
            schema_for!(ApiEnvelope<PairingChallengeCreated>),
        ),
        (
            "pairing-reveal-request.schema.json",
            schema_for!(RevealPairingChallengeRequest),
        ),
        (
            "pairing-reveal-response.schema.json",
            schema_for!(ApiEnvelope<PairingChallengeRevealed>),
        ),
        (
            "pairing-claim-request.schema.json",
            schema_for!(ClaimPairingChallengeRequest),
        ),
        (
            "pairing-claim-response.schema.json",
            schema_for!(ApiEnvelope<PairingClaimOutcome>),
        ),
        (
            "pairing-cancel-request.schema.json",
            schema_for!(CancelPairingChallengeRequest),
        ),
        (
            "pairing-cancel-response.schema.json",
            schema_for!(ApiEnvelope<PairingCancelOutcome>),
        ),
        (
            "download-token-request.schema.json",
            schema_for!(IssueDownloadTokenRequest),
        ),
        (
            "download-token-response.schema.json",
            schema_for!(ApiEnvelope<IssuedDownloadToken>),
        ),
        (
            "ws-client-message.schema.json",
            schema_for!(WsClientMessage),
        ),
        (
            "ws-server-message.schema.json",
            schema_for!(WsServerMessage),
        ),
        ("session-update.schema.json", schema_for!(SessionUpdate)),
    ] {
        files.insert(
            name,
            format!("{}\n", serde_json::to_string_pretty(&schema)?),
        );
    }
    let names: Vec<&'static str> = files.keys().copied().collect();
    let manifest = protocol_manifest(&names);
    files.insert(
        "protocol-manifest.json",
        format!("{}\n", serde_json::to_string_pretty(&manifest)?),
    );
    Ok(files)
}
