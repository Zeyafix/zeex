use std::sync::{Arc, mpsc};
use std::time::Duration;

use tokio::sync::Semaphore;
use tokio::sync::mpsc::Receiver;
use tokio::task::{AbortHandle, JoinSet};
use zeex_client::{Client, RemoteFailure, SessionUpdate};
use zeex_core::{
    CoreCommand, CoreEvent, DirectoryRange, MAX_DIRECTORY_ROWS, SessionAction, SessionSnapshot,
    TransferStatus, VolumeId,
};
use zeex_ui::{
    AcceptOutcome, FolderToolbar, Navigation, PendingRequest, RecoveryAction, StorageVolumeView,
    TRANSFER_PROGRESS_POLL_INTERVAL_MS, TransferProgressView, TrashEntryView, VirtualFolder,
    cancel_transfer_command, clear_clipboard_command, clear_thumbnail_disk_cache_command,
    create_directory_command, create_file_command, delete_trash_item_command, empty_trash_command,
    get_thumbnail_disk_cache_status_command, get_transfer_progress_command,
    inspect_entries_command, list_trash_command, list_volumes_command,
    load_entry_thumbnail_command, move_to_trash_command, remove_clipboard_entry_command,
    rename_command, restore_from_trash_command, start_clipboard_transfer_command,
    update_thumbnail_disk_cache_settings_command,
};

use super::editors::{self, EditorRefresh};
use super::image_cache::ClientImagePreviewCache;
use super::transfers::{
    TransferContext, TransferQueue, TransferRefresh, describe_operation_error, run_download,
    run_stage_external_open,
};
use super::{FolderUpdate, Input, TransferCancel, Update};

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
        restored_scroll: folder.restored_scroll(),
        window,
        scroll_to: final_scroll,
        revision_changed: any_revision_change,
    })
}

struct BrowseState<'a> {
    client: Arc<Client>,
    output: &'a mpsc::Sender<Update>,
    cancel: &'a TransferCancel,
    snapshot: SessionSnapshot,
    folder: VirtualFolder,
    visible: u32,
    transfers: TransferQueue,
    active_remote_transfer_id: Option<String>,
    thumbnail_slots: Arc<Semaphore>,
    thumbnail_tasks: JoinSet<()>,
    thumbnail_revision: String,
    image_task: Option<AbortHandle>,
    image_cache: Arc<ClientImagePreviewCache>,
}

