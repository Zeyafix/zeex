use serde::{Deserialize, Serialize};

pub const MIN_SCROLLBAR_THUMB_DIP: f32 = 36.0;
pub const SCROLLBAR_HIT_WIDTH_DIP: f32 = 48.0;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScrollbarMetrics {
    pub visible: bool,
    pub thumb_top: f32,
    pub thumb_height: f32,
    pub max_scroll: f32,
}

#[must_use]
pub fn clamp_scroll_offset(offset: f32, content_height: f32, viewport_height: f32) -> f32 {
    if !offset.is_finite() || !content_height.is_finite() || !viewport_height.is_finite() {
        return 0.0;
    }
    let max_scroll = (content_height - viewport_height).max(0.0);
    offset.clamp(0.0, max_scroll)
}

#[must_use]
pub fn compute_scrollbar_metrics(
    scroll_offset: f32,
    viewport_height: f32,
    content_height: f32,
    track_height: f32,
    min_thumb_height: f32,
) -> ScrollbarMetrics {
    if !viewport_height.is_finite()
        || !content_height.is_finite()
        || !track_height.is_finite()
        || viewport_height <= 0.0
        || track_height <= 0.0
    {
        return ScrollbarMetrics {
            visible: false,
            thumb_top: 0.0,
            thumb_height: 0.0,
            max_scroll: 0.0,
        };
    }
    let max_scroll = (content_height - viewport_height).max(0.0);
    if max_scroll <= 0.5 {
        return ScrollbarMetrics {
            visible: false,
            thumb_top: 0.0,
            thumb_height: 0.0,
            max_scroll: 0.0,
        };
    }
    let ratio = (viewport_height / content_height).clamp(0.0, 1.0);
    let min_thumb = min_thumb_height.max(1.0).min(track_height);
    let thumb_height = (track_height * ratio).clamp(min_thumb, track_height);
    let travel = (track_height - thumb_height).max(0.0);
    let clamped = clamp_scroll_offset(scroll_offset, content_height, viewport_height);
    let fraction = (clamped / max_scroll).clamp(0.0, 1.0);
    ScrollbarMetrics {
        visible: true,
        thumb_top: fraction * travel,
        thumb_height,
        max_scroll,
    }
}

#[must_use]
pub fn drag_y_to_scroll_offset(
    touch_y: f32,
    track_top: f32,
    track_height: f32,
    thumb_height: f32,
    grab_offset_in_thumb: f32,
    max_scroll: f32,
) -> f32 {
    if !touch_y.is_finite()
        || !track_top.is_finite()
        || !track_height.is_finite()
        || !thumb_height.is_finite()
        || !grab_offset_in_thumb.is_finite()
        || !max_scroll.is_finite()
        || max_scroll <= 0.0
    {
        return 0.0;
    }
    let travel = (track_height - thumb_height).max(0.0);
    if travel <= 0.0 {
        return 0.0;
    }
    let desired_top = (touch_y - track_top - grab_offset_in_thumb).clamp(0.0, travel);
    ((desired_top / travel) * max_scroll).clamp(0.0, max_scroll)
}

#[must_use]
pub fn step_inertial_scroll(current: f32, target: f32, reduced_motion: bool) -> (f32, bool) {
    if !current.is_finite() || !target.is_finite() {
        return (0.0, false);
    }
    let delta = target - current;
    if reduced_motion || delta.abs() <= 0.75 {
        return (target, false);
    }
    let next = current + delta * 0.34;
    let remaining = (target - next).abs() > 0.75;
    if remaining {
        (next, true)
    } else {
        (target, false)
    }
}
