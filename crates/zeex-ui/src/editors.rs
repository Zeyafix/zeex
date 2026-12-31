use serde::{Deserialize, Serialize};
use zeex_core::{
    CoreCommand, ImageFormat, ImageMetadata, LineEndingStyle, MAX_PREVIEW_DIMENSION,
    PathProtection, PreviewRequest, ReadOnlyTextDocument, RotationDirection, SessionAction,
    SessionId, TextDocumentSaveMode, TextEditorSnapshot, TextSearchTarget, TextWindow, ZeexError,
    is_txt_file_name,
};

use crate::{entry_name, format_byte_size};

pub const MIN_VIEWER_PREVIEW_DIM: u32 = 256;
pub const MAX_VIEWER_PREVIEW_DIM: u32 = 1_600;

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum FileViewerKind {
    Text,
    Image,
}

#[must_use]
pub fn file_viewer_kind(name: &str) -> Option<FileViewerKind> {
    if is_txt_file_name(name) {
        return Some(FileViewerKind::Text);
    }
    let (stem, extension) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    if ImageFormat::from_extension(extension).is_some() {
        return Some(FileViewerKind::Image);
    }
    None
}

#[must_use]
pub const fn line_ending_label(style: LineEndingStyle) -> &'static str {
    match style {
        LineEndingStyle::Crlf => "CRLF",
        LineEndingStyle::Lf | LineEndingStyle::None => "LF",
    }
}

#[must_use]
pub const fn image_format_label(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "PNG",
        ImageFormat::Jpeg => "JPEG",
        ImageFormat::Webp => "WebP",
        ImageFormat::Avif => "AVIF",
        ImageFormat::Heif => "HEIF",
        ImageFormat::Gif => "GIF",
        ImageFormat::Svg => "SVG",
    }
}

