use std::sync::mpsc;
use std::time::Duration;

#[cfg(windows)]
use zeex_client::discover_lan_phones;
#[cfg(test)]
use zeex_client::discover_lan_phones_at;
use zeex_client::{Client, DiscoveredPhoneEndpoint, Endpoint, RemoteFailure};

use super::Update;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransportMode {
    Https,
    TrustedHttp,
    Invalid,
}

impl TransportMode {
    pub(crate) fn detect(url: &str) -> Self {
        let trimmed = url.trim();
        if trimmed.starts_with("https://") {
            Self::Https
        } else if trimmed.starts_with("http://") {
            Self::TrustedHttp
        } else {
            Self::Invalid
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Https => "Transport: HTTPS (verified on phone)",
            Self::TrustedHttp => "Transport: Trusted HTTP (unencrypted — confirm on phone)",
            Self::Invalid => "Transport: enter https://host:port or http://host:port",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PairingFocusTarget {
    Address,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PairingValidationError {
    pub message: String,
    pub focus: PairingFocusTarget,
}

pub(crate) fn validate_manual_address(
    raw_url: &str,
) -> Result<(String, TransportMode), PairingValidationError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(PairingValidationError {
            message:
                "Enter the phone address shown in PC access (for example, https://192.168.1.42:8443)."
                    .into(),
            focus: PairingFocusTarget::Address,
        });
    }
    let transport = TransportMode::detect(trimmed);
    if transport == TransportMode::Invalid {
        return Err(PairingValidationError {
            message:
                "Address must start with https:// or http:// (for example, https://192.168.1.42:8443)."
                    .into(),
            focus: PairingFocusTarget::Address,
        });
    }
    if Endpoint::validate_url(trimmed).is_err() {
        return Err(PairingValidationError {
            message:
                "Enter a valid phone address with host and port (for example, https://192.168.1.42:8443)."
                    .into(),
            focus: PairingFocusTarget::Address,
        });
    }
    Ok((trimmed.to_owned(), transport))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PairingMethod {
    Manual,
    Qr,
}

#[derive(Debug, Clone)]
pub(crate) struct Pairing {
    pub url: String,
    pub device_name: Option<String>,
    pub expected_fingerprint: Option<String>,
    pub method: PairingMethod,
}

impl Pairing {
    pub(crate) fn with_manual(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            device_name: None,
            expected_fingerprint: None,
            method: PairingMethod::Manual,
        }
    }

    pub(crate) fn with_qr(url: impl Into<String>, device_name: Option<String>) -> Self {
        Self {
            url: url.into(),
            device_name,
            expected_fingerprint: None,
            method: PairingMethod::Qr,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_expected_fingerprint(mut self, fingerprint: impl Into<String>) -> Self {
        self.expected_fingerprint = Some(fingerprint.into());
        self
    }
}

pub(crate) struct QrDisplay {
    pub payload: String,
    pub expires_at_unix_secs: u64,
    pub transport: TransportMode,
    pub device_name: Option<String>,
    pub url: String,
}

pub(crate) struct ManualPendingDisplay {
    pub url: String,
    pub transport: TransportMode,
    pub verification_code: Option<String>,
    pub expires_at_unix_secs: u64,
}

pub(crate) struct LanDiscovery {
    pub receiver: mpsc::Receiver<Vec<DiscoveredPhoneEndpoint>>,
}

impl LanDiscovery {
    #[cfg(windows)]
    pub(crate) fn start(timeout: Duration) -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::channel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let _ = std::thread::Builder::new().spawn(move || {
            let phones = runtime
                .block_on(discover_lan_phones(timeout))
                .unwrap_or_default();
            let _ = sender.send(phones);
        })?;
        Ok(Self { receiver })
    }

    #[cfg(test)]
    pub(crate) fn start_at(
        targets: Vec<std::net::SocketAddr>,
        timeout: Duration,
    ) -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::channel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let _ = std::thread::Builder::new().spawn(move || {
            let phones = runtime
                .block_on(discover_lan_phones_at(&targets, timeout))
                .unwrap_or_default();
            let _ = sender.send(phones);
        })?;
        Ok(Self { receiver })
    }
}

fn describe_pairing_error(error: &RemoteFailure, qr: bool) -> String {
    match error {
        RemoteFailure::Transport(err) => match err.code {
            "tls_verification_failed" => {
                "Phone certificate verification failed. Retry pairing and check the code on your phone."
                    .into()
            }
            "pairing_rejected" => "Pairing request was rejected on the phone.".into(),
            "pairing_cancelled" => "Pairing request was cancelled.".into(),
            "pairing_expired" => {
                if qr {
                    "QR pairing challenge expired. Request a new QR code to continue.".into()
                } else {
                    "Pairing request expired. Request pairing again to continue.".into()
                }
            }
            "connection_failed" | "connection_timeout" => {
                "Cannot reach the phone. Check the address, transport mode, and local network."
                    .into()
            }
            _ => err.message.clone(),
        },
        RemoteFailure::Api { error, .. } => {
            if error.code.contains("certificate") {
                "Security check failed: certificate mismatch detected. Pairing was blocked.".into()
            } else if error.code.contains("expired") {
                if qr {
                    "QR pairing challenge expired. Request a new QR code.".into()
                } else {
                    "Pairing request expired. Request pairing again.".into()
                }
            } else if qr && error.code.contains("challenge") {
                "QR pairing challenge expired or was not found. Request a new QR code.".into()
            } else {
                error.message.clone()
            }
        }
        RemoteFailure::Core(err) => err.to_string(),
    }
}

pub(super) async fn connect(
    pair: Pairing,
    outgoing: &mpsc::Sender<Update>,
    stopped: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<Option<Client>, String> {
    let (raw_url, transport) = validate_manual_address(&pair.url).map_err(|err| err.message)?;
    match pair.method {
        PairingMethod::Qr => {
            let pending = tokio::select! {
                result = Endpoint::start_qr_pairing(
                    &raw_url,
                    pair.expected_fingerprint.as_deref(),
                    Some("ZeEx for Windows".into()),
                ) => result.map_err(|error| describe_pairing_error(&error, true))?,
                _ = &mut *stopped => return Ok(None),
            };
            if outgoing
                .send(Update::QrChallenge(QrDisplay {
                    payload: pending.qr_payload().to_owned(),
                    expires_at_unix_secs: pending.expires_at_unix_secs(),
                    transport,
                    device_name: pair.device_name,
                    url: raw_url,
                }))
                .is_err()
            {
                let _ = tokio::time::timeout(Duration::from_millis(500), pending.cancel()).await;
                return Ok(None);
            }
            loop {
                let claim = tokio::select! {
                    result = pending.claim() => {
                        result.map_err(|error| describe_pairing_error(&error, true))?
                    }
                    _ = &mut *stopped => {
                        let _ = tokio::time::timeout(Duration::from_millis(500), pending.cancel()).await;
                        return Ok(None);
                    }
                };
                if let Some(client) = claim {
                    return Ok(Some(client));
                }
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(350)) => {}
                    _ = &mut *stopped => {
                        let _ = tokio::time::timeout(Duration::from_millis(500), pending.cancel()).await;
                        return Ok(None);
                    }
                }
            }
        }
        PairingMethod::Manual => {
            let pending = tokio::select! {
                result = Endpoint::start_manual_pairing(
                    &raw_url,
                    pair.expected_fingerprint.as_deref(),
                    Some("ZeEx for Windows".into()),
                ) => result.map_err(|error| describe_pairing_error(&error, false))?,
                _ = &mut *stopped => return Ok(None),
            };
            if outgoing
                .send(Update::ManualPending(ManualPendingDisplay {
                    url: raw_url,
                    transport,
                    verification_code: pending.verification_code().map(str::to_owned),
                    expires_at_unix_secs: pending.expires_at_unix_secs(),
                }))
                .is_err()
            {
                let _ = tokio::time::timeout(Duration::from_millis(500), pending.cancel()).await;
                return Ok(None);
            }
            loop {
                let claim = tokio::select! {
                    result = pending.claim() => {
                        result.map_err(|error| describe_pairing_error(&error, false))?
                    }
                    _ = &mut *stopped => {
                        let _ = tokio::time::timeout(Duration::from_millis(500), pending.cancel()).await;
                        return Ok(None);
                    }
                };
                if let Some(client) = claim {
                    return Ok(Some(client));
                }
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(350)) => {}
                    _ = &mut *stopped => {
                        let _ = tokio::time::timeout(Duration::from_millis(500), pending.cancel()).await;
                        return Ok(None);
                    }
                }
            }
        }
    }
}
