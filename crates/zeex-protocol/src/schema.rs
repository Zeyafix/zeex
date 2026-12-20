use std::collections::BTreeMap;

use schemars::schema_for;
use serde_json::{Value, json};

use crate::{
    ApiEnvelope, ApiErrorResponse, ClaimQrChallengeRequest, ContractVersion,
    CreateQrChallengeRequest, ExchangePairingCodeRequest, HealthSnapshot,
    IssueDownloadTokenRequest, IssuedDownloadToken, IssuedPcSession, PcSessionSummary,
    QrChallengeCreated, QrClaimOutcome, SessionUpdate, WS_EVENTS_HEADER, WS_EVENTS_VERSION,
    WsClientMessage, WsServerMessage,
};

pub fn render_protocol_schemas() -> serde_json::Result<BTreeMap<&'static str, String>> {
    let mut files = BTreeMap::new();
    for (name, schema) in [
        ("api-envelope.schema.json", schema_for!(ApiEnvelope<Value>)),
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
            "qr-challenge-request.schema.json",
            schema_for!(CreateQrChallengeRequest),
        ),
        (
            "qr-challenge-response.schema.json",
            schema_for!(ApiEnvelope<QrChallengeCreated>),
        ),
        (
            "qr-claim-request.schema.json",
            schema_for!(ClaimQrChallengeRequest),
        ),
        (
            "qr-claim-response.schema.json",
            schema_for!(ApiEnvelope<QrClaimOutcome>),
        ),
        (
            "code-exchange-request.schema.json",
            schema_for!(ExchangePairingCodeRequest),
        ),
        (
            "code-exchange-response.schema.json",
            schema_for!(ApiEnvelope<IssuedPcSession>),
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
    let manifest = json!({
        "contractVersion": ContractVersion::current(),
        "webSocketEvents": {"header": WS_EVENTS_HEADER, "version": WS_EVENTS_VERSION},
        "schemas": files.keys().collect::<Vec<_>>(),
        "commandRequest": "core-command.schema.json",
        "commandResponseData": "core-event.schema.json",
        "commandErrorData": "zeex-error.schema.json",
    });
    files.insert(
        "protocol-manifest.json",
        format!("{}\n", serde_json::to_string_pretty(&manifest)?),
    );
    Ok(files)
}