#[must_use]
pub fn viewer_preview_request(viewport_width_px: u32, viewport_height_px: u32) -> PreviewRequest {
    let cap = MAX_VIEWER_PREVIEW_DIM.min(MAX_PREVIEW_DIMENSION);
    let max_width = viewport_width_px.clamp(MIN_VIEWER_PREVIEW_DIM, cap);
    let max_height = viewport_height_px.clamp(MIN_VIEWER_PREVIEW_DIM, cap);
    PreviewRequest::new(max_width, max_height).clamped()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TextEditorMetaView {
    pub file_name: String,
    pub relative_path: String,
    pub encoding_label: String,
    pub line_ending_label: String,
    pub subtitle: String,
    pub read_only_banner: Option<String>,
    pub window_label: Option<String>,
}

impl TextEditorMetaView {
    #[must_use]
    pub fn from_editable(snapshot: &TextEditorSnapshot) -> Self {
        let encoding = if snapshot.has_utf8_bom {
            "UTF-8 BOM"
        } else {
            "UTF-8"
        };
        let eol = line_ending_label(snapshot.line_ending);
        Self {
            file_name: entry_name(&snapshot.relative_path).to_owned(),
            relative_path: snapshot.relative_path.clone(),
            encoding_label: encoding.to_owned(),
            line_ending_label: eol.to_owned(),
            subtitle: format!("{encoding} · {eol}"),
            read_only_banner: None,
            window_label: None,
        }
    }

    #[must_use]
    pub fn from_read_only(document: &ReadOnlyTextDocument, window: &TextWindow) -> Self {
        let encoding = if document.has_utf8_bom {
            "UTF-8 BOM"
        } else {
            "UTF-8"
        };
        let eol = line_ending_label(document.line_ending);
        let total = format_byte_size(document.size_bytes);
        let limit = format_byte_size(document.max_editable_bytes);
        let start = format_byte_size(window.byte_offset);
        let end = format_byte_size(window.next_byte_offset);
        Self {
            file_name: entry_name(&document.relative_path).to_owned(),
            relative_path: document.relative_path.clone(),
            encoding_label: encoding.to_owned(),
            line_ending_label: eol.to_owned(),
            subtitle: format!("Read-only · {total} · {encoding} · {eol}"),
            read_only_banner: Some(format!(
                "Read-only preview: {total} exceeds the {limit} editable limit."
            )),
            window_label: Some(format!("Showing {start}–{end} of {total}")),
        }
    }

    #[must_use]
    pub fn from_read_only_protected(document: &ReadOnlyTextDocument, window: &TextWindow) -> Self {
        let encoding = if document.has_utf8_bom {
            "UTF-8 BOM"
        } else {
            "UTF-8"
        };
        let eol = line_ending_label(document.line_ending);
        let total = format_byte_size(document.size_bytes);
        let start = format_byte_size(window.byte_offset);
        let end = format_byte_size(window.next_byte_offset);
        let banner = match document.protection {
            PathProtection::InternalReadOnly => {
                "Read-only — this file is in a protected ZeEx system folder and cannot be edited here."
                    .to_owned()
            }
            PathProtection::SystemReadOnly | PathProtection::None => {
                "Read-only — this file cannot be edited here. Copy it to another folder to edit."
                    .to_owned()
            }
        };
        let window_label = (window.has_more || window.byte_offset > 0)
            .then(|| format!("Showing {start}–{end} of {total}"));
        Self {
            file_name: entry_name(&document.relative_path).to_owned(),
            relative_path: document.relative_path.clone(),
            encoding_label: encoding.to_owned(),
            line_ending_label: eol.to_owned(),
            subtitle: format!("Read-only · {total} · {encoding} · {eol}"),
            read_only_banner: Some(banner),
            window_label,
        }
    }
}

#[must_use]
pub fn operation_error_message(error: &ZeexError) -> Option<String> {
    match error {
        ZeexError::ReadOnlyPath { reason, .. } => Some(format!("Read-only location — {reason}.")),
        ZeexError::AlreadyExists { .. } => {
            Some("An item with that name already exists.".to_owned())
        }
        ZeexError::PermissionDenied { .. } => {
            Some("Cannot complete this action — permission denied.".to_owned())
        }
        _ => None,
    }
}

#[must_use]
pub fn text_error_message(error: &ZeexError) -> Option<String> {
    match error {
        ZeexError::BinaryTextFile { reason, .. } => Some(format!(
            "This file contains binary data and cannot be edited as plain text ({reason})."
        )),
        ZeexError::InvalidTextEncoding { valid_up_to, .. } => Some(format!(
            "This file is not valid UTF-8 text (invalid byte at offset {valid_up_to})."
        )),
        ZeexError::UnsupportedTextExtension { .. } => {
            Some("Only .txt files can be opened in the text editor.".to_owned())
        }
        ZeexError::ResourceLimitExceeded { reason, .. } => {
            Some(format!("Cannot open this text file: {reason}."))
        }
        ZeexError::NotFound { .. } => {
            Some("This file is no longer available. Return to the folder to refresh.".to_owned())
        }
        ZeexError::ReadOnlyPath { .. } => Some(
            "Cannot save — this file is read-only. Copy it to another folder to edit.".to_owned(),
        ),
        ZeexError::PermissionDenied { .. } => {
            Some("Cannot access this file — permission denied.".to_owned())
        }
        _ => None,
    }
}

#[must_use]
pub fn image_error_message(error: &ZeexError) -> Option<String> {
    match error {
        ZeexError::ImageMemoryLimitExceeded {
            required_bytes,
            limit_bytes,
            ..
        } => Some(format!(
            "This image requires {} to process, which exceeds the {} safety limit.",
            format_byte_size(*required_bytes),
            format_byte_size(*limit_bytes),
        )),
        ZeexError::InvalidImageData { reason, .. } => Some(format!(
            "This image file is damaged or unreadable ({reason})."
        )),
        ZeexError::UnsupportedImageFormat { reason, .. } => {
            if reason.contains("rotation") {
                Some("Lossless rotation is only supported for PNG and JPEG images.".to_owned())
            } else {
                Some(
                    "Only .png, .jpeg/.jpg, .webp, .avif, .heif/.heic, .gif, and .svg images are supported."
                        .to_owned(),
                )
            }
        }
        ZeexError::NotFound { .. } => {
            Some("This image is no longer available. Return to the folder to refresh.".to_owned())
        }
        ZeexError::ReadOnlyPath { .. } => Some(
            "Cannot rotate — this image is read-only. Copy it to another folder to edit."
                .to_owned(),
        ),
        ZeexError::PermissionDenied { .. } => {
            Some("Cannot access this image — permission denied.".to_owned())
        }
        _ => None,
    }
}

const fn default_meta_frame_count() -> u32 {
    1
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImageViewerMetaView {
    pub file_name: String,
    pub relative_path: String,
    pub format_label: String,
    pub dimensions_label: String,
    pub size_label: String,
    pub subtitle: String,
    #[serde(default)]
    pub readonly: bool,
    #[serde(default)]
    pub read_only_banner: Option<String>,
    #[serde(default)]
    pub supports_lossless_rotation: bool,
    #[serde(default)]
    pub can_rotate: bool,
    #[serde(default)]
    pub is_animated: bool,
    #[serde(default)]
    pub is_vector: bool,
    #[serde(default = "default_meta_frame_count")]
    pub frame_count: u32,
}

impl ImageViewerMetaView {
    #[must_use]
    pub fn from_metadata(metadata: &ImageMetadata) -> Self {
        let format = image_format_label(metadata.format);
        let dimensions = format!("{} × {}", metadata.display_width, metadata.display_height);
        let size = format_byte_size(metadata.file_size_bytes);
        let can_rotate = metadata.supports_lossless_rotation && !metadata.readonly;
        let mut parts = Vec::new();
        if metadata.readonly {
            parts.push(String::from("Read-only"));
        }
        parts.push(format.to_owned());
        if metadata.is_vector {
            parts.push(String::from("Vector"));
        } else if metadata.is_animated {
            parts.push(format!("Animated ({} frames)", metadata.frame_count));
        }
        parts.push(dimensions.clone());
        parts.push(size.clone());
        let subtitle = parts.join(" · ");
        let read_only_banner = metadata.readonly.then(|| {
            match metadata.protection {
                PathProtection::InternalReadOnly => {
                    "Read-only — this image is in a protected ZeEx system folder and cannot be modified here."
                        .to_owned()
                }
                PathProtection::SystemReadOnly | PathProtection::None => {
                    if metadata.supports_lossless_rotation {
                        "Read-only — rotation is disabled for this file.".to_owned()
                    } else {
                        "Read-only — view and zoom only.".to_owned()
                    }
                }
            }
        });
        Self {
            file_name: entry_name(&metadata.relative_path).to_owned(),
            relative_path: metadata.relative_path.clone(),
            format_label: format.to_owned(),
            dimensions_label: dimensions,
            size_label: size,
            subtitle,
            readonly: metadata.readonly,
            read_only_banner,
            supports_lossless_rotation: metadata.supports_lossless_rotation,
            can_rotate,
            is_animated: metadata.is_animated,
            is_vector: metadata.is_vector,
            frame_count: metadata.frame_count.max(1),
        }
    }
}

#[must_use]
pub fn open_text_command(
    session_id: &SessionId,
    path: &str,
    max_editable_bytes: Option<u64>,
    window_bytes: Option<u64>,
) -> CoreCommand {
    CoreCommand::OpenTextDocument {
        session_id: session_id.clone(),
        path: path.to_owned(),
        max_editable_bytes,
        window_bytes,
    }
}

#[must_use]
pub fn get_text_document_command(session_id: &SessionId, document_id: &str) -> CoreCommand {
    CoreCommand::GetTextDocument {
        session_id: session_id.clone(),
        document_id: document_id.to_owned(),
    }
}

#[must_use]
pub fn open_image_view_command(session_id: &SessionId, path: &str) -> CoreCommand {
    CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::OpenImageView {
            path: path.to_owned(),
        },
    }
}

#[must_use]
pub fn return_to_folder_command(session_id: &SessionId) -> CoreCommand {
    CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::ReturnToFolder,
    }
}

