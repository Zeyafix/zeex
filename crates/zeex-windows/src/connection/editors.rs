use std::sync::mpsc;

use zeex_client::{Client, RemoteFailure};
use zeex_core::{
    ConflictActualState, CoreEvent, DEFAULT_ANIMATION_FRAME_DELAY_MS, ImageAnimationFrame,
    ImageMetadata, ImageNavigationDirection, ImageSiblings, OpenedTextDocument, PreviewRequest,
    RotationDirection, TextDocumentSaveMode, VolumeId,
};
use zeex_ui::{
    ImageViewerMetaView, TextEditorMetaView, close_text_command, entry_name, format_byte_size,
    get_text_document_command, image_error_message, inspect_image_command,
    load_image_animation_command, load_image_preview_command, open_image_view_command,
    open_text_command, operation_error_message, read_text_window_command, redo_text_command,
    resolve_image_siblings_command, rotate_image_command, save_text_command,
    step_image_sibling_command, text_error_message, undo_text_command, update_text_command,
    viewer_preview_request,
};

use super::image_cache::ClientImagePreviewCache;
use super::{ImageViewUpdate, Input, TextOpenUpdate, TextWindowUpdate, Update};

pub(super) enum EditorRefresh {
    None,
    Navigation,
    Folder,
}

async fn get_open_text_file(client: &Client, output: &mpsc::Sender<Update>, document_id: &str) {
    let cmd = get_text_document_command(client.session_id(), document_id);
    match client.execute(&cmd).await {
        Ok(CoreEvent::TextDocumentUpdated {
            document_id,
            snapshot,
            external_conflict,
            ..
        }) => {
            let meta = TextEditorMetaView::from_editable(&snapshot);
            let doc_id = document_id.clone();
            let _ = output.send(Update::TextOpened(Box::new(TextOpenUpdate::Editable {
                document_id,
                snapshot,
                meta,
            })));
            if let Some(actual) = external_conflict {
                let _ = output.send(Update::TextConflict {
                    document_id: doc_id,
                    deleted: matches!(actual, ConflictActualState::Deleted),
                    close_after: false,
                });
            }
        }
        Ok(_) => {
            let _ = output.send(Update::TextError {
                file_name: document_id.to_owned(),
                message: "Unexpected response while restoring open text file.".into(),
            });
        }
        Err(error) => {
            let _ = output.send(Update::TextError {
                file_name: document_id.to_owned(),
                message: describe_editor_error(&error),
            });
        }
    }
}

async fn open_text_file(client: &Client, output: &mpsc::Sender<Update>, path: &str) {
    let session_id = client.session_id();
    let file_name = entry_name(path).to_owned();
    let cmd = open_text_command(session_id, path, None, None);
    match client.execute(&cmd).await {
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
                    let meta =
                        TextEditorMetaView::from_read_only_protected(&document, &initial_window);
                    TextOpenUpdate::ReadOnly {
                        document,
                        window: initial_window,
                        meta,
                    }
                }
            };
            let _ = output.send(Update::TextOpened(Box::new(opened)));
        }
        Ok(_) => {
            let _ = output.send(Update::TextError {
                file_name,
                message: "Unexpected response while opening text file.".into(),
            });
        }
        Err(error) => {
            let _ = output.send(Update::TextError {
                file_name,
                message: describe_editor_error(&error),
            });
        }
    }
}

async fn save_text_file(
    client: &Client,
    output: &mpsc::Sender<Update>,
    document_id: &str,
    mode: TextDocumentSaveMode,
    close_after: bool,
) -> EditorRefresh {
    let cmd = save_text_command(client.session_id(), document_id, mode);
    match client.execute(&cmd).await {
        Ok(CoreEvent::TextDocumentSaved { snapshot, .. }) => {
            let _ = output.send(Update::TextSaved {
                snapshot: Box::new(snapshot),
                close_after,
            });
            EditorRefresh::Folder
        }
        Ok(CoreEvent::TextDocumentExternalConflict {
            document_id,
            actual_state,
            ..
        }) => {
            let deleted = matches!(actual_state, ConflictActualState::Deleted);
            let _ = output.send(Update::TextConflict {
                document_id,
                deleted,
                close_after,
            });
            EditorRefresh::None
        }
        Ok(_) => EditorRefresh::None,
        Err(error) => {
            let _ = output.send(Update::Notice(describe_editor_error(&error)));
            EditorRefresh::None
        }
    }
}

