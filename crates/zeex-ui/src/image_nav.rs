use serde::{Deserialize, Serialize};
use zeex_core::{CoreCommand, ImageNavigationDirection, ImageSiblings, SessionId};

use crate::entry_name;

pub const IMAGE_EDGE_TAP_FRACTION: f32 = 0.22;
pub const IMAGE_EDGE_TAP_MAX_FRACTION: f32 = 0.33;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageEdgeZone {
    Previous,
    Center,
    Next,
}

#[must_use]
pub fn classify_image_edge_tap(
    x: f32,
    width: f32,
    left_inset: f32,
    right_inset: f32,
    min_zone_px: f32,
    zoom_pct: u32,
    is_panning: bool,
) -> ImageEdgeZone {
    if zoom_pct > 100 || is_panning || !width.is_finite() || width <= 0.0 || !x.is_finite() {
        return ImageEdgeZone::Center;
    }
    let left_safe = left_inset.max(0.0);
    let right_safe = right_inset.max(0.0);
    let usable = width - left_safe - right_safe;
    if usable <= 0.0 || x < left_safe || x > width - right_safe {
        return ImageEdgeZone::Center;
    }
    let max_zone = usable * IMAGE_EDGE_TAP_MAX_FRACTION;
    let zone_width = (usable * IMAGE_EDGE_TAP_FRACTION)
        .max(min_zone_px.max(0.0))
        .min(max_zone);
    if zone_width <= 0.0 {
        return ImageEdgeZone::Center;
    }
    if x < left_safe + zone_width {
        ImageEdgeZone::Previous
    } else if x > width - right_safe - zone_width {
        ImageEdgeZone::Next
    } else {
        ImageEdgeZone::Center
    }
}

#[must_use]
pub fn resolve_image_siblings_command(
    session_id: &SessionId,
    path: impl Into<String>,
) -> CoreCommand {
    CoreCommand::ResolveImageSiblings {
        session_id: session_id.clone(),
        path: path.into(),
    }
}

#[must_use]
pub fn step_image_sibling_command(
    session_id: &SessionId,
    current_path: impl Into<String>,
    direction: ImageNavigationDirection,
) -> CoreCommand {
    CoreCommand::StepImageSibling {
        session_id: session_id.clone(),
        current_path: current_path.into(),
        direction,
    }
}

#[must_use]
pub fn image_position_label(siblings: &ImageSiblings) -> Option<String> {
    (siblings.total > 1 && siblings.position > 0)
        .then(|| format!("{} / {}", siblings.position, siblings.total))
}

#[must_use]
pub fn previous_image_accessible_name(siblings: Option<&ImageSiblings>) -> String {
    match siblings.and_then(|s| s.previous_path.as_deref()) {
        Some(path) => format!("Previous image: {}", entry_name(path)),
        None => String::from("Previous image (at first image)"),
    }
}

#[must_use]
pub fn next_image_accessible_name(siblings: Option<&ImageSiblings>) -> String {
    match siblings.and_then(|s| s.next_path.as_deref()) {
        Some(path) => format!("Next image: {}", entry_name(path)),
        None => String::from("Next image (at last image)"),
    }
}

#[must_use]
pub fn image_boundary_notice(
    direction: ImageNavigationDirection,
    siblings: &ImageSiblings,
) -> String {
    match direction {
        ImageNavigationDirection::Previous => {
            if siblings.total > 1 && siblings.position > 0 {
                format!("First image ({} of {})", siblings.position, siblings.total)
            } else {
                String::from("First image in folder")
            }
        }
        ImageNavigationDirection::Next => {
            if siblings.total > 1 && siblings.position > 0 {
                format!("Last image ({} of {})", siblings.position, siblings.total)
            } else {
                String::from("Last image in folder")
            }
        }
    }
}
