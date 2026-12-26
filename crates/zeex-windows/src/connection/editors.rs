use std::sync::mpsc;

use zeex_client::{Client, RemoteFailure};
use zeex_core::{
    ConflictActualState, CoreEvent, DEFAULT_ANIMATION_FRAME_DELAY_MS, ImageAnimationFrame,
    OpenedTextDocument, RotationDirection, TextDocumentSaveMode,
};
use zeex_ui::{
    ImageViewerMetaView, TextEditorMetaView, close_text_command, entry_name, format_byte_size,
    get_text_document_command, image_error_message, inspect_image_command,
    load_image_animation_command, load_image_preview_command, open_image_view_command,
    open_text_command, operation_error_message, read_text_window_command, redo_text_command,
    rotate_image_command, save_text_command, text_error_message, undo_text_command,
    update_text_command, viewer_preview_request,
};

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
            ..
        }) => {
            let meta = TextEditorMetaView::from_editable(&snapshot);
            let _ = output.send(Update::TextOpened(Box::new(TextOpenUpdate::Editable {
                document_id,
                snapshot,
                meta,
            })));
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

async fn load_animated_image_preview(
    client: &Client,
    output: &mpsc::Sender<Update>,
    path: String,
    meta: ImageViewerMetaView,
    request: zeex_core::PreviewRequest,
    reduced_motion: bool,
    notice: Option<String>,
) {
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
                path,
                meta,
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
                file_name,
                message: "Unexpected response while loading animated image.".into(),
            });
        }
        Err(error) => {
            let _ = output.send(Update::ImageError {
                file_name,
                message: describe_editor_error(&error),
            });
        }
    }
}

pub(super) async fn load_image_preview(
    client: &Client,
    output: &mpsc::Sender<Update>,
    path: String,
    max_width: u32,
    max_height: u32,
    reduced_motion: bool,
    notice: Option<String>,
) {
    let session_id = client.session_id();
    let file_name = entry_name(&path).to_owned();
    let metadata = match client
        .execute(&inspect_image_command(session_id, &path))
        .await
    {
        Ok(CoreEvent::ImageInspected { metadata, .. }) => metadata,
        Ok(_) => {
            let _ = output.send(Update::ImageError {
                file_name,
                message: "Unexpected response while inspecting image.".into(),
            });
            return;
        }
        Err(error) => {
            let _ = output.send(Update::ImageError {
                file_name,
                message: describe_editor_error(&error),
            });
            return;
        }
    };
    let _ = client
        .execute(&open_image_view_command(session_id, &path))
        .await;
    let request = viewer_preview_request(max_width, max_height);
    let meta = ImageViewerMetaView::from_metadata(&metadata);
    if metadata.is_animated && metadata.format.supports_animation() {
        load_animated_image_preview(client, output, path, meta, request, reduced_motion, notice)
            .await;
        return;
    }

    match client
        .execute(&load_image_preview_command(session_id, &path, request))
        .await
    {
        Ok(CoreEvent::ImagePreviewLoaded { preview, .. }) => {
            let _ = output.send(Update::ImageLoaded(Box::new(ImageViewUpdate {
                path,
                meta,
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
        Ok(_) => {
            let _ = output.send(Update::ImageError {
                file_name,
                message: "Unexpected response while loading image preview.".into(),
            });
        }
        Err(error) => {
            let _ = output.send(Update::ImageError {
                file_name,
                message: describe_editor_error(&error),
            });
        }
    }
}

pub(super) async fn rotate_and_reload_image(
    client: &Client,
    output: &mpsc::Sender<Update>,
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
            let label = match direction {
                RotationDirection::Left90 => "Saved · rotated 90° left",
                RotationDirection::Right90 => "Saved · rotated 90° right",
            };
            load_image_preview(
                client,
                output,
                path,
                max_width,
                max_height,
                false,
                Some(label.to_owned()),
            )
            .await;
            EditorRefresh::Folder
        }
        Ok(_) => {
            let _ = output.send(Update::ImageError {
                file_name,
                message: "Unexpected response while rotating image.".into(),
            });
            EditorRefresh::None
        }
        Err(error) => {
            let _ = output.send(Update::ImageError {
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
