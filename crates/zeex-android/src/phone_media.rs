use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::task::AbortHandle;
use zeex_core::{
    CoreEvent, ImageEngine, ImageNavigationDirection, ImageSiblings, PreviewRequest,
    RotationDirection, StorageRoot, VolumeId, ZeexError, image::resolve_image_siblings,
};
use zeex_ui::{ImageViewerMetaView, rotate_image_command, viewer_preview_request};

use crate::phone::{Phone, internal};

pub(crate) struct ImagePrefetchController {
    generation: Arc<AtomicU64>,
    task: Mutex<Option<AbortHandle>>,
}

impl ImagePrefetchController {
    pub(crate) fn new() -> Self {
        Self {
            generation: Arc::new(AtomicU64::new(0)),
            task: Mutex::new(None),
        }
    }

    pub(crate) fn cancel(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut slot) = self.task.lock()
            && let Some(handle) = slot.take()
        {
            handle.abort();
        }
    }

    pub(crate) fn schedule(
        &self,
        volume_id: VolumeId,
        root: StorageRoot,
        engine: Arc<ImageEngine>,
        paths: Vec<String>,
        request: PreviewRequest,
    ) {
        self.cancel();
        if paths.is_empty() {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let target_gen = self.generation.load(Ordering::Acquire);
        let gen_ref = Arc::clone(&self.generation);
        let handle = rt.spawn(async move {
            for path in paths {
                if gen_ref.load(Ordering::Acquire) != target_gen {
                    break;
                }
                let vol = volume_id.clone();
                let storage = root.clone();
                let eng = Arc::clone(&engine);
                let cancel_gen = Arc::clone(&gen_ref);
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = eng.prefetch_preview_for_volume(&vol, &storage, &path, request, || {
                        cancel_gen.load(Ordering::Acquire) != target_gen
                    });
                })
                .await;
            }
        });
        if let Ok(mut slot) = self.task.lock() {
            *slot = Some(handle.abort_handle());
        }
    }
}