#[must_use]
pub fn read_text_window_command(
    session_id: &SessionId,
    path: &str,
    offset_bytes: u64,
    max_bytes: Option<u64>,
) -> CoreCommand {
    CoreCommand::ReadTextWindow {
        session_id: session_id.clone(),
        path: path.to_owned(),
        offset_bytes,
        max_bytes,
    }
}

#[must_use]
pub fn update_text_command(
    session_id: &SessionId,
    document_id: &str,
    content: String,
) -> CoreCommand {
    CoreCommand::UpdateTextDocument {
        session_id: session_id.clone(),
        document_id: document_id.to_owned(),
        content,
    }
}

#[must_use]
pub fn undo_text_command(session_id: &SessionId, document_id: &str) -> CoreCommand {
    CoreCommand::UndoTextDocument {
        session_id: session_id.clone(),
        document_id: document_id.to_owned(),
    }
}

#[must_use]
pub fn redo_text_command(session_id: &SessionId, document_id: &str) -> CoreCommand {
    CoreCommand::RedoTextDocument {
        session_id: session_id.clone(),
        document_id: document_id.to_owned(),
    }
}

#[must_use]
pub fn save_text_command(
    session_id: &SessionId,
    document_id: &str,
    mode: TextDocumentSaveMode,
) -> CoreCommand {
    CoreCommand::SaveTextDocument {
        session_id: session_id.clone(),
        document_id: document_id.to_owned(),
        mode,
    }
}

