use std::sync::mpsc;
use tokio::sync::mpsc::{Receiver, Sender};
use zeex_client::{Client, Endpoint, RemoteFailure};
use zeex_core::{CoreCommand, CoreEvent, SessionAction, SessionSnapshot, ZeexError};
use zeex_ui::{FolderView, FolderWindow};

pub(super) struct Pairing {
    pub url: String,
    pub fingerprint: String,
    pub code: String,
}

pub(super) enum Input {
    Scroll(u32, u32),
    Action(SessionAction),
}

pub(super) enum Update {
    Folder(FolderWindow),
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
        let (input, mut incoming) = tokio::sync::mpsc::channel(16);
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

async fn window(
    client: &Client,
    snapshot: &SessionSnapshot,
    first: u32,
    visible: u32,
    revision: Option<String>,
) -> Result<FolderWindow, String> {
    let view = FolderView::new(snapshot).ok_or("No active tab.")?;
    let mut request = view.viewport(first, visible, revision);
    let result = match client.execute(&request).await {
        Err(RemoteFailure::Core(
            ZeexError::StaleDirectory { .. } | ZeexError::InvalidDirectoryRange { .. },
        )) => {
            request = view.viewport(0, visible, None);
            client.execute(&request).await
        }
        other => other,
    }
    .map_err(|e| e.to_string())?;
    Ok(view
        .page(&request, &result)
        .ok_or("Invalid directory page.")?
        .present())
}

async fn browse(
    client: &Client,
    input: &mut Receiver<Input>,
    output: &mpsc::Sender<Update>,
) -> Result<(), String> {
    let mut updates = client.subscribe().map_err(|e| e.message)?;
    let mut snapshot = session(client, SessionAction::GetSnapshot).await?;
    let mut first = 0;
    let mut visible = 32;
    let mut revision = None;
    loop {
        let folder = window(client, &snapshot, first, visible, revision.take()).await?;
        revision = Some(folder.revision.clone());
        if output.send(Update::Folder(folder)).is_err() {
            return Ok(());
        }
        tokio::select! {
            update = updates.recv() => {
                update.map_err(|_| "Connection ended. Pair again to reconnect.")?;
                snapshot=session(client,SessionAction::GetSnapshot).await?;
                revision = None;
            },
            value = input.recv() => match value {
                None => return Ok(()),
                Some(Input::Scroll(start,count)) => {first=start; visible=count;}
                Some(Input::Action(action)) => {
                    let next = if let Ok(next) = session(client, action).await {
                        next
                    } else {
                        let _ = output.send(Update::Rejected);
                        session(client, SessionAction::GetSnapshot).await?
                    };
                    if next.active_tab_id != snapshot.active_tab_id || next.active_tab().map(|t|&t.current_path) != snapshot.active_tab().map(|t|&t.current_path) {
                        first=0;
                        revision=None;
                    }
                    snapshot=next;
                }
            }
        }
    }
}