fn prefetch_order(siblings: &ImageSiblings, preferred: ImageNavigationDirection) -> Vec<String> {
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

struct ImageLoadContext {
    volume_id: VolumeId,
    root: StorageRoot,
    engine: Arc<ImageEngine>,
    navigation: Option<zeex_ui::Navigation>,
}

impl Phone {
    pub(crate) fn start_background_orphan_sweeper(&mut self, handle: &tokio::runtime::Handle) {
        if self.orphan_sweep_task.is_some() {
            return;
        }
        let abort = self
            .server
            .spawn_thumbnail_orphan_sweeper(handle, Arc::clone(&self.orphan_sweep_notify));
        self.orphan_sweep_task = Some(abort);
    }

    pub(crate) fn trigger_orphan_sweep(&self) {
        self.orphan_sweep_notify.notify_one();
    }

    pub(crate) fn stop_background_orphan_sweeper(&mut self) {
        if let Some(handle) = self.orphan_sweep_task.take() {
            handle.abort();
        }
    }

    pub(crate) fn cancel_image_prefetch(&self) {
        self.image_prefetch.cancel();
    }

    pub(crate) async fn image_preview(
        &self,
        path: String,
        max_width: u32,
        max_height: u32,
        reduced_motion: bool,
    ) -> Result<(Value, Vec<u8>), ZeexError> {
        self.image_prefetch.cancel();
        let (ctx, needs_persist) = self
            .server
            .with_runtime_mut(|core| {
                let needs_persist = core.open_image_view_deferred_persist(&self.session, &path)?;
                let volume_id = core
                    .sessions()
                    .active_volume_id(&self.session)
                    .unwrap_or_else(|_| core.volumes().primary_id().clone());
                let root = core.sessions().root_for_volume(&volume_id)?.clone();
                let engine = core.image_engine_arc();
                let snapshot = core.sessions().session_snapshot(&self.session)?;
                let navigation = zeex_ui::Navigation::from_session(&snapshot)
                    .ok_or_else(|| internal("missing active tab"))?;
                Ok::<_, ZeexError>((
                    ImageLoadContext {
                        volume_id,
                        root,
                        engine,
                        navigation: Some(navigation),
                    },
                    needs_persist,
                ))
            })
            .await?;
        if needs_persist {
            self.server.schedule_deferred_persist();
        }
        let sib_root = ctx.root.clone();
        let sib_path = path.clone();
        let siblings =
            tokio::task::spawn_blocking(move || resolve_image_siblings(&sib_root, &sib_path))
                .await
                .ok()
                .and_then(Result::ok);
        self.load_image_with_context(
            ctx,
            path,
            siblings,
            ImageNavigationDirection::Next,
            max_width,
            max_height,
            reduced_motion,
        )
        .await
    }

    pub(crate) async fn step_image(
        &self,
        path: String,
        direction: ImageNavigationDirection,
        steps: u32,
        max_width: u32,
        max_height: u32,
        reduced_motion: bool,
    ) -> Result<(Value, Vec<u8>), ZeexError> {
        self.image_prefetch.cancel();
        let (target_path, siblings, ctx, needs_persist) = self
            .server
            .with_runtime_mut(|core| {
                let (target_path, siblings, needs_persist) = core
                    .step_image_sibling_deferred_persist(&self.session, &path, direction, steps)?;
                let volume_id = core
                    .sessions()
                    .active_volume_id(&self.session)
                    .unwrap_or_else(|_| core.volumes().primary_id().clone());
                let root = core.sessions().root_for_volume(&volume_id)?.clone();
                let engine = core.image_engine_arc();
                Ok::<_, ZeexError>((
                    target_path,
                    siblings,
                    ImageLoadContext {
                        volume_id,
                        root,
                        engine,
                        navigation: None,
                    },
                    needs_persist,
                ))
            })
            .await?;
        if needs_persist {
            self.server.schedule_deferred_persist();
        }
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
        self.load_image_with_context(
            ctx,
            next_path,
            Some(siblings),
            direction,
            max_width,
            max_height,
            reduced_motion,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn load_image_with_context(
        &self,
        ctx: ImageLoadContext,
        path: String,
        siblings: Option<ImageSiblings>,
        prefetch_direction: ImageNavigationDirection,
        max_width: u32,
        max_height: u32,
        reduced_motion: bool,
    ) -> Result<(Value, Vec<u8>), ZeexError> {
        let request = viewer_preview_request(max_width, max_height);
        let decode_vol = ctx.volume_id.clone();
        let decode_root = ctx.root.clone();
        let decode_engine = Arc::clone(&ctx.engine);
        let decode_path = path.clone();

        let (metadata, static_result) = tokio::task::spawn_blocking(move || {
            decode_engine.inspect_and_decode_static_preview_for_volume(
                &decode_vol,
                &decode_root,
                &decode_path,
                request,
            )
        })
        .await
        .map_err(|_| internal("image preview worker stopped"))??;

        let meta = ImageViewerMetaView::from_metadata(&metadata);
        if let Some((preview, cache_hit)) = static_result {
            if let Some(ref sibs) = siblings {
                let targets = prefetch_order(sibs, prefetch_direction);
                self.image_prefetch
                    .schedule(ctx.volume_id, ctx.root, ctx.engine, targets, request);
            }
            let mut header = json!({
                "meta": meta,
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
            if let (Some(navigation), Some(map)) = (ctx.navigation, header.as_object_mut()) {
                map.insert("navigation".into(), json!(navigation));
            }
            return Ok((header, preview.rgba_bytes));
        }

        let anim_vol = ctx.volume_id.clone();
        let anim_root = ctx.root.clone();
        let anim_engine = Arc::clone(&ctx.engine);
        let animation = tokio::task::spawn_blocking(move || {
            anim_engine.decode_animation_for_volume(
                &anim_vol,
                &anim_root,
                &path,
                request,
                reduced_motion,
            )
        })
        .await
        .map_err(|_| internal("image animation worker stopped"))??;

        if let Some(ref sibs) = siblings {
            let targets = prefetch_order(sibs, prefetch_direction);
            self.image_prefetch
                .schedule(ctx.volume_id, ctx.root, ctx.engine, targets, request);
        }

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
        let mut header = json!({
            "meta": meta,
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
        if let (Some(navigation), Some(map)) = (ctx.navigation, header.as_object_mut()) {
            map.insert("navigation".into(), json!(navigation));
        }
        Ok((header, packed))
    }

    pub(crate) async fn rotate_image(
        &self,
        path: String,
        direction: RotationDirection,
        max_width: u32,
        max_height: u32,
    ) -> Result<(Value, Vec<u8>), ZeexError> {
        self.image_prefetch.cancel();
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