impl BrowseState<'_> {
    fn active_volume_id(&self) -> VolumeId {
        self.snapshot
            .active_tab()
            .map_or_else(VolumeId::primary, |tab| tab.volume_id.clone())
    }

    fn cancel_image_task(&mut self) {
        if let Some(prev) = self.image_task.take() {
            prev.abort();
        }
    }
    fn transfer_context(&self) -> TransferContext<'_> {
        TransferContext {
            client: self.client.as_ref(),
            output: self.output,
            cancel: self.cancel,
        }
    }

    fn active_path(&self) -> String {
        self.snapshot
            .active_tab()
            .map_or_else(String::new, |tab| tab.current_path.clone())
    }

    async fn refresh_folder(&mut self, force_reload: bool) -> Result<(), String> {
        self.snapshot = session(self.client.as_ref(), SessionAction::GetSnapshot).await?;
        if let Some(request) = self
            .folder
            .sync_session(&self.snapshot, self.visible, force_reload)
        {
            let update = drive_request(
                self.client.as_ref(),
                &self.snapshot,
                &mut self.folder,
                request,
            )
            .await?;
            if update.revision_changed || self.thumbnail_revision != update.window.revision {
                self.thumbnail_tasks.abort_all();
                self.thumbnail_revision.clone_from(&update.window.revision);
            }
            let _ = self.output.send(Update::Folder(Box::new(update)));
        }
        Ok(())
    }

    async fn refresh_trash(&self) -> Result<(), String> {
        let volumes = fetch_volumes(self.client.as_ref()).await;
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

    async fn apply_transfer_refresh(&mut self, refresh: TransferRefresh) -> Result<(), String> {
        match refresh {
            TransferRefresh::None => Ok(()),
            TransferRefresh::Folder => self.refresh_folder(true).await,
            TransferRefresh::TrashAndFolder => {
                self.refresh_trash().await?;
                self.refresh_folder(true).await
            }
        }
    }

    async fn apply_editor_refresh(&mut self, refresh: EditorRefresh) -> Result<(), String> {
        match refresh {
            EditorRefresh::None => Ok(()),
            EditorRefresh::Navigation => {
                if let Ok(next) = session(self.client.as_ref(), SessionAction::GetSnapshot).await {
                    self.snapshot = next;
                    if let Some(navigation) = Navigation::from_session(&self.snapshot) {
                        let _ = self.output.send(Update::Navigation(Box::new(navigation)));
                    }
                }
                Ok(())
            }
            EditorRefresh::Folder => self.refresh_folder(true).await,
        }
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
                let vol = self.active_volume_id();
                self.image_cache.invalidate_path(&vol, &from_path);
                let cmd = rename_command(self.client.session_id(), &from_path, &new_name);
                if let Err(error) = self.client.execute(&cmd).await {
                    let _ = self
                        .output
                        .send(Update::Notice(describe_operation_error(&error)));
                }
                self.refresh_folder(true).await
            }
            Input::RemoveClipboardEntry(path) => {
                if let Err(error) = self
                    .client
                    .execute(&remove_clipboard_entry_command(
                        self.client.session_id(),
                        &path,
                    ))
                    .await
                {
                    let _ = self
                        .output
                        .send(Update::Notice(describe_operation_error(&error)));
                }
                self.refresh_folder(false).await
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
            Input::Paste => self.start_remote_paste().await,
            Input::CancelRemoteTransfer => {
                if let Some(transfer_id) = self.active_remote_transfer_id.clone() {
                    let cmd = cancel_transfer_command(
                        self.client.session_id().clone(),
                        Some(transfer_id),
                    );
                    if let Err(error) = self.client.execute(&cmd).await {
                        let _ = self
                            .output
                            .send(Update::Notice(describe_operation_error(&error)));
                    }
                }
                Ok(())
            }
            Input::DeleteSelected => self.delete_selected().await,
            _ => Ok(()),
        }
    }

    async fn start_remote_paste(&mut self) -> Result<(), String> {
        self.image_cache.clear();
        let cmd = start_clipboard_transfer_command(
            self.client.session_id().clone(),
            self.active_path(),
            None,
        );
        match self.client.execute(&cmd).await {
            Ok(CoreEvent::TransferStarted { progress, .. }) => {
                self.active_remote_transfer_id = Some(progress.transfer_id.clone());
                let _ = self.output.send(Update::RemoteTransferProgress(
                    TransferProgressView::from_progress(&progress),
                ));
                Ok(())
            }
            Ok(event) => {
                let refresh = self
                    .transfers
                    .handle_core_transfer_event(self.output, event, false);
                self.apply_transfer_refresh(refresh).await
            }
            Err(error) => {
                let _ = self
                    .output
                    .send(Update::Notice(describe_operation_error(&error)));
                self.refresh_folder(true).await
            }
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
        let vol = self.active_volume_id();
        self.image_cache.invalidate_paths(&vol, &paths);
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
                    Ok(event) => {
                        let refresh =
                            self.transfers
                                .handle_core_transfer_event(self.output, event, true);
                        self.apply_transfer_refresh(refresh).await
                    }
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
                let (ok, message) = match self.client.execute(&cmd).await {
                    Ok(_) => (true, String::from("Trash emptied.")),
                    Err(error) => (false, error.to_string()),
                };
                let _ = self.output.send(Update::TrashEmptyFinished { ok, message });
                self.refresh_trash().await
            }
            Input::ResolveConflict(resolution) => {
                let ctx = TransferContext {
                    client: self.client.as_ref(),
                    output: self.output,
                    cancel: self.cancel,
                };
                let (refresh, resumed_transfer_id) =
                    self.transfers.resolve_conflict(&ctx, resolution).await;
                if let Some(id) = resumed_transfer_id {
                    self.active_remote_transfer_id = Some(id);
                }
                self.apply_transfer_refresh(refresh).await
            }
            Input::CancelConflict => {
                let ctx = TransferContext {
                    client: self.client.as_ref(),
                    output: self.output,
                    cancel: self.cancel,
                };
                let refresh = self.transfers.cancel_conflict(&ctx).await;
                self.apply_transfer_refresh(refresh).await
            }
            _ => Ok(()),
        }
    }

    async fn send_pending(&mut self, pending: Option<PendingRequest>) -> Result<(), String> {
        if let Some(request) = pending {
            let update = drive_request(
                self.client.as_ref(),
                &self.snapshot,
                &mut self.folder,
                request,
            )
            .await?;
            if update.revision_changed || self.thumbnail_revision != update.window.revision {
                self.thumbnail_tasks.abort_all();
                self.thumbnail_revision.clone_from(&update.window.revision);
            }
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
                self.cancel_image_task();
                self.folder.remember_position(first);
                let next = self
                    .client
                    .execute(&action.command(self.client.session_id()))
                    .await;
                self.snapshot = match next {
                    Ok(
                        CoreEvent::SessionState { snapshot }
                        | CoreEvent::BackHandled { snapshot, .. }
                        | CoreEvent::NavigateUpHandled { snapshot, .. },
                    ) => snapshot,
                    other => {
                        if other.is_err() {
                            let _ = self.output.send(Update::Rejected);
                        }
                        session(self.client.as_ref(), SessionAction::GetSnapshot).await?
                    }
                };
                let pending = self.folder.sync_session(&self.snapshot, self.visible, true);
                self.send_pending(pending).await
            }
            Input::Action(action) => {
                if matches!(
                    action,
                    SessionAction::NavigateTo { .. }
                        | SessionAction::Back
                        | SessionAction::NavigateUp
                        | SessionAction::NavigateToBreadcrumb { .. }
                ) {
                    self.folder.remember_position(self.folder.first_visible());
                }
                let (next, force_reload) =
                    if let Ok(next) = session(self.client.as_ref(), action).await {
                        (next, false)
                    } else {
                        let _ = self.output.send(Update::Rejected);
                        (
                            session(self.client.as_ref(), SessionAction::GetSnapshot).await?,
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
                        session(self.client.as_ref(), SessionAction::SelectMany { paths }).await?;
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
            | Input::RemoveClipboardEntry(_)
            | Input::ClearClipboard
            | Input::Paste
            | Input::CancelRemoteTransfer
            | Input::DeleteSelected => self.handle_mutation(value).await,
            Input::ListTrash
            | Input::RestoreTrash(_)
            | Input::DeleteTrashPermanent(_)
            | Input::EmptyTrash
            | Input::ResolveConflict(_)
            | Input::CancelConflict => self.handle_trash_or_conflict(value).await,
            Input::UploadPaths(paths) => {
                self.image_cache.clear();
                let destination_dir = self.active_path();
                let ctx = TransferContext {
                    client: self.client.as_ref(),
                    output: self.output,
                    cancel: self.cancel,
                };
                let refresh = self
                    .transfers
                    .run_upload_queue(&ctx, destination_dir, paths, None, Vec::new())
                    .await;
                self.apply_transfer_refresh(refresh).await
            }
            Input::DownloadEntry {
                remote_path,
                folder,
                local_destination,
            } => {
                let ctx = self.transfer_context();
                run_download(&ctx, &remote_path, folder, &local_destination).await;
                Ok(())
            }
            Input::StageExternalOpen {
                remote_path,
                local_destination,
                choose_app,
            } => {
                let ctx = self.transfer_context();
                run_stage_external_open(&ctx, &remote_path, &local_destination, choose_app).await;
                Ok(())
            }
            other => self.handle_editor_or_enrichment_input(other).await,
        }
    }

    fn spawn_image_load(&mut self, params: editors::ImageLoadParams) {
        self.cancel_image_task();
        let client = Arc::clone(&self.client);
        let cache = Arc::clone(&self.image_cache);
        let output = self.output.clone();
        let volume_id = params.volume_id.clone();
        let max_width = params.max_width;
        let max_height = params.max_height;
        self.image_task = Some(
            tokio::spawn(async move {
                let siblings =
                    editors::load_image_preview(client.as_ref(), &cache, &output, params).await;
                if let Ok(next) = session(client.as_ref(), SessionAction::GetSnapshot).await
                    && let Some(navigation) = Navigation::from_session(&next)
                {
                    let _ = output.send(Update::Navigation(Box::new(navigation)));
                }
                if let Some(siblings) = siblings {
                    editors::prefetch_adjacent_siblings(
                        client.as_ref(),
                        &cache,
                        &volume_id,
                        &siblings,
                        zeex_core::ImageNavigationDirection::Next,
                        max_width,
                        max_height,
                    )
                    .await;
                }
            })
            .abort_handle(),
        );
    }

    fn spawn_image_step(&mut self, params: editors::ImageStepParams) {
        self.cancel_image_task();
        let client = Arc::clone(&self.client);
        let cache = Arc::clone(&self.image_cache);
        let output = self.output.clone();
        let volume_id = params.volume_id.clone();
        let direction = params.direction;
        let max_width = params.max_width;
        let max_height = params.max_height;
        self.image_task = Some(
            tokio::spawn(async move {
                let siblings =
                    editors::step_and_load_image(client.as_ref(), &cache, &output, params).await;
                if let Some(siblings) = siblings {
                    editors::prefetch_adjacent_siblings(
                        client.as_ref(),
                        &cache,
                        &volume_id,
                        &siblings,
                        direction,
                        max_width,
                        max_height,
                    )
                    .await;
                }
            })
            .abort_handle(),
        );
    }

    async fn handle_editor_or_enrichment_input(&mut self, value: Input) -> Result<(), String> {
        match value {
            Input::OpenText(_)
            | Input::GetOpenText(_)
            | Input::ReadTextWindow { .. }
            | Input::UpdateText { .. }
            | Input::UndoText(_)
            | Input::RedoText(_)
            | Input::SaveText { .. }
            | Input::CloseText(_) => {
                if matches!(value, Input::OpenText(_)) {
                    self.cancel_image_task();
                }
                let refresh =
                    editors::handle_text_editor(self.client.as_ref(), self.output, value).await;
                self.apply_editor_refresh(refresh).await
            }
            Input::OpenImage { .. } | Input::StepImage { .. } | Input::RotateImage { .. } => {
                self.handle_image_input(value).await
            }
            Input::InspectEntries {
                generation,
                revision,
                paths,
            } => {
                self.handle_inspect_entries(generation, revision, paths)
                    .await
            }
            Input::LoadThumbnail {
                generation,
                revision,
                path,
                max_size,
            } => {
                self.spawn_thumbnail_fetch(generation, revision, path, max_size);
                Ok(())
            }
            Input::GetThumbnailDiskCacheStatus => {
                let cmd = get_thumbnail_disk_cache_status_command(self.client.session_id());
                match self.client.execute(&cmd).await {
                    Ok(CoreEvent::ThumbnailDiskCacheStatusReported { status, .. }) => {
                        let _ = self.output.send(Update::ThumbnailDiskCacheStatus(status));
                    }
                    Err(err) => {
                        let _ = self
                            .output
                            .send(Update::ThumbnailDiskCacheError(err.to_string()));
                    }
                    _ => {}
                }
                Ok(())
            }
            Input::UpdateThumbnailDiskCacheSettings(settings) => {
                let cmd = update_thumbnail_disk_cache_settings_command(
                    self.client.session_id(),
                    settings,
                );
                match self.client.execute(&cmd).await {
                    Ok(CoreEvent::ThumbnailDiskCacheUpdated { status, .. }) => {
                        let _ = self.output.send(Update::ThumbnailDiskCacheStatus(status));
                    }
                    Err(err) => {
                        let _ = self
                            .output
                            .send(Update::ThumbnailDiskCacheError(err.to_string()));
                    }
                    _ => {}
                }
                Ok(())
            }
            Input::ClearThumbnailDiskCache => {
                let cmd = clear_thumbnail_disk_cache_command(self.client.session_id());
                match self.client.execute(&cmd).await {
                    Ok(CoreEvent::ThumbnailDiskCacheCleared {
                        removed_entries,
                        freed_bytes,
                        status,
                        ..
                    }) => {
                        let _ = self.output.send(Update::ThumbnailDiskCacheCleared {
                            removed_entries,
                            freed_bytes,
                            status,
                        });
                    }
                    Err(err) => {
                        let _ = self
                            .output
                            .send(Update::ThumbnailDiskCacheError(err.to_string()));
                    }
                    _ => {}
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn handle_image_input(&mut self, value: Input) -> Result<(), String> {
        match value {
            Input::OpenImage {
                request_id,
                path,
                max_width,
                max_height,
                reduced_motion,
            } => {
                let volume_id = self.active_volume_id();
                self.spawn_image_load(editors::ImageLoadParams {
                    request_id,
                    volume_id,
                    path,
                    known_siblings: None,
                    skip_open_view: false,
                    max_width,
                    max_height,
                    reduced_motion,
                    notice: None,
                });
                Ok(())
            }
            Input::StepImage {
                request_id,
                current_path,
                direction,
                steps,
                max_width,
                max_height,
                reduced_motion,
            } => {
                let volume_id = self.active_volume_id();
                self.spawn_image_step(editors::ImageStepParams {
                    request_id,
                    volume_id,
                    current_path,
                    direction,
                    steps,
                    max_width,
                    max_height,
                    reduced_motion,
                });
                Ok(())
            }
            Input::RotateImage {
                request_id,
                path,
                direction,
                max_width,
                max_height,
            } => {
                self.cancel_image_task();
                let volume_id = self.active_volume_id();
                let refresh = editors::rotate_and_reload_image(
                    self.client.as_ref(),
                    &self.image_cache,
                    self.output,
                    volume_id,
                    request_id,
                    path,
                    direction,
                    max_width,
                    max_height,
                )
                .await;
                self.apply_editor_refresh(refresh).await
            }
            _ => Ok(()),
        }
    }

    fn spawn_thumbnail_fetch(
        &mut self,
        generation: u64,
        revision: String,
        path: String,
        max_size: u32,
    ) {
        let matches_revision = self
            .folder
            .window()
            .is_some_and(|window| window.revision == revision);
        let Some(tab_id) = self.snapshot.active_tab().map(|tab| tab.tab_id.clone()) else {
            return;
        };
        if !matches_revision {
            return;
        }
        while self.thumbnail_tasks.try_join_next().is_some() {}
        let client = Arc::clone(&self.client);
        let output = self.output.clone();
        let slots = Arc::clone(&self.thumbnail_slots);
        self.thumbnail_tasks.spawn(async move {
            let Ok(_permit) = slots.acquire_owned().await else {
                return;
            };
            let cmd =
                load_entry_thumbnail_command(client.session_id(), &tab_id, path.clone(), max_size);
            match client.execute(&cmd).await {
                Ok(CoreEvent::EntryThumbnailLoaded { thumbnail, .. }) => {
                    let _ = output.send(Update::ThumbnailLoaded {
                        generation,
                        revision,
                        path: thumbnail.relative_path,
                        width: thumbnail.width,
                        height: thumbnail.height,
                        rgba_bytes: thumbnail.rgba_bytes,
                    });
                }
                _ => {
                    let _ = output.send(Update::ThumbnailFailed {
                        generation,
                        revision,
                        path,
                    });
                }
            }
        });
    }

    async fn handle_inspect_entries(
        &mut self,
        generation: u64,
        revision: String,
        paths: Vec<String>,
    ) -> Result<(), String> {
        let matches_revision = self
            .folder
            .window()
            .is_some_and(|window| window.revision == revision);
        let tab_id = self.snapshot.active_tab().map(|tab| tab.tab_id.clone());
        if !matches_revision || paths.is_empty() {
            return Ok(());
        }
        let Some(tab_id) = tab_id else {
            return Ok(());
        };
        let cmd = inspect_entries_command(self.client.session_id(), &tab_id, paths);
        if let Ok(CoreEvent::DirectoryEntriesInspected { entries, .. }) =
            self.client.execute(&cmd).await
        {
            let _ = self.folder.apply_entry_details(&entries);
            let _ = self.output.send(Update::EntryDetails {
                generation,
                revision,
                entries,
            });
        }
        Ok(())
    }
    async fn poll_remote_transfer(&mut self) -> Result<(), String> {
        let Some(transfer_id) = self.active_remote_transfer_id.clone() else {
            return Ok(());
        };
        let cmd =
            get_transfer_progress_command(self.client.session_id().clone(), Some(transfer_id));
        match self.client.execute(&cmd).await {
            Ok(CoreEvent::TransferProgressReported {
                progress: Some(progress),
                result,
                ..
            }) => {
                if progress.status.is_active() {
                    let _ = self.output.send(Update::RemoteTransferProgress(
                        TransferProgressView::from_progress(&progress),
                    ));
                    return Ok(());
                }
                self.active_remote_transfer_id = None;
                let _ = self.output.send(Update::RemoteTransferCleared);
                if let Some(event) = result {
                    let refresh =
                        self.transfers
                            .handle_core_transfer_event(self.output, *event, false);
                    return self.apply_transfer_refresh(refresh).await;
                }
                if progress.status == TransferStatus::Completed {
                    return self.refresh_folder(true).await;
                }
                Ok(())
            }
            Ok(CoreEvent::TransferProgressReported { progress: None, .. }) => {
                self.active_remote_transfer_id = None;
                let _ = self.output.send(Update::RemoteTransferCleared);
                Ok(())
            }
            Err(error) => {
                self.active_remote_transfer_id = None;
                let _ = self.output.send(Update::RemoteTransferCleared);
                let _ = self
                    .output
                    .send(Update::Notice(describe_operation_error(&error)));
                self.refresh_folder(true).await
            }
            _ => Ok(()),
        }
    }
}

pub(super) async fn browse(
    client: Arc<Client>,
    input: &mut Receiver<Input>,
    output: &mpsc::Sender<Update>,
    cancel: &TransferCancel,
) -> Result<(), String> {
    let mut updates = client.subscribe().map_err(|e| e.message)?;
    let snapshot = session(client.as_ref(), SessionAction::GetSnapshot).await?;
    let mut state = BrowseState {
        client: Arc::clone(&client),
        output,
        cancel,
        snapshot,
        folder: VirtualFolder::new(),
        visible: 32,
        transfers: TransferQueue::new(),
        active_remote_transfer_id: None,
        thumbnail_slots: Arc::new(Semaphore::new(2)),
        thumbnail_tasks: JoinSet::new(),
        thumbnail_revision: String::new(),
        image_task: None,
        image_cache: Arc::new(ClientImagePreviewCache::with_default_budget()),
    };
    let mut transfer_poll =
        tokio::time::interval(Duration::from_millis(TRANSFER_PROGRESS_POLL_INTERVAL_MS));
    transfer_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let initial = state
        .folder
        .sync_session(&state.snapshot, state.visible, false)
        .ok_or("No active tab.")?;
    let first_update = drive_request(
        state.client.as_ref(),
        &state.snapshot,
        &mut state.folder,
        initial,
    )
    .await?;
    state.thumbnail_revision = first_update.window.revision.clone();
    if output.send(Update::Folder(Box::new(first_update))).is_err() {
        return Ok(());
    }
    loop {
        tokio::select! {
            _ = transfer_poll.tick(), if state.active_remote_transfer_id.is_some() => {
                state.poll_remote_transfer().await?;
            }
            update = updates.recv() => {
                let event = update.map_err(|_| "Session ended on the phone. Pair again to reconnect.")?;
                match event {
                    SessionUpdate::FsChanged {
                        own_change: true,
                        affected_paths,
                        ..
                    } => {
                        let vol = state.active_volume_id();
                        if affected_paths.is_empty() {
                            state.image_cache.clear();
                        } else {
                            state.image_cache.invalidate_paths(&vol, &affected_paths);
                        }
                    }
                    SessionUpdate::FsChanged {
                        own_change: false,
                        affected_paths,
                        ..
                    } => {
                        let vol = state.active_volume_id();
                        if affected_paths.is_empty() {
                            state.image_cache.clear();
                        } else {
                            state.image_cache.invalidate_paths(&vol, &affected_paths);
                        }
                        state.refresh_folder(true).await?;
                    }
                    SessionUpdate::VolumesChanged { volumes } => {
                        state.image_cache.clear();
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
