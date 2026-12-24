use std::sync::mpsc;
use std::time::Duration;
use tokio::sync::mpsc::{Receiver, Sender};
use zeex_client::{Client, Endpoint, RemoteFailure};
use zeex_core::{CoreCommand, CoreEvent, SessionAction, SessionSnapshot};
use zeex_ui::{
    AcceptOutcome, FolderWindow, Navigation, NavigationAction, PendingRequest, RecoveryAction,
    VirtualFolder,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TransportMode {
    Https,
    TrustedHttp,
    Invalid,
}

impl TransportMode {
    pub(super) fn detect(url: &str) -> Self {
        let trimmed = url.trim();
        if trimmed.starts_with("https://") {
            Self::Https
        } else if trimmed.starts_with("http://") {
            Self::TrustedHttp
        } else {
            Self::Invalid
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Https => "Transport: HTTPS (pinned SHA-256 certificate)",
            Self::TrustedHttp => "Transport: Trusted HTTP (unencrypted — requires phone override)",
            Self::Invalid => "Transport: enter https://host:port or http://host:port",
        }
    }
}

pub(super) enum PairingMethod {
    Code(String),
    Qr,
}

pub(super) struct Pairing {
    pub url: String,
    pub fingerprint: String,
    pub method: PairingMethod,
}

impl Pairing {
    pub(super) fn with_code(
        url: impl Into<String>,
        fingerprint: impl Into<String>,
        code: impl Into<String>,
    ) -> Self {
        Self {
            url: url.into(),
            fingerprint: fingerprint.into(),
            method: PairingMethod::Code(code.into()),
        }
    }

    pub(super) fn with_qr(url: impl Into<String>, fingerprint: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            fingerprint: fingerprint.into(),
            method: PairingMethod::Qr,
        }
    }
}

pub(super) struct QrDisplay {
    pub payload: String,
    pub expires_at_unix_secs: u64,
    pub transport: TransportMode,
}

pub(super) enum Input {
    Scroll(u32, u32),
    Action(SessionAction),
    Navigate(NavigationAction, u32),
}

pub(super) struct FolderUpdate {
    pub window: FolderWindow,
    pub navigation: Navigation,
    pub first: u32,
    pub scroll_to: Option<u32>,
    pub revision_changed: bool,
}

pub(super) enum Update {
    QrChallenge(QrDisplay),
    Folder(Box<FolderUpdate>),
    Rejected,
    Ended(String),
}

pub(super) struct Connection {
    pub input: Sender<Input>,
    pub updates: mpsc::Receiver<Update>,
    stop: tokio::sync::oneshot::Sender<()>,
    worker: std::thread::JoinHandle<()>,
}

impl Connection {
    pub(super) fn start(pair: Pairing) -> std::io::Result<Self> {
        let (input, mut incoming) = tokio::sync::mpsc::channel(64);
        let (outgoing, updates) = mpsc::channel();
        let (stop, mut stopped) = tokio::sync::oneshot::channel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let worker = std::thread::Builder::new().spawn(move || {
            let result = runtime.block_on(async {
                let Some(client) = connect(pair, &outgoing, &mut stopped).await? else {
                    return Ok(());
                };
                let result = tokio::select! {
                    value = browse(&client, &mut incoming, &outgoing) => value,
                    _ = &mut stopped => Ok(()),
                };
                client.disconnect().await;
                result
            });
            let message = result
                .err()
                .unwrap_or_else(|| "Disconnected. Pair again to reconnect.".to_owned());
            let _ = outgoing.send(Update::Ended(message));
        })?;
        Ok(Self {
            input,
            updates,
            stop,
            worker,
        })
    }

    pub(super) fn close(self) {
        let _ = self.stop.send(());
        let _ = self.worker.join();
    }
}

