use std::io::{self, IsTerminal, Write};
use std::time::Duration;

use qrcodegen::{QrCode, QrCodeEcc};
use zeex_client::{Client, Endpoint, PendingManualPairing, PendingQrPairing, RemoteFailure};
use zeex_core::TransportSecurityMode;
use zeex_protocol::ApiEnvelope;

use crate::session::failure;

const LABEL: &str = "ZeEx CLI";
const CLAIM_POLL_INTERVAL: Duration = Duration::from_millis(250);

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
    loop {
        if let Some(client) = pending.claim().await? {
            return Ok(client);
        }
        tokio::time::sleep(CLAIM_POLL_INTERVAL).await;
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
    loop {
        if let Some(client) = pending.claim().await? {
            return Ok(client);
        }
        tokio::time::sleep(CLAIM_POLL_INTERVAL).await;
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
    use super::*;
    use zeex_core::{CoreCommand, CoreEvent, SessionId};
    use zeex_server::auth::QrPairingPayload;
    use zeex_server::server::PcAccessServer;
    use zeex_server::transport::NetworkIdentity;

    #[test]
    fn qr_and_manual_sas_require_phone_confirmation_before_cli_can_execute()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = if cfg!(target_os = "android") {
            std::path::PathBuf::from("temp")
        } else {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../temp")
        };
        let root = temp.join(format!(
            "cli-qr-{}-{}",
            std::process::id(),
            PcAccessServer::now_unix_secs()
        ));
        std::fs::create_dir_all(root.parent().ok_or("missing temp")?)?;
        std::fs::create_dir(&root)?;
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(verify_pairing(&root));
        std::fs::remove_dir_all(root)?;
        result
    }

    async fn verify_qr_flows(
        server: &PcAccessServer,
        url: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let phone_id = SessionId::new("android-phone")?;
        for approve in [false, true] {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let pairing = pair_qr(url, None, |pending| {
                let payload = pending.qr_payload();
                let visual = render(payload)?;
                assert!(visual.contains('█') && !visual.contains(payload));
                tx.send(payload.to_owned())
                    .map_err(|_| failure("test", "no receiver"))
            });
            let phone = async {
                let qr = QrPairingPayload::parse(&rx.await?)?;
                assert!(qr.cert_sha256.is_some());
                assert_eq!(server.with_auth(|auth| auth.session_ids().len()).await, 0);
                if approve {
                    server
                        .execute_phone_command(CoreCommand::ApprovePcPairing {
                            session_id: phone_id.clone(),
                            challenge_id: qr.challenge_id,
                            verification_nonce: Some(qr.verification_nonce),
                            observed_cert_sha256: qr.cert_sha256,
                            client_label: None,
                        })
                        .await?;
                } else {
                    server
                        .execute_phone_command(CoreCommand::RejectPcPairing {
                            session_id: phone_id.clone(),
                            challenge_id: qr.challenge_id,
                        })
                        .await?;
                }
                Ok::<_, Box<dyn std::error::Error>>(())
            };
            let (result, confirmed) = tokio::time::timeout(Duration::from_secs(10), async {
                tokio::join!(pairing, phone)
            })
            .await?;
            confirmed?;
            if approve {
                let client = result?;
                client.execute(&CoreCommand::GetContractVersion).await?;
                client.disconnect().await;
            } else {
                assert!(
                    matches!(result, Err(RemoteFailure::Transport(err)) if err.code == "pairing_rejected")
                );
            }
        }
        Ok(())
    }

    async fn verify_manual_flows(
        server: &PcAccessServer,
        url: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let phone_id = SessionId::new("android-phone")?;
        for approve in [false, true] {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let pairing = pair_manual(url, None, |pending| {
                tx.send((
                    pending.challenge_id().to_owned(),
                    pending.verification_code().map(str::to_owned),
                ))
                .map_err(|_| failure("test", "no receiver"))
            });
            let phone = async {
                let (challenge_id, cli_code) = rx.await?;
                let CoreEvent::PendingPcPairingsListed { requests, .. } = server
                    .execute_phone_command(CoreCommand::ListPendingPcPairings {
                        session_id: phone_id.clone(),
                    })
                    .await?
                else {
                    return Err("missing pending list".into());
                };
                let matching = requests
                    .iter()
                    .find(|item| item.challenge_id == challenge_id)
                    .ok_or("missing pending manual pairing on phone")?;
                assert!(matching.verification_code.is_some());
                assert_eq!(matching.verification_code, cli_code);
                if approve {
                    server
                        .execute_phone_command(CoreCommand::ApprovePcPairing {
                            session_id: phone_id.clone(),
                            challenge_id,
                            verification_nonce: None,
                            observed_cert_sha256: None,
                            client_label: None,
                        })
                        .await?;
                } else {
                    server
                        .execute_phone_command(CoreCommand::RejectPcPairing {
                            session_id: phone_id.clone(),
                            challenge_id,
                        })
                        .await?;
                }
                Ok::<_, Box<dyn std::error::Error>>(())
            };
            let (result, confirmed) = tokio::time::timeout(Duration::from_secs(10), async {
                tokio::join!(pairing, phone)
            })
            .await?;
            confirmed?;
            if approve {
                let client = result?;
                client.execute(&CoreCommand::GetContractVersion).await?;
                client.disconnect().await;
            } else {
                assert!(
                    matches!(result, Err(RemoteFailure::Transport(err)) if err.code == "pairing_rejected")
                );
            }
        }
        Ok(())
    }

    async fn verify_pairing(root: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
        let storage = root.join("storage");
        std::fs::create_dir(&storage)?;
        let server = PcAccessServer::with_state_and_storage_dir(root.join("state"), storage)?;
        server
            .enable_with_ephemeral_port(NetworkIdentity::new(
                "wifi:qr",
                vec!["192.168.8.11".parse()?],
            )?)
            .await?;
        let addr = server.local_addr().await.ok_or("no listener")?;
        let url = format!("https://127.0.0.1:{}", addr.port());
        verify_qr_flows(&server, &url).await?;
        verify_manual_flows(&server, &url).await?;
        server.disable().await;
        Ok(())
    }
}