pub(super) async fn handle_text_editor(
    client: &Client,
    output: &mpsc::Sender<Update>,
    value: Input,
) -> EditorRefresh {
    let session_id = client.session_id();
    match value {
        Input::OpenText(path) => {
            open_text_file(client, output, &path).await;
            EditorRefresh::Navigation
        }
        Input::GetOpenText(document_id) => {
            get_open_text_file(client, output, &document_id).await;
            EditorRefresh::None
        }
        Input::ReadTextWindow { path, offset_bytes } => {
            let cmd = read_text_window_command(session_id, &path, offset_bytes, None);
            match client.execute(&cmd).await {
                Ok(CoreEvent::TextWindowRead { window, .. }) => {
                    let window_label = format!(
                        "Showing {}–{} of {}",
                        format_byte_size(window.byte_offset),
                        format_byte_size(window.next_byte_offset),
                        format_byte_size(window.total_bytes),
                    );
                    let _ = output.send(Update::TextWindow(Box::new(TextWindowUpdate {
                        window,
                        window_label,
                    })));
                }
                Ok(_) => {}
                Err(error) => {
                    let _ = output.send(Update::Notice(describe_editor_error(&error)));
                }
            }
            EditorRefresh::Navigation
        }
        Input::UpdateText {
            document_id,
            content,
        } => {
            let cmd = update_text_command(session_id, &document_id, content);
            match client.execute(&cmd).await {
                Ok(CoreEvent::TextDocumentUpdated { snapshot, .. }) => {
                    let _ = output.send(Update::TextSynced(Box::new(snapshot)));
                }
                Ok(_) => {}
                Err(error) => {
                    let _ = output.send(Update::Notice(describe_editor_error(&error)));
                }
            }
            EditorRefresh::Navigation
        }
        Input::UndoText(document_id) => {
            let cmd = undo_text_command(session_id, &document_id);
            match client.execute(&cmd).await {
                Ok(CoreEvent::TextDocumentUpdated { snapshot, .. }) => {
                    let _ = output.send(Update::TextRestored(Box::new(snapshot)));
                }
                Ok(_) => {}
                Err(error) => {
                    let _ = output.send(Update::Notice(describe_editor_error(&error)));
                }
            }
            EditorRefresh::Navigation
        }
        Input::RedoText(document_id) => {
            let cmd = redo_text_command(session_id, &document_id);
            match client.execute(&cmd).await {
                Ok(CoreEvent::TextDocumentUpdated { snapshot, .. }) => {
                    let _ = output.send(Update::TextRestored(Box::new(snapshot)));
                }
                Ok(_) => {}
                Err(error) => {
                    let _ = output.send(Update::Notice(describe_editor_error(&error)));
                }
            }
            EditorRefresh::Navigation
        }
        Input::SaveText {
            document_id,
            mode,
            close_after,
        } => save_text_file(client, output, &document_id, mode, close_after).await,
        Input::CloseText(document_id) => {
            let cmd = close_text_command(session_id, &document_id);
            let _ = client.execute(&cmd).await;
            EditorRefresh::Navigation
        }
        _ => EditorRefresh::None,
    }
}

pub(super) struct ImageLoadParams {
    pub request_id: u64,
    pub volume_id: VolumeId,
    pub path: String,
    pub known_siblings: Option<ImageSiblings>,
    pub skip_open_view: bool,
    pub max_width: u32,
    pub max_height: u32,
    pub reduced_motion: bool,
    pub notice: Option<String>,
}

