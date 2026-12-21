use std::io::{self, IsTerminal, Write};
use std::time::Duration;

use qrcodegen::{QrCode, QrCodeEcc};
use zeex_client::{Client, Endpoint, RemoteFailure};

use crate::session::{failure, read_line};

const LABEL: &str = "ZeEx CLI";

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

async fn pair_qr(
    endpoint: &Endpoint,
    display: impl FnOnce(&str) -> Result<(), RemoteFailure>,
) -> Result<Client, RemoteFailure> {
    let challenge = endpoint.create_challenge(Some(LABEL.into())).await?;
    display(&challenge.qr_payload)?;
    loop {
        if let Some(client) = endpoint.claim_challenge(&challenge).await? {
            return Ok(client);
        }
        tokio::time::sleep(Duration::from_millis(750)).await;
    }
}

pub(crate) async fn pair(endpoint: &Endpoint, qr: bool) -> Result<Client, RemoteFailure> {
    if qr {
        if !io::stderr().is_terminal() {
            return Err(failure(
                "terminal_required",
                "QR pairing needs a terminal on stderr. Use a pairing code over stdin instead.",
            ));
        }
        return pair_qr(endpoint, |payload| {
            io::stderr()
                .lock()
                .write_all(render(payload)?.as_bytes())
                .map_err(|_| failure("stderr_error", "cannot display QR code"))
        })
        .await;
    }
    let code = read_line(&mut io::stdin().lock(), 64)?.ok_or_else(|| {
        failure(
            "missing_pairing_code",
            "expected a pairing code on the first line",
        )
    })?;
    endpoint
        .pair_with_code(code.trim().to_owned(), Some(LABEL.into()))
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeex_server::auth::QrPairingPayload;
    use zeex_server::server::PcAccessServer;
    use zeex_server::transport::NetworkIdentity;

    #[test]
    fn qr_requires_phone_confirmation_before_cli_can_execute()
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
        let pin = server.leaf_sha256_fingerprint().await.ok_or("no pin")?;
        let endpoint = Endpoint::new(&format!("https://127.0.0.1:{}", addr.port()), Some(&pin))?;
        for approve in [false, true] {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let pairing = pair_qr(&endpoint, |payload| {
                let visual = render(payload)?;
                assert!(visual.contains('█') && !visual.contains(payload));
                tx.send(payload.to_owned())
                    .map_err(|_| failure("test", "no receiver"))
            });
            let phone = async {
                let qr = QrPairingPayload::parse(&rx.await?)?;
                server
                    .with_auth_mut(|auth| {
                        assert_eq!(auth.session_ids().len(), 0);
                        if approve {
                            auth.approve_qr_challenge(
                                &qr.challenge_id,
                                &qr.verification_nonce,
                                PcAccessServer::now_unix_secs(),
                            )?;
                        } else {
                            auth.reject_qr_challenge(&qr.challenge_id)?;
                        }
                        Ok::<_, Box<dyn std::error::Error>>(())
                    })
                    .await
            };
            let (result, confirmed) = tokio::time::timeout(Duration::from_secs(10), async {
                tokio::join!(pairing, phone)
            })
            .await?;
            confirmed?;
            if approve {
                let client = result?;
                client
                    .execute(&zeex_core::CoreCommand::GetContractVersion)
                    .await?;
                client.disconnect().await;
            } else {
                assert!(
                    matches!(result, Err(RemoteFailure::Transport(err)) if err.code == "pairing_rejected")
                );
            }
        }
        server.disable().await;
        Ok(())
    }
}