#[must_use]
pub fn close_text_command(session_id: &SessionId, document_id: &str) -> CoreCommand {
    CoreCommand::CloseTextDocument {
        session_id: session_id.clone(),
        document_id: document_id.to_owned(),
    }
}

#[must_use]
pub fn search_text_document_command(
    session_id: &SessionId,
    document_id: &str,
    query: String,
    max_matches: Option<u32>,
) -> CoreCommand {
    CoreCommand::SearchText {
        session_id: session_id.clone(),
        target: TextSearchTarget::Document {
            document_id: document_id.to_owned(),
        },
        query,
        max_matches,
    }
}

#[must_use]
pub fn search_text_path_command(
    session_id: &SessionId,
    path: &str,
    query: String,
    offset_bytes: Option<u64>,
    max_bytes: Option<u64>,
    max_matches: Option<u32>,
) -> CoreCommand {
    CoreCommand::SearchText {
        session_id: session_id.clone(),
        target: TextSearchTarget::Path {
            path: path.to_owned(),
            offset_bytes,
            max_bytes,
        },
        query,
        max_matches,
    }
}

#[must_use]
pub fn inspect_image_command(session_id: &SessionId, path: &str) -> CoreCommand {
    CoreCommand::InspectImage {
        session_id: session_id.clone(),
        path: path.to_owned(),
    }
}

#[must_use]
pub fn load_image_preview_command(
    session_id: &SessionId,
    path: &str,
    request: PreviewRequest,
) -> CoreCommand {
    CoreCommand::LoadImagePreview {
        session_id: session_id.clone(),
        path: path.to_owned(),
        request,
    }
}

#[must_use]
pub fn load_image_animation_command(
    session_id: &SessionId,
    path: &str,
    request: PreviewRequest,
    reduced_motion: bool,
) -> CoreCommand {
    CoreCommand::LoadImageAnimation {
        session_id: session_id.clone(),
        path: path.to_owned(),
        request,
        reduced_motion,
    }
}

#[must_use]
pub fn rotate_image_command(
    session_id: &SessionId,
    path: &str,
    direction: RotationDirection,
) -> CoreCommand {
    CoreCommand::RotateImage {
        session_id: session_id.clone(),
        path: path.to_owned(),
        direction,
    }
}

#[cfg(test)]
mod tests {
    use zeex_core::{ExifOrientation, TextRevision};

    use super::*;