fn estimate_preview_bytes(meta: &ImageMetadata, request: PreviewRequest) -> Option<usize> {
    let clamped = request.clamped();
    let w = meta.display_width.max(1);
    let h = meta.display_height.max(1);
    let (target_w, target_h) = if w <= clamped.max_width && h <= clamped.max_height {
        (w, h)
    } else {
        let ratio_x = f64::from(clamped.max_width) / f64::from(w);
        let ratio_y = f64::from(clamped.max_height) / f64::from(h);
        let factor = ratio_x.min(ratio_y);
        let out_width = (f64::from(w) * factor).round().max(1.0);
        let out_height = (f64::from(h) * factor).round().max(1.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        (out_width as u32, out_height as u32)
    };
    usize::try_from(target_w)
        .ok()?
        .checked_mul(usize::try_from(target_h).ok()?)?
        .checked_mul(4)
}

fn prefetch_sibling_order(
    siblings: &ImageSiblings,
    preferred: ImageNavigationDirection,
) -> Vec<String> {
    let pair = match preferred {
        ImageNavigationDirection::Next => [
            siblings.next_path.as_deref(),
            siblings.previous_path.as_deref(),
        ],
        ImageNavigationDirection::Previous => [
            siblings.previous_path.as_deref(),
            siblings.next_path.as_deref(),
        ],
    };
    let mut out = Vec::with_capacity(2);
    for candidate in pair.into_iter().flatten() {
        if candidate != siblings.current_path && !out.iter().any(|item| item == candidate) {
            out.push(candidate.to_owned());
        }
    }
    out
}

pub(super) async fn prefetch_adjacent_siblings(
    client: &Client,
    cache: &ClientImagePreviewCache,
    volume_id: &VolumeId,
    siblings: &ImageSiblings,
    preferred: ImageNavigationDirection,
    max_width: u32,
    max_height: u32,
) {
    let request = viewer_preview_request(max_width, max_height);
    let max_entry_bytes = cache.max_bytes() / 2;
    if max_entry_bytes == 0 {
        return;
    }
    let session_id = client.session_id();
    for path in prefetch_sibling_order(siblings, preferred) {
        let Ok(CoreEvent::ImageInspected { metadata, .. }) = client
            .execute(&inspect_image_command(session_id, &path))
            .await
        else {
            continue;
        };
        if metadata.is_animated && metadata.format.supports_animation() {
            continue;
        }
        if cache.contains(volume_id, &path, request, metadata.revision) {
            continue;
        }
        if estimate_preview_bytes(&metadata, request).is_none_or(|bytes| bytes > max_entry_bytes) {
            continue;
        }
        if let Ok(CoreEvent::ImagePreviewLoaded { preview, .. }) = client
            .execute(&load_image_preview_command(session_id, &path, request))
            .await
            && preview.rgba_bytes.len() <= max_entry_bytes
        {
            let _ = cache.insert(volume_id, &path, request, preview);
        }
    }
}

async fn load_animated_image_preview(
    client: &Client,
    output: &mpsc::Sender<Update>,
    params: ImageLoadParams,
    meta: ImageViewerMetaView,
    siblings: Option<ImageSiblings>,
    request: zeex_core::PreviewRequest,
) {
    let ImageLoadParams {
        request_id,
        path,
        reduced_motion,
        notice,
        ..
    } = params;
    let file_name = entry_name(&path).to_owned();
    match client
        .execute(&load_image_animation_command(
            client.session_id(),
            &path,
            request,
            reduced_motion,
        ))
        .await
    {
        Ok(CoreEvent::ImageAnimationLoaded { animation, .. }) => {
            let _ = output.send(Update::ImageLoaded(Box::new(ImageViewUpdate {
                request_id,
                path,
                meta,
                siblings,
                width: animation.width,
                height: animation.height,
                frames: animation.frames,
                total_frame_count: animation.total_frame_count,
                loop_count: animation.loop_count,
                truncated: animation.truncated,
                static_fallback: animation.static_fallback,
                notice,
            })));
        }
        Ok(_) => {
            let _ = output.send(Update::ImageError {
                request_id,
                file_name,
                message: "Unexpected response while loading animated image.".into(),
            });
        }
        Err(error) => {
            let _ = output.send(Update::ImageError {
                request_id,
                file_name,
                message: describe_editor_error(&error),
            });
        }
    }
}

fn send_static_image_update(
    output: &mpsc::Sender<Update>,
    request_id: u64,
    path: String,
    meta: ImageViewerMetaView,
    siblings: Option<ImageSiblings>,
    preview: zeex_core::ImagePreview,
    notice: Option<String>,
) {
    let _ = output.send(Update::ImageLoaded(Box::new(ImageViewUpdate {
        request_id,
        path,
        meta,
        siblings,
        width: preview.width,
        height: preview.height,
        frames: vec![ImageAnimationFrame {
            rgba_bytes: preview.rgba_bytes,
            delay_ms: DEFAULT_ANIMATION_FRAME_DELAY_MS,
        }],
        total_frame_count: 1,
        loop_count: Some(1),
        truncated: false,
        static_fallback: false,
        notice,
    })));
}

pub(super) async fn load_image_preview(
    client: &Client,
    cache: &ClientImagePreviewCache,
    output: &mpsc::Sender<Update>,
    params: ImageLoadParams,
) -> Option<ImageSiblings> {
    let session_id = client.session_id();
    let request_id = params.request_id;
    let volume_id = params.volume_id.clone();
    let file_name = entry_name(&params.path).to_owned();
    let metadata = match client
        .execute(&inspect_image_command(session_id, &params.path))
        .await
    {
        Ok(CoreEvent::ImageInspected { metadata, .. }) => metadata,
        Ok(_) => {
            let _ = output.send(Update::ImageError {
                request_id,
                file_name,
                message: "Unexpected response while inspecting image.".into(),
            });
            return None;
        }
        Err(error) => {
            let _ = output.send(Update::ImageError {
                request_id,
                file_name,
                message: describe_editor_error(&error),
            });
            return None;
        }
    };
    if !params.skip_open_view {
        let _ = client
            .execute(&open_image_view_command(session_id, &params.path))
            .await;
    }
    let siblings = match params.known_siblings.clone() {
        Some(known) => Some(known),
        None => match client
            .execute(&resolve_image_siblings_command(session_id, &params.path))
            .await
        {
            Ok(CoreEvent::ImageSiblingsResolved { siblings, .. }) => Some(siblings),
            _ => None,
        },
    };
    let request = viewer_preview_request(params.max_width, params.max_height);
    let meta = ImageViewerMetaView::from_metadata(&metadata);
    if metadata.is_animated && metadata.format.supports_animation() {
        load_animated_image_preview(client, output, params, meta, siblings.clone(), request).await;
        return siblings;
    }

    if let Some(cached) = cache.get(&volume_id, &params.path, request, metadata.revision) {
        send_static_image_update(
            output,
            request_id,
            params.path,
            meta,
            siblings.clone(),
            cached,
            params.notice,
        );
        return siblings;
    }

    match client
        .execute(&load_image_preview_command(
            session_id,
            &params.path,
            request,
        ))
        .await
    {
        Ok(CoreEvent::ImagePreviewLoaded { preview, .. }) => {
            let _ = cache.insert(&volume_id, &params.path, request, preview.clone());
            send_static_image_update(
                output,
                request_id,
                params.path,
                meta,
                siblings.clone(),
                preview,
                params.notice,
            );
            siblings
        }
        Ok(_) => {
            let _ = output.send(Update::ImageError {
                request_id,
                file_name,
                message: "Unexpected response while loading image preview.".into(),
            });
            None
        }
        Err(error) => {
            let _ = output.send(Update::ImageError {
                request_id,
                file_name,
                message: describe_editor_error(&error),
            });
            None
        }
    }
}

pub(super) struct ImageStepParams {
    pub request_id: u64,
    pub volume_id: VolumeId,
    pub current_path: String,
    pub direction: ImageNavigationDirection,
    pub steps: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub reduced_motion: bool,
}

pub(super) async fn step_and_load_image(
    client: &Client,
    cache: &ClientImagePreviewCache,
    output: &mpsc::Sender<Update>,
    params: ImageStepParams,
) -> Option<ImageSiblings> {
    let ImageStepParams {
        request_id,
        volume_id,
        current_path,
        direction,
        steps,
        max_width,
        max_height,
        reduced_motion,
    } = params;
    let total_steps = steps.max(1);
    let mut cursor = current_path.clone();
    let mut resolved_target: Option<String> = None;
    let mut resolved_siblings: Option<ImageSiblings> = None;

    for step_idx in 0..total_steps {
        let cmd = step_image_sibling_command(client.session_id(), &cursor, direction);
        match client.execute(&cmd).await {
            Ok(CoreEvent::ImageSiblingStepped {
                target_path: Some(next_path),
                siblings,
                ..
            }) => {
                cursor.clone_from(&next_path);
                resolved_target = Some(next_path);
                resolved_siblings = Some(siblings);
            }
            Ok(CoreEvent::ImageSiblingStepped {
                target_path: None,
                siblings,
                ..
            }) => {
                if step_idx == 0 {
                    let _ = output.send(Update::ImageBoundary {
                        request_id,
                        direction,
                        siblings,
                    });
                    return None;
                }
                resolved_siblings = Some(siblings);
                break;
            }
            Ok(_) => {
                let _ = output.send(Update::ImageError {
                    request_id,
                    file_name: entry_name(&cursor).to_owned(),
                    message: "Unexpected response while navigating images.".into(),
                });
                return None;
            }
            Err(error) => {
                let _ = output.send(Update::ImageError {
                    request_id,
                    file_name: entry_name(&cursor).to_owned(),
                    message: describe_editor_error(&error),
                });
                return None;
            }
        }
    }

    let next_path = resolved_target?;
    load_image_preview(
        client,
        cache,
        output,
        ImageLoadParams {
            request_id,
            volume_id,
            path: next_path,
            known_siblings: resolved_siblings,
            skip_open_view: true,
            max_width,
            max_height,
            reduced_motion,
            notice: None,
        },
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn rotate_and_reload_image(
    client: &Client,
    cache: &ClientImagePreviewCache,
    output: &mpsc::Sender<Update>,
    volume_id: VolumeId,
    request_id: u64,
    path: String,
    direction: RotationDirection,
    max_width: u32,
    max_height: u32,
) -> EditorRefresh {
    let session_id = client.session_id();
    let file_name = entry_name(&path).to_owned();
    let cmd = rotate_image_command(session_id, &path, direction);
    match client.execute(&cmd).await {
        Ok(CoreEvent::ImageRotated { .. }) => {
            cache.invalidate_path(&volume_id, &path);
            let label = match direction {
                RotationDirection::Left90 => "Saved · rotated 90° left",
                RotationDirection::Right90 => "Saved · rotated 90° right",
            };
            let _ = load_image_preview(
                client,
                cache,
                output,
                ImageLoadParams {
                    request_id,
                    volume_id,
                    path,
                    known_siblings: None,
                    skip_open_view: true,
                    max_width,
                    max_height,
                    reduced_motion: false,
                    notice: Some(label.to_owned()),
                },
            )
            .await;
            EditorRefresh::Folder
        }
        Ok(_) => {
            let _ = output.send(Update::ImageError {
                request_id,
                file_name,
                message: "Unexpected response while rotating image.".into(),
            });
            EditorRefresh::None
        }
        Err(error) => {
            let _ = output.send(Update::ImageError {
                request_id,
                file_name,
                message: describe_editor_error(&error),
            });
            EditorRefresh::None
        }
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
