use std::sync::mpsc;
use tokio::sync::mpsc::{Receiver, Sender};
use zeex_client::{Client, Endpoint, RemoteFailure};
use zeex_core::{CoreCommand, CoreEvent, SessionAction, SessionSnapshot};
use zeex_ui::{
    AcceptOutcome, FolderWindow, Navigation, NavigationAction, PendingRequest, RecoveryAction,
    VirtualFolder,
};

pub(super) struct Pairing {
    pub url: String,
    pub fingerprint: String,
    pub code: String,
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
                let client = tokio::select! {
                    value = connect(pair) => value?,
                    _ = &mut stopped => return Ok(()),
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

async fn connect(pair: Pairing) -> Result<Client, String> {
    let pin = pair.fingerprint.trim();
    if !pair.url.trim().starts_with("https://") || pin.is_empty() {
        return Err("Enter the HTTPS address and SHA-256 fingerprint shown on the phone.".into());
    }
    let endpoint = Endpoint::new(&pair.url, Some(pin)).map_err(|error| error.message)?;
    endpoint
        .pair_with_code(pair.code.trim().to_owned(), Some("ZeEx for Windows".into()))
        .await
        .map_err(|_| "Pairing failed. Check the address, fingerprint and one-time code.".into())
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
                update.map_err(|_| "Connection ended. Pair again to reconnect.")?;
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