fn build_endpoint(url: &str, fingerprint: &str) -> Result<(Endpoint, TransportMode), String> {
    let trimmed = url.trim();
    let pin = fingerprint.trim();
    match TransportMode::detect(trimmed) {
        TransportMode::Https => {
            if pin.is_empty() {
                return Err(
                    "HTTPS requires the SHA-256 certificate fingerprint shown on the phone.".into(),
                );
            }
            let endpoint = Endpoint::new(trimmed, Some(pin)).map_err(|error| error.message)?;
            Ok((endpoint, TransportMode::Https))
        }
        TransportMode::TrustedHttp => {
            let endpoint = Endpoint::new(trimmed, None).map_err(|error| error.message)?;
            Ok((endpoint, TransportMode::TrustedHttp))
        }
        TransportMode::Invalid => Err(
            "Enter https://host:port (or http://host:port when Trusted HTTP is enabled on the phone)."
                .into(),
        ),
    }
}

fn describe_pairing_error(error: &RemoteFailure, qr: bool) -> String {
    match error {
        RemoteFailure::Transport(err) => match err.code {
            "tls_verification_failed" => {
                "Certificate fingerprint did not match the phone. Verify the SHA-256 fingerprint and try again."
                    .into()
            }
            "pairing_rejected" => "Pairing request was rejected on the phone.".into(),
            "pairing_expired" => {
                "QR pairing challenge expired. Request a new QR code to continue.".into()
            }
            "connection_failed" | "connection_timeout" => {
                "Cannot reach the phone. Check the address, transport mode and local network."
                    .into()
            }
            _ => err.message.clone(),
        },
        RemoteFailure::Api { error, .. } => {
            if error.code.contains("expired") || error.code.contains("pairing_code") {
                "One-time code is invalid or expired. Issue a new code on your phone.".into()
            } else if qr && error.code.contains("challenge") {
                "QR pairing challenge expired or was not found. Request a new QR code.".into()
            } else {
                error.message.clone()
            }
        }
        RemoteFailure::Core(err) => err.to_string(),
    }
}

async fn connect(
    pair: Pairing,
    outgoing: &mpsc::Sender<Update>,
    stopped: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<Option<Client>, String> {
    let (endpoint, transport) = build_endpoint(&pair.url, &pair.fingerprint)?;
    match pair.method {
        PairingMethod::Code(code) => {
            let trimmed = code.trim();
            if trimmed.is_empty() {
                return Err("Enter the one-time code shown on your phone.".into());
            }
            let exchange =
                endpoint.pair_with_code(trimmed.to_owned(), Some("ZeEx for Windows".into()));
            tokio::select! {
                result = exchange => result
                    .map(Some)
                    .map_err(|error| describe_pairing_error(&error, false)),
                _ = stopped => Ok(None),
            }
        }
        PairingMethod::Qr => {
            let challenge = tokio::select! {
                result = endpoint.create_challenge(Some("ZeEx for Windows".into())) => {
                    result.map_err(|error| describe_pairing_error(&error, true))?
                }
                _ = &mut *stopped => return Ok(None),
            };
            if outgoing
                .send(Update::QrChallenge(QrDisplay {
                    payload: challenge.qr_payload.clone(),
                    expires_at_unix_secs: challenge.expires_at_unix_secs,
                    transport,
                }))
                .is_err()
            {
                return Ok(None);
            }
            loop {
                let claim = tokio::select! {
                    result = endpoint.claim_challenge(&challenge) => {
                        result.map_err(|error| describe_pairing_error(&error, true))?
                    }
                    _ = &mut *stopped => return Ok(None),
                };
                if let Some(client) = claim {
                    return Ok(Some(client));
                }
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(350)) => {}
                    _ = &mut *stopped => return Ok(None),
                }
            }
        }
    }
}

fn command(client: &Client, action: SessionAction) -> CoreCommand {
    CoreCommand::Session {
        session_id: client.session_id().clone(),
        action,
    }
}

async fn session(client: &Client, action: SessionAction) -> Result<SessionSnapshot, String> {
    match client
        .execute(&command(client, action))
        .await
        .map_err(|e| e.to_string())?
    {
        CoreEvent::SessionState { snapshot }
        | CoreEvent::BackHandled { snapshot, .. }
        | CoreEvent::NavigateUpHandled { snapshot, .. } => Ok(snapshot),
        _ => Err("Missing session.".into()),
    }
}