    #[test]
    fn detects_supported_text_and_image_extensions_case_insensitively() {
        assert_eq!(file_viewer_kind("notes.txt"), Some(FileViewerKind::Text));
        assert_eq!(file_viewer_kind("README.TXT"), Some(FileViewerKind::Text));
        assert_eq!(file_viewer_kind("photo.png"), Some(FileViewerKind::Image));
        assert_eq!(file_viewer_kind("IMG_01.JPEG"), Some(FileViewerKind::Image));
        assert_eq!(file_viewer_kind("pic.jpg"), Some(FileViewerKind::Image));
        assert_eq!(file_viewer_kind("clip.webp"), Some(FileViewerKind::Image));
        assert_eq!(file_viewer_kind("hero.AVIF"), Some(FileViewerKind::Image));
        assert_eq!(file_viewer_kind("shot.heic"), Some(FileViewerKind::Image));
        assert_eq!(file_viewer_kind("shot.HEIF"), Some(FileViewerKind::Image));
        assert_eq!(file_viewer_kind("anim.gif"), Some(FileViewerKind::Image));
        assert_eq!(file_viewer_kind("icon.SVG"), Some(FileViewerKind::Image));
        assert_eq!(file_viewer_kind(".txt"), None);
        assert_eq!(file_viewer_kind(".png"), None);
        assert_eq!(file_viewer_kind(".webp"), None);
        assert_eq!(file_viewer_kind("archive.zip"), None);
    }

    #[test]
    fn clamps_preview_dimensions_to_bounded_memory_range() {
        assert_eq!(
            viewer_preview_request(100, 120),
            PreviewRequest::new(MIN_VIEWER_PREVIEW_DIM, MIN_VIEWER_PREVIEW_DIM)
        );
        assert_eq!(
            viewer_preview_request(1080, 2400),
            PreviewRequest::new(1080, MAX_VIEWER_PREVIEW_DIM)
        );
        assert_eq!(
            viewer_preview_request(9248, 6936),
            PreviewRequest::new(MAX_VIEWER_PREVIEW_DIM, MAX_VIEWER_PREVIEW_DIM)
        );
    }

    #[test]
    fn formats_editable_and_read_only_text_metadata_and_errors() {
        let snapshot = TextEditorSnapshot {
            relative_path: "Notes/plan.txt".to_owned(),
            content: "hello\nworld".to_owned(),
            line_ending: LineEndingStyle::Crlf,
            has_utf8_bom: true,
            revision: TextRevision {
                size_bytes: 12,
                modified_unix_secs: None,
                modified_subsec_nanos: None,
                content_hash: "abc".to_owned(),
            },
            is_dirty: false,
            can_undo: false,
            can_redo: false,
            undo_depth: 0,
            redo_depth: 0,
        };
        let editable = TextEditorMetaView::from_editable(&snapshot);
        assert_eq!(editable.file_name, "plan.txt");
        assert_eq!(editable.subtitle, "UTF-8 BOM · CRLF");
        assert!(editable.read_only_banner.is_none());

        let doc = ReadOnlyTextDocument {
            relative_path: "Logs/big.txt".to_owned(),
            size_bytes: 3 * 1024 * 1024,
            max_editable_bytes: 2 * 1024 * 1024,
            line_ending: LineEndingStyle::Lf,
            has_utf8_bom: false,
            readonly: false,
            protection: PathProtection::None,
            modified_unix_secs: None,
            modified_subsec_nanos: None,
        };
        let win = TextWindow {
            relative_path: "Logs/big.txt".to_owned(),
            content: "sample".to_owned(),
            byte_offset: 0,
            next_byte_offset: 64 * 1024,
            bytes_consumed: 64 * 1024,
            total_bytes: 3 * 1024 * 1024,
            has_more: true,
            has_utf8_bom: false,
            line_ending: LineEndingStyle::Lf,
        };
        let readonly = TextEditorMetaView::from_read_only(&doc, &win);
        assert!(readonly.subtitle.contains("Read-only"));
        assert!(readonly.read_only_banner.is_some());
        assert_eq!(
            readonly.window_label.as_deref(),
            Some("Showing 0 B–64.0 KB of 3.0 MB")
        );

        assert!(
            text_error_message(&ZeexError::BinaryTextFile {
                path: "x.txt".to_owned(),
                reason: "NUL byte detected".to_owned(),
            })
            .is_some_and(|msg| msg.contains("binary data"))
        );
        assert!(
            text_error_message(&ZeexError::InvalidTextEncoding {
                path: "x.txt".to_owned(),
                valid_up_to: 42,
            })
            .is_some_and(|msg| msg.contains("42"))
        );
    }

