use std::time::Instant;

use zeex_core::{ImageNavigationDirection, ImageSiblings};
use zeex_ui::{
    ImageEdgeFeedbackFrame, ImageEdgeFeedbackKind, evaluate_image_edge_feedback,
    resolve_image_edge_feedback_kind,
};

#[derive(Clone, Copy)]
struct ActiveEdgeFeedback {
    direction: ImageNavigationDirection,
    kind: ImageEdgeFeedbackKind,
    started_at: Instant,
    tap_y_px: Option<i32>,
}

#[derive(Default)]
pub(super) struct ImageEdgeFeedbackTrack {
    active: Option<ActiveEdgeFeedback>,
}

impl ImageEdgeFeedbackTrack {
    #[cfg(test)]
    pub(super) const fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub(super) const fn clear(&mut self) {
        self.active = None;
    }

    pub(super) fn classify(
        siblings: Option<&ImageSiblings>,
        direction: ImageNavigationDirection,
        pending_delta: i32,
    ) -> ImageEdgeFeedbackKind {
        resolve_image_edge_feedback_kind(siblings, direction, pending_delta)
    }

    pub(super) fn trigger(
        &mut self,
        direction: ImageNavigationDirection,
        kind: ImageEdgeFeedbackKind,
        tap_y_px: Option<i32>,
        now: Instant,
    ) {
        let preserved_y = tap_y_px.or_else(|| {
            self.active
                .filter(|item| item.direction == direction)
                .and_then(|item| item.tap_y_px)
        });
        self.active = Some(ActiveEdgeFeedback {
            direction,
            kind,
            started_at: now,
            tap_y_px: preserved_y,
        });
    }

    pub(super) fn evaluate(
        &self,
        now: Instant,
        reduced_motion: bool,
    ) -> Option<(ImageEdgeFeedbackFrame, Option<i32>)> {
        let active = self.active?;
        let elapsed_ms =
            u32::try_from(now.saturating_duration_since(active.started_at).as_millis())
                .unwrap_or(u32::MAX);
        evaluate_image_edge_feedback(active.direction, active.kind, elapsed_ms, reduced_motion)
            .map(|frame| (frame, active.tap_y_px))
    }

    pub(super) fn tick(&mut self, now: Instant, reduced_motion: bool) -> bool {
        if self.active.is_none() {
            return false;
        }
        if self.evaluate(now, reduced_motion).is_none() {
            self.active = None;
        }
        true
    }
}
