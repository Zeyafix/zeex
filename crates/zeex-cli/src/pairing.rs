use std::io::{self, IsTerminal, Write};
use std::time::Duration;

use qrcodegen::{QrCode, QrCodeEcc};
use zeex_client::{Client, Endpoint, PendingManualPairing, PendingQrPairing, RemoteFailure};
use zeex_core::TransportSecurityMode;
use zeex_protocol::ApiEnvelope;

use crate::session::failure;

const LABEL: &str = "ZeEx CLI";
const CLAIM_POLL_INITIAL: Duration = Duration::from_millis(25);
const CLAIM_POLL_MAX: Duration = Duration::from_millis(250);

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct PairingPendingEvent<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    method: &'static str,
    server_url: &'a str,
    transport_mode: TransportSecurityMode,
    challenge_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    verification_code: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    qr_payload: Option<&'a str>,
    expires_at_unix_secs: u64,
}

fn render(payload: &str) -> Result<String, RemoteFailure> {
    let code = QrCode::encode_text(payload, QrCodeEcc::Medium)
        .map_err(|_| failure("invalid_qr", "cannot encode pairing challenge"))?;
    let mut output = String::new();
    let extent = -4..code.size() + 4;
    for y in extent.clone().step_by(2) {
        output.push_str("\x1b[30;107m");
        for x in extent.clone() {
            output.push(match (code.get_module(x, y), code.get_module(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        output.push_str("\x1b[0m\n");
    }
    Ok(output)
}

fn write_stderr_line(text: &str) -> Result<(), RemoteFailure> {
    let mut err = io::stderr().lock();
    err.write_all(text.as_bytes())
        .and_then(|()| err.write_all(b"\n"))
        .and_then(|()| err.flush())
        .map_err(|_| failure("stderr_error", "cannot write pairing prompt to stderr"))
}

fn emit_json_pending(event: &PairingPendingEvent<'_>) -> Result<(), RemoteFailure> {
    let line = serde_json::to_string(&ApiEnvelope::new(event))
        .map_err(|_| failure("serialization_failed", "cannot serialize pairing prompt"))?;
    write_stderr_line(&line)
}

async fn pair_qr(
    server_url: &str,
    expected_fingerprint: Option<&str>,
    display: impl FnOnce(&PendingQrPairing) -> Result<(), RemoteFailure>,
) -> Result<Client, RemoteFailure> {
    let pending =
        Endpoint::start_qr_pairing(server_url, expected_fingerprint, Some(LABEL.into())).await?;
    display(&pending)?;
    let mut poll_delay = CLAIM_POLL_INITIAL;
    loop {
        if let Some(client) = pending.claim().await? {
            return Ok(client);
        }
        tokio::time::sleep(poll_delay).await;
        poll_delay = (poll_delay * 2).min(CLAIM_POLL_MAX);
    }
}

async fn pair_manual(
    server_url: &str,
    expected_fingerprint: Option<&str>,
    display: impl FnOnce(&PendingManualPairing) -> Result<(), RemoteFailure>,
) -> Result<Client, RemoteFailure> {
    let pending =
        Endpoint::start_manual_pairing(server_url, expected_fingerprint, Some(LABEL.into()))
            .await?;
    display(&pending)?;
    let mut poll_delay = CLAIM_POLL_INITIAL;
    loop {
        if let Some(client) = pending.claim().await? {
            return Ok(client);
        }
        tokio::time::sleep(poll_delay).await;
        poll_delay = (poll_delay * 2).min(CLAIM_POLL_MAX);
    }
}

pub(crate) async fn pair(
    server_url: &str,
    expected_fingerprint: Option<&str>,
    qr: bool,
    json_mode: bool,
) -> Result<Client, RemoteFailure> {
    if qr {
        if !json_mode && !io::stderr().is_terminal() {
            return Err(failure(
                "terminal_required",
                "QR pairing needs a terminal on stderr, or pass --json to receive qrPayload.",
            ));
        }
        return pair_qr(server_url, expected_fingerprint, |pending| {
            if json_mode {
                emit_json_pending(&PairingPendingEvent {
                    kind: "pairing_pending",
                    method: "qr",
                    server_url,
                    transport_mode: pending.transport_mode(),
                    challenge_id: pending.challenge_id(),
                    verification_code: None,
                    qr_payload: Some(pending.qr_payload()),
                    expires_at_unix_secs: pending.expires_at_unix_secs(),
                })
            } else {
                let qr_block = render(pending.qr_payload())?;
                write_stderr_line(&format!(
                    "{qr_block}Scan this QR code in ZeEx on your phone to approve pairing."
                ))
            }
        })
        .await;
    }
    pair_manual(server_url, expected_fingerprint, |pending| {
        if json_mode {
            emit_json_pending(&PairingPendingEvent {
                kind: "pairing_pending",
                method: "manual",
                server_url,
                transport_mode: pending.transport_mode(),
                challenge_id: pending.challenge_id(),
                verification_code: pending.verification_code(),
                qr_payload: None,
                expires_at_unix_secs: pending.expires_at_unix_secs(),
            })
        } else if let Some(code) = pending.verification_code() {
            write_stderr_line(&format!(
                "Pairing request sent to {server_url}\nVerification code: {code}\nCheck that this 6-digit code matches your phone and tap Approve."
            ))
        } else {
            write_stderr_line(&format!(
                "Trusted HTTP pairing request sent to {server_url} (unencrypted local network).\nApprove the request on your phone to connect."
            ))
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::render;

    #[test]
    fn qr_render_encodes_ansi_half_blocks_without_raw_payload_text()
    -> Result<(), Box<dyn std::error::Error>> {
        let payload = "zeex://pair?v=2&c=test-challenge&n=123456&fp=0123456789abcdef";
        let visual = render(payload)?;
        assert!(visual.contains('█'));
        assert!(!visual.contains(payload));
        assert!(!visual.contains("test-challenge"));
        Ok(())
    }
}