async fn drive_request(
    client: &Client,
    snapshot: &SessionSnapshot,
    folder: &mut VirtualFolder,
    initial: PendingRequest,
) -> Result<FolderUpdate, String> {
    let mut pending = Some(initial);
    let mut final_scroll = None;
    let mut any_revision_change = false;
    while let Some(request) = pending.take() {
        match client.execute(&request.command).await {
            Ok(event) => {
                match folder.accept_page(request.generation, &request.command, snapshot, &event) {
                    AcceptOutcome::Accepted {
                        revision_changed,
                        scroll_to,
                        follow_up,
                    } => {
                        any_revision_change |= revision_changed;
                        if scroll_to.is_some() {
                            final_scroll = scroll_to;
                        }
                        pending = follow_up;
                    }
                    AcceptOutcome::IgnoredStale => {
                        return Err("Ignored stale directory page.".into());
                    }
                }
            }
            Err(RemoteFailure::Core(error)) => {
                match folder.handle_error(request.generation, snapshot, &error) {
                    Some(RecoveryAction::Retry(next)) => pending = Some(next),
                    Some(RecoveryAction::Failed) | None => return Err(error.to_string()),
                }
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    let window = folder.window().cloned().ok_or("Missing folder window.")?;
    Ok(FolderUpdate {
        navigation: Navigation::from_session(snapshot).ok_or("Missing navigation.")?,
        first: folder.first_visible(),
        window,
        scroll_to: final_scroll,
        revision_changed: any_revision_change,
    })
}

async fn browse(
    client: &Client,
    input: &mut Receiver<Input>,
    output: &mpsc::Sender<Update>,
) -> Result<(), String> {
    let mut updates = client.subscribe().map_err(|e| e.message)?;
    let mut snapshot = session(client, SessionAction::GetSnapshot).await?;
    let mut folder = VirtualFolder::new();
    let mut visible = 32_u32;
    let initial = folder
        .sync_session(&snapshot, visible, false)
        .ok_or("No active tab.")?;
    let first_update = drive_request(client, &snapshot, &mut folder, initial).await?;
    if output.send(Update::Folder(Box::new(first_update))).is_err() {
        return Ok(());
    }
    loop {
        let pending = tokio::select! {
            update = updates.recv() => {
                update.map_err(|_| "Session ended on the phone. Pair again to reconnect.")?;
                snapshot = session(client, SessionAction::GetSnapshot).await?;
                folder.sync_session(&snapshot, visible, true)
            },
            value = input.recv() => match value {
                None => return Ok(()),
                Some(Input::Scroll(start, count)) => {
                    visible = count.max(1);
                    folder.scroll_to(&snapshot, start, visible)
                }
                Some(Input::Navigate(action, first)) => {
                    folder.remember_position(first);
                    let next = client.execute(&action.command(client.session_id())).await;
                    snapshot = match next {
                        Ok(CoreEvent::SessionState { snapshot }) => snapshot,
                        other => {
                            if other.is_err() {
                                let _ = output.send(Update::Rejected);
                            }
                            session(client, SessionAction::GetSnapshot).await?
                        }
                    };
                    folder.sync_session(&snapshot, visible, true)
                }
                Some(Input::Action(action)) => {
                    let (next, force_reload) = if let Ok(next) = session(client, action).await {
                        (next, false)
                    } else {
                        let _ = output.send(Update::Rejected);
                        (session(client, SessionAction::GetSnapshot).await?, true)
                    };
                    snapshot = next;
                    folder.sync_session(&snapshot, visible, force_reload)
                }
            }
        };
        if let Some(request) = pending {
            let next_update = drive_request(client, &snapshot, &mut folder, request).await?;
            if output.send(Update::Folder(Box::new(next_update))).is_err() {
                return Ok(());
            }
        }
    }
}
