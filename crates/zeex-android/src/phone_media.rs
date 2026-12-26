use serde_json::{Value, json};
use zeex_core::{CoreEvent, ImageNavigationDirection, RotationDirection, ZeexError};
use zeex_ui::{
    ImageViewerMetaView, inspect_image_command, load_image_animation_command,
    load_image_preview_command, open_image_view_command, resolve_image_siblings_command,
    rotate_image_command, step_image_sibling_command, viewer_preview_request,
};

use crate::phone::{Phone, internal};

impl Phone {
    pub(crate) async fn image_preview(
        &self,
        path: String,
        max_width: u32,
        max_height: u32,
        reduced_motion: bool,
    ) -> Result<(Value, Vec<u8>), ZeexError> {
        let inspect = self
            .execute(inspect_image_command(&self.session, &path))
            .await?;
        let CoreEvent::ImageInspected { metadata, .. } = inspect else {
            return Err(internal("unexpected image inspection response"));
        };
        let _ = self
            .execute(open_image_view_command(&self.session, &path))
            .await?;
        let navigation = self.navigation_snapshot().await?;
        let siblings = match self
            .execute(resolve_image_siblings_command(&self.session, &path))
            .await
        {
            Ok(CoreEvent::ImageSiblingsResolved { siblings, .. }) => Some(siblings),
            _ => None,
        };
        let request = viewer_preview_request(max_width, max_height);
        let meta = ImageViewerMetaView::from_metadata(&metadata);
        if metadata.is_animated && metadata.format.supports_animation() {
            let loaded = self
                .execute(load_image_animation_command(
                    &self.session,
                    &path,
                    request,
                    reduced_motion,
                ))
                .await?;
            let CoreEvent::ImageAnimationLoaded { animation, .. } = loaded else {
                return Err(internal("unexpected image animation response"));
            };
            let total_bytes: usize = animation
                .frames
                .iter()
                .map(|frame| frame.rgba_bytes.len())
                .sum();
            let mut packed = Vec::with_capacity(total_bytes);
            let mut frame_descriptors = Vec::with_capacity(animation.frames.len());
            for frame in animation.frames {
                let byte_len = frame.rgba_bytes.len();
                packed.extend_from_slice(&frame.rgba_bytes);
                frame_descriptors.push(json!({
                    "delayMs": frame.delay_ms,
                    "byteLength": byte_len,
                }));
            }
            let header = json!({
                "meta": meta,
                "navigation": navigation,
                "siblings": siblings,
                "width": animation.width,
                "height": animation.height,
                "sourceWidth": animation.source_width,
                "sourceHeight": animation.source_height,
                "format": animation.format,
                "fileSizeBytes": metadata.file_size_bytes,
                "revision": animation.revision,
                "cacheHit": false,
                "animated": true,
                "totalFrameCount": animation.total_frame_count,
                "loopCount": animation.loop_count,
                "truncated": animation.truncated,
                "staticFallback": animation.static_fallback,
                "frames": frame_descriptors,
            });
            return Ok((header, packed));
        }

        let loaded = self
            .execute(load_image_preview_command(&self.session, &path, request))
            .await?;
        let CoreEvent::ImagePreviewLoaded {
            preview, cache_hit, ..
        } = loaded
        else {
            return Err(internal("unexpected image preview response"));
        };
        let header = json!({
            "meta": meta,
            "navigation": navigation,
            "siblings": siblings,
            "width": preview.width,
            "height": preview.height,
            "sourceWidth": preview.source_width,
            "sourceHeight": preview.source_height,
            "format": preview.format,
            "fileSizeBytes": metadata.file_size_bytes,
            "revision": preview.revision,
            "cacheHit": cache_hit,
            "animated": false,
            "staticFallback": false,
            "truncated": false,
        });
        Ok((header, preview.rgba_bytes))
    }

    pub(crate) async fn step_image(
        &self,
        path: String,
        direction: ImageNavigationDirection,
        max_width: u32,
        max_height: u32,
        reduced_motion: bool,
    ) -> Result<(Value, Vec<u8>), ZeexError> {
        let stepped = self
            .execute(step_image_sibling_command(&self.session, &path, direction))
            .await?;
        let CoreEvent::ImageSiblingStepped {
            target_path,
            siblings,
            ..
        } = stepped
        else {
            return Err(internal("unexpected image step response"));
        };
        let Some(next_path) = target_path else {
            return Ok((
                json!({
                    "boundary": true,
                    "direction": direction,
                    "siblings": siblings,
                }),
                Vec::new(),
            ));
        };
        self.image_preview(next_path, max_width, max_height, reduced_motion)
            .await
    }

    pub(crate) async fn rotate_image(
        &self,
        path: String,
        direction: RotationDirection,
        max_width: u32,
        max_height: u32,
    ) -> Result<(Value, Vec<u8>), ZeexError> {
        let rotated = self
            .execute(rotate_image_command(&self.session, &path, direction))
            .await?;
        let CoreEvent::ImageRotated { report, .. } = rotated else {
            return Err(internal("unexpected image rotation response"));
        };
        let (mut header, rgba) = self
            .image_preview(path, max_width, max_height, false)
            .await?;
        if let Some(map) = header.as_object_mut() {
            map.insert("rotationReport".into(), json!(report));
        }
        Ok((header, rgba))
    }
}