    #[test]
    fn formats_image_metadata_summary() {
        let meta = ImageMetadata {
            relative_path: "DCIM/IMG_001.JPG".to_owned(),
            format: ImageFormat::Jpeg,
            stored_width: 4000,
            stored_height: 3000,
            display_width: 3000,
            display_height: 4000,
            orientation: ExifOrientation::Rotate90Cw,
            file_size_bytes: 4 * 1024 * 1024,
            revision: 7,
            readonly: false,
            protection: PathProtection::None,
            supports_lossless_rotation: true,
            is_animated: false,
            is_vector: false,
            frame_count: 1,
        };
        let view = ImageViewerMetaView::from_metadata(&meta);
        assert_eq!(view.file_name, "IMG_001.JPG");
        assert_eq!(view.dimensions_label, "3000 × 4000");
        assert_eq!(view.subtitle, "JPEG · 3000 × 4000 · 4.0 MB");
        assert!(view.can_rotate);

        let svg_meta = ImageMetadata {
            relative_path: "Icons/logo.svg".to_owned(),
            format: ImageFormat::Svg,
            stored_width: 64,
            stored_height: 64,
            display_width: 64,
            display_height: 64,
            orientation: ExifOrientation::Normal,
            file_size_bytes: 1024,
            revision: 2,
            readonly: false,
            protection: PathProtection::None,
            supports_lossless_rotation: false,
            is_animated: false,
            is_vector: true,
            frame_count: 1,
        };
        let svg_view = ImageViewerMetaView::from_metadata(&svg_meta);
        assert!(!svg_view.can_rotate);
        assert!(svg_view.is_vector);
        assert_eq!(svg_view.subtitle, "SVG · Vector · 64 × 64 · 1.0 KB");

        let gif_meta = ImageMetadata {
            relative_path: "Memes/dance.gif".to_owned(),
            format: ImageFormat::Gif,
            stored_width: 320,
            stored_height: 240,
            display_width: 320,
            display_height: 240,
            orientation: ExifOrientation::Normal,
            file_size_bytes: 2048,
            revision: 3,
            readonly: false,
            protection: PathProtection::None,
            supports_lossless_rotation: false,
            is_animated: true,
            is_vector: false,
            frame_count: 8,
        };
        let gif_view = ImageViewerMetaView::from_metadata(&gif_meta);
        assert!(!gif_view.can_rotate);
        assert!(gif_view.is_animated);
        assert_eq!(
            gif_view.subtitle,
            "GIF · Animated (8 frames) · 320 × 240 · 2.0 KB"
        );
    }

    #[test]
    fn formats_image_error_messages() {
        assert!(
            image_error_message(&ZeexError::ImageMemoryLimitExceeded {
                path: "photo-48mp.png".to_owned(),
                required_bytes: 192 * 1024 * 1024,
                limit_bytes: 64 * 1024 * 1024,
            })
            .is_some_and(|msg| msg.contains("192.0 MB") && msg.contains("64.0 MB"))
        );
        assert!(
            image_error_message(&ZeexError::InvalidImageData {
                path: "corrupt.png".to_owned(),
                reason: "invalid PNG signature".to_owned(),
            })
            .is_some_and(|msg| msg.contains("invalid PNG signature"))
        );
        assert!(
            image_error_message(&ZeexError::UnsupportedImageFormat {
                path: "sample.bmp".to_owned(),
                reason: "unsupported".to_owned(),
            })
            .is_some_and(|msg| msg.contains(".png")
                && msg.contains(".webp")
                && msg.contains(".svg"))
        );
        assert!(
            image_error_message(&ZeexError::UnsupportedImageFormat {
                path: "sample.webp".to_owned(),
                reason: "lossless rotation is only supported for PNG and JPEG images".to_owned(),
            })
            .is_some_and(|msg| msg.contains("rotation"))
        );
    }
}
