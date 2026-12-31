mod browse;
mod editors;
mod image_cache;
mod pairing;
mod transfers;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use tokio::sync::Notify;
use tokio::sync::mpsc::Sender;
use zeex_core::{
    ConflictResolution, DirectoryEntryDetails, ImageAnimationFrame, ImageNavigationDirection,
    ImageSiblings, ReadOnlyTextDocument, RotationDirection, SessionAction, TextDocumentSaveMode,
    TextEditorSnapshot, TextWindow, ThumbnailDiskCacheSettings, ThumbnailDiskCacheStatus,
    TrashItemId,
};
use zeex_ui::{
    ConflictDialogView, FolderToolbar, FolderWindow, ImageViewerMetaView, Navigation,
    NavigationAction, StorageVolumeView, TextEditorMetaView, TransferProgressView, TrashEntryView,
};

#[allow(unused_imports)]
pub(super) use pairing::PairingValidationError;
#[cfg(windows)]
pub(super) use pairing::{LanDiscovery, PairingMethod};
pub(super) use pairing::{
    ManualPendingDisplay, Pairing, PairingFocusTarget, QrDisplay, TransportMode,
    validate_manual_address,
};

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
    pub request_id: u64,
    pub path: String,
    pub meta: ImageViewerMetaView,
    pub siblings: Option<ImageSiblings>,
    pub width: u32,
    pub height: u32,
    pub frames: Vec<ImageAnimationFrame>,
    pub total_frame_count: u32,
    pub loop_count: Option<u32>,
    pub truncated: bool,
    pub static_fallback: bool,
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
    RemoveClipboardEntry(String),
    ClearClipboard,
    Paste,
    CancelRemoteTransfer,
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
    StageExternalOpen {
        remote_path: String,
        local_destination: PathBuf,
        choose_app: bool,
    },
    OpenText(String),
    GetOpenText(String),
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
        request_id: u64,
        path: String,
        max_width: u32,
        max_height: u32,
        reduced_motion: bool,
    },
    StepImage {
        request_id: u64,
        current_path: String,
        direction: ImageNavigationDirection,
        steps: u32,
        max_width: u32,
        max_height: u32,
        reduced_motion: bool,
    },
    RotateImage {
        request_id: u64,
        path: String,
        direction: RotationDirection,
        max_width: u32,
        max_height: u32,
    },
    InspectEntries {
        generation: u64,
        revision: String,
        paths: Vec<String>,
    },
    LoadThumbnail {
        generation: u64,
        revision: String,
        path: String,
        max_size: u32,
    },
    GetThumbnailDiskCacheStatus,
    UpdateThumbnailDiskCacheSettings(ThumbnailDiskCacheSettings),
    ClearThumbnailDiskCache,
}

pub(super) struct FolderUpdate {
    pub window: FolderWindow,
    pub navigation: Navigation,
    pub toolbar: FolderToolbar,
    pub volumes: Vec<StorageVolumeView>,
    pub first: u32,
    pub restored_scroll: bool,
    pub scroll_to: Option<u32>,
    pub revision_changed: bool,
}

pub(super) enum Update {
    QrChallenge(QrDisplay),
    ManualPending(ManualPendingDisplay),
    Connected(ConnectedPolicy),
    Folder(Box<FolderUpdate>),
    Navigation(Box<Navigation>),
    EntryDetails {
        generation: u64,
        revision: String,
        entries: Vec<DirectoryEntryDetails>,
    },
    ThumbnailLoaded {
        generation: u64,
        revision: String,
        path: String,
        width: u32,
        height: u32,
        rgba_bytes: Vec<u8>,
    },
    ThumbnailFailed {
        generation: u64,
        revision: String,
        path: String,
    },
    ThumbnailDiskCacheStatus(ThumbnailDiskCacheStatus),
    ThumbnailDiskCacheCleared {
        removed_entries: u64,
        freed_bytes: u64,
        status: ThumbnailDiskCacheStatus,
    },
    ThumbnailDiskCacheError(String),
    Volumes(Vec<StorageVolumeView>),
    Trash(Vec<TrashEntryView>),
    TrashEmptyFinished {
        ok: bool,
        message: String,
    },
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
    RemoteTransferProgress(TransferProgressView),
    RemoteTransferCleared,
    TransferFinished(String),
    ExternalOpenReady {
        local_path: PathBuf,
        file_name: String,
        choose_app: bool,
    },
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
    ImageBoundary {
        request_id: u64,
        direction: ImageNavigationDirection,
        siblings: ImageSiblings,
    },
    ImageError {
        request_id: u64,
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

    async fn cancelled(&self) {
        self.notify.notified().await;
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
                let Some(client) = pairing::connect(pair, &outgoing, &mut stopped).await? else {
                    return Ok(());
                };
                let policy = ConnectedPolicy {
                    url: raw_url,
                    transport,
                    fingerprint: client.pinned_fingerprint(),
                    session_id: client.session_id().as_str().to_owned(),
                };
                let client = Arc::new(client);
                let _ = outgoing.send(Update::Connected(policy));
                let result = {
                    let browse_client = Arc::clone(&client);
                    tokio::select! {
                        value = browse::browse(browse_client, &mut incoming, &outgoing, &cancel_worker) => value,
                        _ = &mut stopped => Ok(()),
                    }
                };
                tokio::task::yield_now().await;
                if let Ok(client) = Arc::try_unwrap(client) {
                    client.disconnect().await;
                }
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
