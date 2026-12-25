use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::sync::mpsc::{Receiver, Sender};
#[cfg(windows)]
use zeex_client::discover_lan_phones;
#[cfg(test)]
use zeex_client::discover_lan_phones_at;
use zeex_client::{
    BatchUploadOutcome, Client, DiscoveredPhoneEndpoint, Endpoint, RemoteFailure, SessionUpdate,
};
use zeex_core::{
    ConflictActualState, ConflictResolution, CoreCommand, CoreEvent, DirectoryRange,
    MAX_DIRECTORY_ROWS, OpenedTextDocument, ReadOnlyTextDocument, RotationDirection, SessionAction,
    SessionSnapshot, StorageRoot, TextDocumentSaveMode, TextEditorSnapshot, TextWindow,
    TransferEntryOutcome, TrashItemId, VolumeId,
};
use zeex_ui::{
    AcceptOutcome, ConflictDialogView, FolderToolbar, FolderWindow, ImageViewerMetaView,
    Navigation, NavigationAction, PendingRequest, RecoveryAction, StorageVolumeView,
    TextEditorMetaView, TrashEntryView, VirtualFolder, cancel_conflict_command,
    clear_clipboard_command, close_text_command, create_directory_command, create_file_command,
    delete_trash_item_command, empty_trash_command, entry_name, format_byte_size,
    image_error_message, inspect_image_command, list_trash_command, list_volumes_command,
    load_image_preview_command, move_to_trash_command, open_text_command, operation_error_message,
    paste_command, read_text_window_command, redo_text_command, rename_command,
    resolve_conflict_command, restore_from_trash_command, rotate_image_command, save_text_command,
    text_error_message, undo_text_command, update_text_command, viewer_preview_request,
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
            Self::Https => "Transport: HTTPS (verified on phone)",
            Self::TrustedHttp => "Transport: Trusted HTTP (unencrypted — confirm on phone)",
            Self::Invalid => "Transport: enter https://host:port or http://host:port",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PairingFocusTarget {
    Address,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PairingValidationError {
    pub message: String,
    pub focus: PairingFocusTarget,
}

pub(super) fn validate_manual_address(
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
pub(super) enum PairingMethod {
    Manual,
    Qr,
}

#[derive(Debug, Clone)]
pub(super) struct Pairing {
    pub url: String,
    pub device_name: Option<String>,
    pub expected_fingerprint: Option<String>,
    pub method: PairingMethod,
}

impl Pairing {
    pub(super) fn with_manual(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            device_name: None,
            expected_fingerprint: None,
            method: PairingMethod::Manual,
        }
    }

    pub(super) fn with_qr(url: impl Into<String>, device_name: Option<String>) -> Self {
        Self {
            url: url.into(),
            device_name,
            expected_fingerprint: None,
            method: PairingMethod::Qr,
        }
    }

    #[cfg(test)]
    pub(super) fn with_expected_fingerprint(mut self, fingerprint: impl Into<String>) -> Self {
        self.expected_fingerprint = Some(fingerprint.into());
        self
    }
}

pub(super) struct QrDisplay {
    pub payload: String,
    pub expires_at_unix_secs: u64,
    pub transport: TransportMode,
    pub device_name: Option<String>,
    pub url: String,
}

pub(super) struct ManualPendingDisplay {
    pub url: String,
    pub transport: TransportMode,
    pub verification_code: Option<String>,
    pub expires_at_unix_secs: u64,
}

pub(super) struct LanDiscovery {
    pub receiver: mpsc::Receiver<Vec<DiscoveredPhoneEndpoint>>,
}

impl LanDiscovery {
    #[cfg(windows)]
    pub(super) fn start(timeout: Duration) -> std::io::Result<Self> {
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
    pub(super) fn start_at(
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

#[derive(Debug, Clone)]
pub(super) struct ConnectedPolicy {
    pub url: String,
    pub transport: TransportMode,
    pub fingerprint: Option<String>,
    pub session_id: String,
}

pub(super) enum TextOpenUpdate {
    Editable {
        document_id: String,
        snapshot: TextEditorSnapshot,
        meta: TextEditorMetaView,
    },
    ReadOnly {
        document: ReadOnlyTextDocument,
        window: TextWindow,
        meta: TextEditorMetaView,
    },
}

pub(super) struct TextWindowUpdate {
    pub window: TextWindow,
    pub window_label: String,
}

pub(super) struct ImageViewUpdate {
    pub path: String,
    pub meta: ImageViewerMetaView,
    pub width: u32,
    pub height: u32,
    pub rgba_bytes: Vec<u8>,
    pub notice: Option<String>,
}

pub(super) enum Input {
    Scroll(u32, u32),
    Action(SessionAction),
    Navigate(NavigationAction, u32),
    SelectRange(u32, u32),
    CreateFile(String),
    CreateFolder(String),
    Rename {
        from_path: String,
        new_name: String,
    },
    ClearClipboard,
    Paste,
    DeleteSelected,
    ListTrash,
    RestoreTrash(Vec<TrashItemId>),
    DeleteTrashPermanent(TrashItemId),
    EmptyTrash,
    ResolveConflict(ConflictResolution),
    CancelConflict,
    UploadPaths(Vec<PathBuf>),
    DownloadEntry {
        remote_path: String,
        folder: bool,
        local_destination: PathBuf,
    },
    OpenText(String),
    ReadTextWindow {
        path: String,
        offset_bytes: u64,
    },
    UpdateText {
        document_id: String,
        content: String,
    },
    UndoText(String),
    RedoText(String),
    SaveText {
        document_id: String,
        mode: TextDocumentSaveMode,
        close_after: bool,
    },
    CloseText(String),
    OpenImage {
        path: String,
        max_width: u32,
        max_height: u32,
    },
    RotateImage {
        path: String,
        direction: RotationDirection,
        max_width: u32,
        max_height: u32,
    },
}

pub(super) struct FolderUpdate {
    pub window: FolderWindow,
    pub navigation: Navigation,
    pub toolbar: FolderToolbar,
    pub volumes: Vec<StorageVolumeView>,
    pub first: u32,
    pub scroll_to: Option<u32>,
    pub revision_changed: bool,
}

pub(super) enum Update {
    QrChallenge(QrDisplay),
    ManualPending(ManualPendingDisplay),
    Connected(ConnectedPolicy),
    Folder(Box<FolderUpdate>),
    Volumes(Vec<StorageVolumeView>),
    Trash(Vec<TrashEntryView>),
    Conflict(ConflictDialogView),
    UndoAvailable {
        message: String,
        item_ids: Vec<TrashItemId>,
    },
    TransferProgress {
        label: String,
        done_bytes: u64,
        total_bytes: u64,
    },
    TransferFinished(String),
    TextOpened(Box<TextOpenUpdate>),
    TextWindow(Box<TextWindowUpdate>),
    TextSynced(Box<TextEditorSnapshot>),
    TextRestored(Box<TextEditorSnapshot>),
    TextSaved {
        snapshot: Box<TextEditorSnapshot>,
        close_after: bool,
    },
    TextConflict {
        document_id: String,
        deleted: bool,
        close_after: bool,
    },
    TextError {
        file_name: String,
        message: String,
    },
    ImageLoaded(Box<ImageViewUpdate>),
    ImageError {
        file_name: String,
        message: String,
    },
    Notice(String),
    Rejected,
    Ended(String),
}

struct TransferCancel {
    flag: AtomicBool,
    notify: Notify,
}

impl TransferCancel {
    fn new() -> Self {
        Self {
            flag: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }

    fn reset(&self) {
        self.flag.store(false, Ordering::SeqCst);
    }

    fn trigger(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}

pub(super) struct Connection {
    pub input: Sender<Input>,
    pub updates: mpsc::Receiver<Update>,
    cancel_transfer: Arc<TransferCancel>,
    stop: tokio::sync::oneshot::Sender<()>,
    worker: std::thread::JoinHandle<()>,
}

impl Connection {
    pub(super) fn start(pair: Pairing) -> std::io::Result<Self> {
        let (input, mut incoming) = tokio::sync::mpsc::channel(64);
        let (outgoing, updates) = mpsc::channel();
        let (stop, mut stopped) = tokio::sync::oneshot::channel();
        let cancel_transfer = Arc::new(TransferCancel::new());
        let cancel_worker = Arc::clone(&cancel_transfer);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let worker = std::thread::Builder::new().spawn(move || {
            let result = runtime.block_on(async {
                let raw_url = pair.url.trim().to_owned();
                let transport = TransportMode::detect(&raw_url);
                let Some(client) = connect(pair, &outgoing, &mut stopped).await? else {
                    return Ok(());
                };
                let policy = ConnectedPolicy {
                    url: raw_url,
                    transport,
                    fingerprint: client.pinned_fingerprint(),
                    session_id: client.session_id().as_str().to_owned(),
                };
                let _ = outgoing.send(Update::Connected(policy));
                let result = tokio::select! {
                    value = browse(&client, &mut incoming, &outgoing, &cancel_worker) => value,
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
            cancel_transfer,
            stop,
            worker,
        })
    }

    pub(super) fn cancel_active_transfer(&self) {
        self.cancel_transfer.trigger();
    }

    pub(super) fn close(self) {
        self.cancel_transfer.trigger();
        let _ = self.stop.send(());
        let _ = self.worker.join();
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

async fn connect(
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

async fn fetch_volumes(client: &Client) -> Vec<StorageVolumeView> {
    match client
        .execute(&list_volumes_command(client.session_id()))
        .await
    {
        Ok(CoreEvent::VolumesListed {
            volumes,
            active_volume_id,
            ..
        }) => StorageVolumeView::from_list(&volumes, &active_volume_id),
        _ => Vec::new(),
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
    let toolbar = FolderToolbar::from_session(snapshot, window.total).ok_or("Missing toolbar.")?;
    let volumes = fetch_volumes(client).await;
    Ok(FolderUpdate {
        navigation: Navigation::from_session(snapshot).ok_or("Missing navigation.")?,
        toolbar,
        volumes,
        first: folder.first_visible(),
        window,
        scroll_to: final_scroll,
        revision_changed: any_revision_change,
    })
}

enum PendingConflict {
    Core {
        conflict_id: String,
        from_trash: bool,
    },
    Upload {
        destination_dir: String,
        remaining: Vec<PathBuf>,
        overwritten_ids: Vec<TrashItemId>,
    },
}

struct BrowseState<'a> {
    client: &'a Client,
    output: &'a mpsc::Sender<Update>,
    cancel: &'a TransferCancel,
    snapshot: SessionSnapshot,
    folder: VirtualFolder,
    visible: u32,
    pending_conflict: Option<PendingConflict>,
}

impl BrowseState<'_> {
    fn active_path(&self) -> String {
        self.snapshot
            .active_tab()
            .map_or_else(String::new, |tab| tab.current_path.clone())
    }

    async fn refresh_folder(&mut self, force_reload: bool) -> Result<(), String> {
        self.snapshot = session(self.client, SessionAction::GetSnapshot).await?;
        if let Some(request) = self
            .folder
            .sync_session(&self.snapshot, self.visible, force_reload)
        {
            let update =
                drive_request(self.client, &self.snapshot, &mut self.folder, request).await?;
            let _ = self.output.send(Update::Folder(Box::new(update)));
        }
        Ok(())
    }

    async fn refresh_trash(&self) -> Result<(), String> {
        let volumes = fetch_volumes(self.client).await;
        let event = self
            .client
            .execute(&list_trash_command(self.client.session_id()))
            .await
            .map_err(|error| error.to_string())?;
        if let CoreEvent::TrashListed { items, .. } = event {
            let views = items
                .iter()
                .map(|item| {
                    let label = volumes
                        .iter()
                        .find(|vol| vol.id == item.volume_id)
                        .map(|vol| vol.label.as_str());
                    TrashEntryView::from_metadata_with_volume_label(item, label)
                })
                .collect();
            let _ = self.output.send(Update::Trash(views));
        }
        Ok(())
    }

    async fn collect_range_paths(&self, start: u32, end: u32) -> Result<Vec<String>, String> {
        let Some(tab) = self.snapshot.active_tab() else {
            return Ok(Vec::new());
        };
        let lo = start.min(end);
        let hi = start.max(end);
        let total = self.folder.window().map_or(0, |w| w.total);
        if total == 0 || lo >= total {
            return Ok(Vec::new());
        }
        let clamped_hi = hi.min(total.saturating_sub(1));
        let mut out = Vec::new();
        let mut cursor = lo;
        let mut revision = self.folder.window().map(|w| w.revision.clone());
        while cursor <= clamped_hi {
            let remaining = clamped_hi.saturating_sub(cursor).saturating_add(1);
            let limit = remaining.min(MAX_DIRECTORY_ROWS);
            let command = CoreCommand::ListDirectoryRange {
                session_id: self.client.session_id().clone(),
                tab_id: tab.tab_id.clone(),
                path: tab.current_path.clone(),
                range: DirectoryRange {
                    offset: cursor,
                    limit,
                    revision: if cursor == 0 { None } else { revision.clone() },
                },
            };
            let event = self
                .client
                .execute(&command)
                .await
                .map_err(|error| error.to_string())?;
            let Some(page) = command.directory_page(&event) else {
                break;
            };
            revision = Some(page.revision.clone());
            if page.entries.is_empty() {
                break;
            }
            for entry in &page.entries {
                out.push(entry.relative_path.clone());
            }
            cursor = cursor.saturating_add(u32::try_from(page.entries.len()).unwrap_or(1));
        }
        Ok(out)
    }

    async fn handle_core_transfer_event(
        &mut self,
        event: CoreEvent,
        from_trash: bool,
    ) -> Result<(), String> {
        match event {
            CoreEvent::ConflictRequired {
                conflict_id,
                prompt,
                remaining_items,
                ..
            } => {
                let view = ConflictDialogView::from_core(&prompt, remaining_items);
                self.pending_conflict = Some(PendingConflict::Core {
                    conflict_id,
                    from_trash,
                });
                let _ = self.output.send(Update::Conflict(view));
            }
            CoreEvent::TransferCompleted { entries, .. } => {
                let overwritten: Vec<TrashItemId> = entries
                    .iter()
                    .filter_map(|entry| match entry {
                        TransferEntryOutcome::Copied {
                            overwritten_trash_item_id,
                            ..
                        }
                        | TransferEntryOutcome::Moved {
                            overwritten_trash_item_id,
                            ..
                        } => overwritten_trash_item_id.clone(),
                        TransferEntryOutcome::Skipped { .. } => None,
                    })
                    .collect();
                if !overwritten.is_empty() {
                    let count = overwritten.len();
                    let _ = self.output.send(Update::UndoAvailable {
                        message: format!("Replaced {count} existing item(s) — saved in Trash"),
                        item_ids: overwritten,
                    });
                }
                self.refresh_folder(true).await?;
            }
            CoreEvent::TrashRestored { entries, .. } => {
                let count = entries.len();
                let _ = self.output.send(Update::Notice(format!(
                    "Restored {count} item(s) from Trash."
                )));
                if from_trash {
                    self.refresh_trash().await?;
                }
                self.refresh_folder(true).await?;
            }
            CoreEvent::ConflictCancelled { .. } => {
                let _ = self
                    .output
                    .send(Update::Notice("Conflict cancelled.".into()));
                if from_trash {
                    self.refresh_trash().await?;
                }
                self.refresh_folder(true).await?;
            }
            _ => {
                if from_trash {
                    self.refresh_trash().await?;
                }
                self.refresh_folder(true).await?;
            }
        }
        Ok(())
    }

    async fn upload_single_local(
        &self,
        local_path: &Path,
        destination_dir: &str,
        resolution: Option<ConflictResolution>,
    ) -> Result<Option<BatchUploadOutcome>, String> {
        let Some((parent, name)) = split_local_path(local_path) else {
            let _ = self.output.send(Update::Notice(format!(
                "Skipped invalid local path: {}",
                local_path.display()
            )));
            return Ok(None);
        };
        let root = StorageRoot::new(&parent).map_err(|error| format!("Upload failed: {error}"))?;
        let label = format!("Uploading {name}");
        let output = self.output;
        let cancel = self.cancel;
        let upload_fut = self.client.upload_entries(
            &root,
            std::slice::from_ref(&name),
            destination_dir,
            resolution,
            |_, progress| {
                if cancel.is_cancelled() {
                    return Err(RemoteFailure::Core(zeex_core::ZeexError::Internal {
                        detail: "cancelled".into(),
                    }));
                }
                let _ = output.send(Update::TransferProgress {
                    label: label.clone(),
                    done_bytes: progress.sent_bytes,
                    total_bytes: progress.total_bytes,
                });
                Ok(())
            },
        );
        let outcome = tokio::select! {
            biased;
            () = self.cancel.notify.notified() => return Err("Upload cancelled.".into()),
            result = upload_fut => result,
        };
        match outcome {
            Ok(batch) => Ok(Some(batch)),
            Err(_) if self.cancel.is_cancelled() => Err("Upload cancelled.".into()),
            Err(error) => Err(format!(
                "Upload failed: {}",
                describe_operation_error(&error)
            )),
        }
    }

    async fn run_upload_queue(
        &mut self,
        destination_dir: String,
        paths: Vec<PathBuf>,
        mut resolution: Option<ConflictResolution>,
        mut overwritten_ids: Vec<TrashItemId>,
    ) -> Result<(), String> {
        self.cancel.reset();
        let mut sticky = None;
        let mut uploaded_count = 0_usize;

        for (index, local_path) in paths.iter().enumerate() {
            let active_resolution = sticky.or(resolution);
            let outcome = match self
                .upload_single_local(local_path, &destination_dir, active_resolution)
                .await
            {
                Ok(Some(batch)) => batch,
                Ok(None) => continue,
                Err(message) => {
                    let _ = self.output.send(Update::TransferFinished(message));
                    return self.refresh_folder(true).await;
                }
            };

            match outcome {
                BatchUploadOutcome::Completed {
                    entries,
                    applied_to_all_policy,
                } => {
                    if let Some(policy) = applied_to_all_policy {
                        sticky = Some(ConflictResolution {
                            policy,
                            apply_to_all: true,
                        });
                    } else if resolution.is_some_and(|r| r.apply_to_all) {
                        sticky = resolution;
                    }
                    resolution = None;
                    for entry in entries {
                        uploaded_count += 1;
                        if let zeex_core::UploadOutcome::Stored {
                            overwritten_trash_item_id: Some(id),
                            ..
                        } = entry
                        {
                            overwritten_ids.push(id);
                        }
                    }
                }
                BatchUploadOutcome::ConflictRequired {
                    source,
                    destination,
                    ..
                } => {
                    let remaining = paths.get(index..).unwrap_or_default().to_vec();
                    let view = ConflictDialogView::from_upload(
                        &source,
                        &destination,
                        u64::try_from(remaining.len()).unwrap_or(1),
                    );
                    self.pending_conflict = Some(PendingConflict::Upload {
                        destination_dir,
                        remaining,
                        overwritten_ids,
                    });
                    let _ = self.output.send(Update::Conflict(view));
                    return self.refresh_folder(true).await;
                }
            }
        }

        if !overwritten_ids.is_empty() {
            let count = overwritten_ids.len();
            let _ = self.output.send(Update::UndoAvailable {
                message: format!("Replaced {count} existing item(s) on upload — saved in Trash"),
                item_ids: overwritten_ids,
            });
        }
        let _ = self.output.send(Update::TransferFinished(format!(
            "Uploaded {uploaded_count} item(s)."
        )));
        self.refresh_folder(true).await
    }

    async fn run_download(
        &mut self,
        remote_path: String,
        folder: bool,
        local_destination: PathBuf,
    ) -> Result<(), String> {
        let Some((parent, file_name)) = split_local_path(&local_destination) else {
            let _ = self.output.send(Update::TransferFinished(
                "Invalid download destination.".into(),
            ));
            return Ok(());
        };
        if local_destination.exists() {
            let _ = std::fs::remove_file(&local_destination);
        }
        let root = match StorageRoot::new(&parent) {
            Ok(root) => root,
            Err(error) => {
                let _ = self.output.send(Update::TransferFinished(format!(
                    "Cannot open destination folder: {error}"
                )));
                return Ok(());
            }
        };
        self.cancel.reset();
        let label = format!("Downloading {file_name}");
        let output = self.output;
        let cancel = self.cancel;
        let result = if folder {
            let fut = self
                .client
                .download_folder(&remote_path, &root, &file_name, |progress| {
                    if cancel.is_cancelled() {
                        return Err(RemoteFailure::Core(zeex_core::ZeexError::Internal {
                            detail: "cancelled".into(),
                        }));
                    }
                    let _ = output.send(Update::TransferProgress {
                        label: label.clone(),
                        done_bytes: progress.received_bytes,
                        total_bytes: progress.total_bytes,
                    });
                    Ok(())
                });
            tokio::select! {
                biased;
                () = self.cancel.notify.notified() => {
                    let _ = self.output.send(Update::TransferFinished("Download cancelled.".into()));
                    return Ok(());
                }
                res = fut => res,
            }
        } else {
            let fut =
                self.client
                    .download_file(&remote_path, &root, &file_name, None, |progress| {
                        if cancel.is_cancelled() {
                            return Err(RemoteFailure::Core(zeex_core::ZeexError::Internal {
                                detail: "cancelled".into(),
                            }));
                        }
                        let _ = output.send(Update::TransferProgress {
                            label: label.clone(),
                            done_bytes: progress.received_bytes,
                            total_bytes: progress.total_bytes,
                        });
                        Ok(())
                    });
            tokio::select! {
                biased;
                () = self.cancel.notify.notified() => {
                    let _ = self.output.send(Update::TransferFinished("Download cancelled.".into()));
                    return Ok(());
                }
                res = fut => res,
            }
        };

        match result {
            Ok(_) => {
                let _ = self
                    .output
                    .send(Update::TransferFinished(format!("Saved {file_name}.")));
            }
            Err(_) if self.cancel.is_cancelled() => {
                let _ = self
                    .output
                    .send(Update::TransferFinished("Download cancelled.".into()));
            }
            Err(error) => {
                let _ = self.output.send(Update::TransferFinished(format!(
                    "Download failed: {error}"
                )));
            }
        }
        Ok(())
    }

    async fn handle_mutation(&mut self, value: Input) -> Result<(), String> {
        match value {
            Input::CreateFile(name) => {
                let cmd = create_file_command(self.client.session_id(), &self.active_path(), &name);
                if let Err(error) = self.client.execute(&cmd).await {
                    let _ = self
                        .output
                        .send(Update::Notice(describe_operation_error(&error)));
                }
                self.refresh_folder(true).await
            }
            Input::CreateFolder(name) => {
                let cmd =
                    create_directory_command(self.client.session_id(), &self.active_path(), &name);
                if let Err(error) = self.client.execute(&cmd).await {
                    let _ = self
                        .output
                        .send(Update::Notice(describe_operation_error(&error)));
                }
                self.refresh_folder(true).await
            }
            Input::Rename {
                from_path,
                new_name,
            } => {
                let cmd = rename_command(self.client.session_id(), &from_path, &new_name);
                if let Err(error) = self.client.execute(&cmd).await {
                    let _ = self
                        .output
                        .send(Update::Notice(describe_operation_error(&error)));
                }
                self.refresh_folder(true).await
            }
            Input::ClearClipboard => {
                if let Err(error) = self
                    .client
                    .execute(&clear_clipboard_command(self.client.session_id()))
                    .await
                {
                    let _ = self
                        .output
                        .send(Update::Notice(describe_operation_error(&error)));
                } else {
                    let _ = self
                        .output
                        .send(Update::Notice("Clipboard cleared.".into()));
                }
                self.refresh_folder(false).await
            }
            Input::Paste => {
                let cmd = paste_command(self.client.session_id(), &self.active_path(), None);
                match self.client.execute(&cmd).await {
                    Ok(event) => self.handle_core_transfer_event(event, false).await,
                    Err(error) => {
                        let _ = self
                            .output
                            .send(Update::Notice(describe_operation_error(&error)));
                        self.refresh_folder(true).await
                    }
                }
            }
            Input::DeleteSelected => self.delete_selected().await,
            _ => Ok(()),
        }
    }

    async fn delete_selected(&mut self) -> Result<(), String> {
        let paths = self
            .snapshot
            .active_tab()
            .map(|tab| tab.selection.selected_paths.clone())
            .unwrap_or_default();
        if paths.is_empty() {
            return Ok(());
        }
        let cmd = move_to_trash_command(self.client.session_id(), paths);
        match self.client.execute(&cmd).await {
            Ok(CoreEvent::TrashItemsMoved { items, .. }) if !items.is_empty() => {
                let message = if items.len() == 1 {
                    let name = items
                        .first()
                        .map_or("item", |item| item.original_name.as_str());
                    format!("Moved \"{name}\" to Trash")
                } else {
                    format!("Moved {} items to Trash", items.len())
                };
                let item_ids = items.into_iter().map(|item| item.id).collect();
                let _ = self
                    .output
                    .send(Update::UndoAvailable { message, item_ids });
            }
            Ok(_) => {}
            Err(error) => {
                let _ = self
                    .output
                    .send(Update::Notice(describe_operation_error(&error)));
            }
        }
        self.refresh_folder(true).await
    }

    async fn handle_trash_or_conflict(&mut self, value: Input) -> Result<(), String> {
        match value {
            Input::ListTrash => self.refresh_trash().await,
            Input::RestoreTrash(item_ids) => {
                let cmd = restore_from_trash_command(self.client.session_id(), item_ids, None);
                match self.client.execute(&cmd).await {
                    Ok(event) => self.handle_core_transfer_event(event, true).await,
                    Err(error) => {
                        let _ = self.output.send(Update::Notice(error.to_string()));
                        self.refresh_trash().await
                    }
                }
            }
            Input::DeleteTrashPermanent(item_id) => {
                let cmd = delete_trash_item_command(self.client.session_id(), item_id);
                if let Err(error) = self.client.execute(&cmd).await {
                    let _ = self.output.send(Update::Notice(error.to_string()));
                }
                self.refresh_trash().await
            }
            Input::EmptyTrash => {
                let cmd = empty_trash_command(self.client.session_id());
                if let Err(error) = self.client.execute(&cmd).await {
                    let _ = self.output.send(Update::Notice(error.to_string()));
                } else {
                    let _ = self.output.send(Update::Notice("Trash emptied.".into()));
                }
                self.refresh_trash().await
            }
            Input::ResolveConflict(resolution) => self.resolve_conflict(resolution).await,
            Input::CancelConflict => self.cancel_conflict().await,
            _ => Ok(()),
        }
    }

    async fn resolve_conflict(&mut self, resolution: ConflictResolution) -> Result<(), String> {
        let Some(pending) = self.pending_conflict.take() else {
            return Ok(());
        };
        match pending {
            PendingConflict::Core {
                conflict_id,
                from_trash,
            } => {
                let cmd =
                    resolve_conflict_command(self.client.session_id(), conflict_id, resolution);
                match self.client.execute(&cmd).await {
                    Ok(event) => self.handle_core_transfer_event(event, from_trash).await,
                    Err(error) => {
                        let _ = self.output.send(Update::Notice(error.to_string()));
                        self.refresh_folder(true).await
                    }
                }
            }
            PendingConflict::Upload {
                destination_dir,
                remaining,
                overwritten_ids,
            } => {
                self.run_upload_queue(
                    destination_dir,
                    remaining,
                    Some(resolution),
                    overwritten_ids,
                )
                .await
            }
        }
    }

    async fn cancel_conflict(&mut self) -> Result<(), String> {
        let Some(pending) = self.pending_conflict.take() else {
            return Ok(());
        };
        match pending {
            PendingConflict::Core {
                conflict_id,
                from_trash,
            } => {
                let cmd = cancel_conflict_command(self.client.session_id(), conflict_id);
                if let Ok(event) = self.client.execute(&cmd).await {
                    self.handle_core_transfer_event(event, from_trash).await
                } else {
                    self.refresh_folder(true).await
                }
            }
            PendingConflict::Upload { .. } => {
                let _ = self
                    .output
                    .send(Update::TransferFinished("Upload cancelled.".into()));
                self.refresh_folder(true).await
            }
        }
    }

    async fn send_pending(&mut self, pending: Option<PendingRequest>) -> Result<(), String> {
        if let Some(request) = pending {
            let update =
                drive_request(self.client, &self.snapshot, &mut self.folder, request).await?;
            let _ = self.output.send(Update::Folder(Box::new(update)));
        }
        Ok(())
    }

    async fn handle_session_input(&mut self, value: Input) -> Result<(), String> {
        match value {
            Input::Scroll(start, count) => {
                self.visible = count.max(1);
                let pending = self.folder.scroll_to(&self.snapshot, start, self.visible);
                self.send_pending(pending).await
            }
            Input::Navigate(action, first) => {
                self.folder.remember_position(first);
                let next = self
                    .client
                    .execute(&action.command(self.client.session_id()))
                    .await;
                self.snapshot = match next {
                    Ok(CoreEvent::SessionState { snapshot }) => snapshot,
                    other => {
                        if other.is_err() {
                            let _ = self.output.send(Update::Rejected);
                        }
                        session(self.client, SessionAction::GetSnapshot).await?
                    }
                };
                let pending = self.folder.sync_session(&self.snapshot, self.visible, true);
                self.send_pending(pending).await
            }
            Input::Action(action) => {
                let (next, force_reload) = if let Ok(next) = session(self.client, action).await {
                    (next, false)
                } else {
                    let _ = self.output.send(Update::Rejected);
                    (
                        session(self.client, SessionAction::GetSnapshot).await?,
                        true,
                    )
                };
                self.snapshot = next;
                let pending = self
                    .folder
                    .sync_session(&self.snapshot, self.visible, force_reload);
                self.send_pending(pending).await
            }
            Input::SelectRange(start, end) => {
                let paths = self.collect_range_paths(start, end).await?;
                if !paths.is_empty() {
                    self.snapshot =
                        session(self.client, SessionAction::SelectMany { paths }).await?;
                    let pending = self
                        .folder
                        .sync_session(&self.snapshot, self.visible, false);
                    self.send_pending(pending).await?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn handle_input(&mut self, value: Input) -> Result<(), String> {
        match value {
            Input::Scroll(_, _)
            | Input::Navigate(_, _)
            | Input::Action(_)
            | Input::SelectRange(_, _) => self.handle_session_input(value).await,
            Input::CreateFile(_)
            | Input::CreateFolder(_)
            | Input::Rename { .. }
            | Input::ClearClipboard
            | Input::Paste
            | Input::DeleteSelected => self.handle_mutation(value).await,
            Input::ListTrash
            | Input::RestoreTrash(_)
            | Input::DeleteTrashPermanent(_)
            | Input::EmptyTrash
            | Input::ResolveConflict(_)
            | Input::CancelConflict => self.handle_trash_or_conflict(value).await,
            Input::UploadPaths(paths) => {
                let destination_dir = self.active_path();
                self.run_upload_queue(destination_dir, paths, None, Vec::new())
                    .await
            }
            Input::DownloadEntry {
                remote_path,
                folder,
                local_destination,
            } => {
                self.run_download(remote_path, folder, local_destination)
                    .await
            }
            Input::OpenText(_)
            | Input::ReadTextWindow { .. }
            | Input::UpdateText { .. }
            | Input::UndoText(_)
            | Input::RedoText(_)
            | Input::SaveText { .. }
            | Input::CloseText(_) => self.handle_text_editor(value).await,
            Input::OpenImage {
                path,
                max_width,
                max_height,
            } => {
                self.load_image_preview(path, max_width, max_height, None)
                    .await
            }
            Input::RotateImage {
                path,
                direction,
                max_width,
                max_height,
            } => {
                self.rotate_and_reload_image(path, direction, max_width, max_height)
                    .await
            }
        }
    }

    async fn open_text_file(&self, path: &str) {
        let session_id = self.client.session_id();
        let file_name = entry_name(path).to_owned();
        let cmd = open_text_command(session_id, path, None, None);
        match self.client.execute(&cmd).await {
            Ok(CoreEvent::TextDocumentOpened { outcome, .. }) => {
                let opened = match outcome {
                    OpenedTextDocument::Editable {
                        document_id,
                        snapshot,
                    } => {
                        let meta = TextEditorMetaView::from_editable(&snapshot);
                        TextOpenUpdate::Editable {
                            document_id,
                            snapshot,
                            meta,
                        }
                    }
                    OpenedTextDocument::ReadOnlyTooLarge {
                        document,
                        initial_window,
                    } => {
                        let meta = TextEditorMetaView::from_read_only(&document, &initial_window);
                        TextOpenUpdate::ReadOnly {
                            document,
                            window: initial_window,
                            meta,
                        }
                    }
                    OpenedTextDocument::ReadOnlyProtected {
                        document,
                        initial_window,
                    } => {
                        let meta = TextEditorMetaView::from_read_only_protected(
                            &document,
                            &initial_window,
                        );
                        TextOpenUpdate::ReadOnly {
                            document,
                            window: initial_window,
                            meta,
                        }
                    }
                };
                let _ = self.output.send(Update::TextOpened(Box::new(opened)));
            }
            Ok(_) => {
                let _ = self.output.send(Update::TextError {
                    file_name,
                    message: "Unexpected response while opening text file.".into(),
                });
            }
            Err(error) => {
                let _ = self.output.send(Update::TextError {
                    file_name,
                    message: describe_editor_error(&error),
                });
            }
        }
    }

    async fn save_text_file(
        &mut self,
        document_id: &str,
        mode: TextDocumentSaveMode,
        close_after: bool,
    ) -> Result<(), String> {
        let cmd = save_text_command(self.client.session_id(), document_id, mode);
        match self.client.execute(&cmd).await {
            Ok(CoreEvent::TextDocumentSaved { snapshot, .. }) => {
                let _ = self.output.send(Update::TextSaved {
                    snapshot: Box::new(snapshot),
                    close_after,
                });
                self.refresh_folder(true).await?;
            }
            Ok(CoreEvent::TextDocumentExternalConflict {
                document_id,
                actual_state,
                ..
            }) => {
                let deleted = matches!(actual_state, ConflictActualState::Deleted);
                let _ = self.output.send(Update::TextConflict {
                    document_id,
                    deleted,
                    close_after,
                });
            }
            Ok(_) => {}
            Err(error) => {
                let _ = self
                    .output
                    .send(Update::Notice(describe_editor_error(&error)));
            }
        }
        Ok(())
    }

    async fn handle_text_editor(&mut self, value: Input) -> Result<(), String> {
        let session_id = self.client.session_id();
        match value {
            Input::OpenText(path) => self.open_text_file(&path).await,
            Input::ReadTextWindow { path, offset_bytes } => {
                let cmd = read_text_window_command(session_id, &path, offset_bytes, None);
                match self.client.execute(&cmd).await {
                    Ok(CoreEvent::TextWindowRead { window, .. }) => {
                        let window_label = format!(
                            "Showing {}–{} of {}",
                            format_byte_size(window.byte_offset),
                            format_byte_size(window.next_byte_offset),
                            format_byte_size(window.total_bytes),
                        );
                        let _ = self
                            .output
                            .send(Update::TextWindow(Box::new(TextWindowUpdate {
                                window,
                                window_label,
                            })));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        let _ = self
                            .output
                            .send(Update::Notice(describe_editor_error(&error)));
                    }
                }
            }
            Input::UpdateText {
                document_id,
                content,
            } => {
                let cmd = update_text_command(session_id, &document_id, content);
                match self.client.execute(&cmd).await {
                    Ok(CoreEvent::TextDocumentUpdated { snapshot, .. }) => {
                        let _ = self.output.send(Update::TextSynced(Box::new(snapshot)));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        let _ = self
                            .output
                            .send(Update::Notice(describe_editor_error(&error)));
                    }
                }
            }
            Input::UndoText(document_id) => {
                let cmd = undo_text_command(session_id, &document_id);
                match self.client.execute(&cmd).await {
                    Ok(CoreEvent::TextDocumentUpdated { snapshot, .. }) => {
                        let _ = self.output.send(Update::TextRestored(Box::new(snapshot)));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        let _ = self
                            .output
                            .send(Update::Notice(describe_editor_error(&error)));
                    }
                }
            }
            Input::RedoText(document_id) => {
                let cmd = redo_text_command(session_id, &document_id);
                match self.client.execute(&cmd).await {
                    Ok(CoreEvent::TextDocumentUpdated { snapshot, .. }) => {
                        let _ = self.output.send(Update::TextRestored(Box::new(snapshot)));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        let _ = self
                            .output
                            .send(Update::Notice(describe_editor_error(&error)));
                    }
                }
            }
            Input::SaveText {
                document_id,
                mode,
                close_after,
            } => {
                self.save_text_file(&document_id, mode, close_after).await?;
            }
            Input::CloseText(document_id) => {
                let cmd = close_text_command(session_id, &document_id);
                let _ = self.client.execute(&cmd).await;
            }
            _ => {}
        }
        Ok(())
    }

    async fn load_image_preview(
        &self,
        path: String,
        max_width: u32,
        max_height: u32,
        notice: Option<String>,
    ) -> Result<(), String> {
        let session_id = self.client.session_id();
        let file_name = entry_name(&path).to_owned();
        let metadata = match self
            .client
            .execute(&inspect_image_command(session_id, &path))
            .await
        {
            Ok(CoreEvent::ImageInspected { metadata, .. }) => metadata,
            Ok(_) => {
                let _ = self.output.send(Update::ImageError {
                    file_name,
                    message: "Unexpected response while inspecting image.".into(),
                });
                return Ok(());
            }
            Err(error) => {
                let _ = self.output.send(Update::ImageError {
                    file_name,
                    message: describe_editor_error(&error),
                });
                return Ok(());
            }
        };
        let request = viewer_preview_request(max_width, max_height);
        match self
            .client
            .execute(&load_image_preview_command(session_id, &path, request))
            .await
        {
            Ok(CoreEvent::ImagePreviewLoaded { preview, .. }) => {
                let meta = ImageViewerMetaView::from_metadata(&metadata);
                let _ = self
                    .output
                    .send(Update::ImageLoaded(Box::new(ImageViewUpdate {
                        path,
                        meta,
                        width: preview.width,
                        height: preview.height,
                        rgba_bytes: preview.rgba_bytes,
                        notice,
                    })));
            }
            Ok(_) => {
                let _ = self.output.send(Update::ImageError {
                    file_name,
                    message: "Unexpected response while loading image preview.".into(),
                });
            }
            Err(error) => {
                let _ = self.output.send(Update::ImageError {
                    file_name,
                    message: describe_editor_error(&error),
                });
            }
        }
        Ok(())
    }

    async fn rotate_and_reload_image(
        &mut self,
        path: String,
        direction: RotationDirection,
        max_width: u32,
        max_height: u32,
    ) -> Result<(), String> {
        let session_id = self.client.session_id();
        let file_name = entry_name(&path).to_owned();
        let cmd = rotate_image_command(session_id, &path, direction);
        match self.client.execute(&cmd).await {
            Ok(CoreEvent::ImageRotated { .. }) => {
                let label = match direction {
                    RotationDirection::Left90 => "Saved · rotated 90° left",
                    RotationDirection::Right90 => "Saved · rotated 90° right",
                };
                self.load_image_preview(path, max_width, max_height, Some(label.to_owned()))
                    .await?;
                self.refresh_folder(true).await?;
            }
            Ok(_) => {
                let _ = self.output.send(Update::ImageError {
                    file_name,
                    message: "Unexpected response while rotating image.".into(),
                });
            }
            Err(error) => {
                let _ = self.output.send(Update::ImageError {
                    file_name,
                    message: describe_editor_error(&error),
                });
            }
        }
        Ok(())
    }
}

fn describe_operation_error(error: &RemoteFailure) -> String {
    match error {
        RemoteFailure::Core(core_err) => {
            operation_error_message(core_err).unwrap_or_else(|| core_err.to_string())
        }
        RemoteFailure::Api { error, .. } => error.message.clone(),
        RemoteFailure::Transport(err) => err.message.clone(),
    }
}

fn describe_editor_error(error: &RemoteFailure) -> String {
    match error {
        RemoteFailure::Core(core_err) => text_error_message(core_err)
            .or_else(|| image_error_message(core_err))
            .or_else(|| operation_error_message(core_err))
            .unwrap_or_else(|| core_err.to_string()),
        RemoteFailure::Api { error, .. } => error.message.clone(),
        RemoteFailure::Transport(err) => err.message.clone(),
    }
}

fn split_local_path(path: &Path) -> Option<(PathBuf, String)> {
    let parent = path.parent()?;
    if parent.as_os_str().is_empty() {
        return None;
    }
    let name = path.file_name()?.to_str()?.to_owned();
    if name.is_empty() {
        return None;
    }
    Some((parent.to_path_buf(), name))
}

async fn browse(
    client: &Client,
    input: &mut Receiver<Input>,
    output: &mpsc::Sender<Update>,
    cancel: &TransferCancel,
) -> Result<(), String> {
    let mut updates = client.subscribe().map_err(|e| e.message)?;
    let snapshot = session(client, SessionAction::GetSnapshot).await?;
    let mut state = BrowseState {
        client,
        output,
        cancel,
        snapshot,
        folder: VirtualFolder::new(),
        visible: 32,
        pending_conflict: None,
    };
    let initial = state
        .folder
        .sync_session(&state.snapshot, state.visible, false)
        .ok_or("No active tab.")?;
    let first_update =
        drive_request(state.client, &state.snapshot, &mut state.folder, initial).await?;
    if output.send(Update::Folder(Box::new(first_update))).is_err() {
        return Ok(());
    }
    loop {
        tokio::select! {
            update = updates.recv() => {
                let event = update.map_err(|_| "Session ended on the phone. Pair again to reconnect.")?;
                match event {
                    SessionUpdate::FsChanged { own_change: true, .. } => {}
                    SessionUpdate::VolumesChanged { volumes } => {
                        let active_vol = state
                            .snapshot
                            .active_tab()
                            .map_or_else(VolumeId::primary, |tab| tab.volume_id.clone());
                        let views = StorageVolumeView::from_list(&volumes, &active_vol);
                        let _ = output.send(Update::Volumes(views));
                        state.refresh_folder(true).await?;
                    }
                    _ => {
                        state.refresh_folder(true).await?;
                    }
                }
            }
            value = input.recv() => match value {
                None => return Ok(()),
                Some(command) => state.handle_input(command).await?,
            }
        }
    }
}
