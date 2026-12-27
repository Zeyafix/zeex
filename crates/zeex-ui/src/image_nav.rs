use serde::{Deserialize, Serialize};
use zeex_core::{CoreCommand, ImageNavigationDirection, ImageSiblings, SessionId};

use crate::{ColorRole, entry_name};

pub const IMAGE_EDGE_TAP_FRACTION: f32 = 0.22;
pub const IMAGE_EDGE_TAP_MAX_FRACTION: f32 = 0.33;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageEdgeFeedbackKind {
    Step,
    Boundary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageEdgeFeedbackStyle {
    pub duration_ms: u16,
    pub reduced_motion_duration_ms: u16,
    pub peak_ms: u16,
    pub step_wash_alpha_permille: u16,
    pub boundary_wash_alpha_permille: u16,
    pub badge_surface_alpha_permille: u16,
    pub badge_border_alpha_permille: u16,
    pub badge_size_dp: u8,
    pub icon_size_dp: u8,
    pub icon_nudge_dp: u8,
    pub step_role: ColorRole,
    pub boundary_role: ColorRole,
    pub backing_role: ColorRole,
}

pub const IMAGE_EDGE_FEEDBACK_STYLE: ImageEdgeFeedbackStyle = ImageEdgeFeedbackStyle {
    duration_ms: 240,
    reduced_motion_duration_ms: 170,
    peak_ms: 40,
    step_wash_alpha_permille: 220,
    boundary_wash_alpha_permille: 150,
    badge_surface_alpha_permille: 880,
    badge_border_alpha_permille: 760,
    badge_size_dp: 44,
    icon_size_dp: 22,
    icon_nudge_dp: 6,
    step_role: ColorRole::Action,
    boundary_role: ColorRole::Muted,
    backing_role: ColorRole::Surface,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageEdgeFeedbackFrame {
    pub direction: ImageNavigationDirection,
    pub kind: ImageEdgeFeedbackKind,
    pub wash_alpha_permille: u16,
    pub badge_alpha_permille: u16,
    pub icon_offset_dp_tenths: i16,
    pub edge_role: ColorRole,
    pub backing_role: ColorRole,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageEdgeFeedbackGeometry {
    pub band_left: f32,
    pub band_right: f32,
    pub badge_center_x: f32,
    pub badge_center_y: f32,
    pub badge_radius: f32,
}

#[must_use]
pub fn resolve_image_edge_feedback_kind(
    siblings: Option<&ImageSiblings>,
    direction: ImageNavigationDirection,
    pending_delta: i32,
) -> ImageEdgeFeedbackKind {
    if pending_delta != 0 {
        return ImageEdgeFeedbackKind::Step;
    }
    let Some(siblings) = siblings else {
        return ImageEdgeFeedbackKind::Step;
    };
    let has_neighbor = match direction {
        ImageNavigationDirection::Previous => siblings.previous_path.is_some(),
        ImageNavigationDirection::Next => siblings.next_path.is_some(),
    };
    if has_neighbor {
        ImageEdgeFeedbackKind::Step
    } else {
        ImageEdgeFeedbackKind::Boundary
    }
}

#[must_use]
pub fn evaluate_image_edge_feedback(
    direction: ImageNavigationDirection,
    kind: ImageEdgeFeedbackKind,
    elapsed_ms: u32,
    reduced_motion: bool,
) -> Option<ImageEdgeFeedbackFrame> {
    let style = IMAGE_EDGE_FEEDBACK_STYLE;
    let duration = u32::from(if reduced_motion {
        style.reduced_motion_duration_ms
    } else {
        style.duration_ms
    });
    if duration == 0 || elapsed_ms >= duration {
        return None;
    }
    let (max_wash, edge_role) = match kind {
        ImageEdgeFeedbackKind::Step => (style.step_wash_alpha_permille, style.step_role),
        ImageEdgeFeedbackKind::Boundary => {
            (style.boundary_wash_alpha_permille, style.boundary_role)
        }
    };
    if reduced_motion {
        return Some(ImageEdgeFeedbackFrame {
            direction,
            kind,
            wash_alpha_permille: max_wash,
            badge_alpha_permille: 1000,
            icon_offset_dp_tenths: 0,
            edge_role,
            backing_role: style.backing_role,
        });
    }
    let peak = u32::from(style.peak_ms)
        .min(duration.saturating_sub(1))
        .max(1);
    let intensity_permille = if elapsed_ms < peak {
        400_u32.saturating_add(elapsed_ms.saturating_mul(600) / peak)
    } else {
        let fade_span = duration.saturating_sub(peak).max(1);
        let remaining = duration.saturating_sub(elapsed_ms);
        let linear = remaining.saturating_mul(1000) / fade_span;
        linear.saturating_mul(linear) / 1000
    };
    let intensity = u16::try_from(intensity_permille.min(1000)).unwrap_or(1000);
    let wash_alpha = u16::try_from(
        u32::from(max_wash)
            .saturating_mul(u32::from(intensity))
            .saturating_add(500)
            / 1000,
    )
    .unwrap_or(max_wash);
    let sign = match direction {
        ImageNavigationDirection::Previous => -1_i16,
        ImageNavigationDirection::Next => 1_i16,
    };
    let max_nudge_tenths = u32::from(style.icon_nudge_dp).saturating_mul(10);
    let magnitude = match kind {
        ImageEdgeFeedbackKind::Step => elapsed_ms.saturating_mul(max_nudge_tenths) / duration,
        ImageEdgeFeedbackKind::Boundary => {
            let half = max_nudge_tenths / 2;
            if elapsed_ms < peak {
                elapsed_ms.saturating_mul(half) / peak
            } else {
                let fade_span = duration.saturating_sub(peak).max(1);
                let remaining = duration.saturating_sub(elapsed_ms);
                remaining.saturating_mul(half) / fade_span
            }
        }
    };
    let offset_tenths = i16::try_from(magnitude.min(1000)).unwrap_or(0) * sign;
    Some(ImageEdgeFeedbackFrame {
        direction,
        kind,
        wash_alpha_permille: wash_alpha,
        badge_alpha_permille: intensity,
        icon_offset_dp_tenths: offset_tenths,
        edge_role,
        backing_role: style.backing_role,
    })
}

#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn compute_image_edge_feedback_geometry(
    width: f32,
    height: f32,
    left_inset: f32,
    right_inset: f32,
    min_zone: f32,
    tap_y: Option<f32>,
    badge_size: f32,
    direction: ImageNavigationDirection,
) -> Option<ImageEdgeFeedbackGeometry> {
    if !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
        || !badge_size.is_finite()
        || badge_size <= 0.0
    {
        return None;
    }
    let left_safe = left_inset.max(0.0);
    let right_safe = right_inset.max(0.0);
    let usable = width - left_safe - right_safe;
    if usable <= 0.0 {
        return None;
    }
    let max_zone = usable * IMAGE_EDGE_TAP_MAX_FRACTION;
    let zone_width = (usable * IMAGE_EDGE_TAP_FRACTION)
        .max(min_zone.max(0.0))
        .min(max_zone);
    if zone_width <= 0.0 {
        return None;
    }
    let (band_left, band_right) = match direction {
        ImageNavigationDirection::Previous => (left_safe, left_safe + zone_width),
        ImageNavigationDirection::Next => (width - right_safe - zone_width, width - right_safe),
    };
    let badge_radius = (badge_size * 0.5).min(zone_width * 0.45).min(height * 0.45);
    let band_span = (band_right - band_left).max(1.0);
    let badge_center_x = match direction {
        ImageNavigationDirection::Previous => (band_left + band_span * 0.42)
            .clamp(band_left + badge_radius, band_right - badge_radius),
        ImageNavigationDirection::Next => (band_right - band_span * 0.42)
            .clamp(band_left + badge_radius, band_right - badge_radius),
    };
    let edge_pad = badge_radius + (badge_size * 0.35);
    let preferred_y = tap_y
        .filter(|value| value.is_finite())
        .unwrap_or(height * 0.5);
    let badge_center_y = if height > edge_pad * 2.0 {
        preferred_y.clamp(edge_pad, height - edge_pad)
    } else {
        height * 0.5
    };
    Some(ImageEdgeFeedbackGeometry {
        band_left,
        band_right,
        badge_center_x,
        badge_center_y,
        badge_radius,
    })
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_feedback_distinguishes_step_boundary_reduced_motion_and_clears_automatically()
    -> Result<(), &'static str> {
        let step_start = evaluate_image_edge_feedback(
            ImageNavigationDirection::Next,
            ImageEdgeFeedbackKind::Step,
            0,
            false,
        )
        .ok_or("step start")?;
        assert_eq!(step_start.edge_role, ColorRole::Action);
        assert_eq!(step_start.backing_role, ColorRole::Surface);
        assert!(step_start.wash_alpha_permille > 0);
        assert!(step_start.badge_alpha_permille >= 400);

        let step_peak = evaluate_image_edge_feedback(
            ImageNavigationDirection::Next,
            ImageEdgeFeedbackKind::Step,
            u32::from(IMAGE_EDGE_FEEDBACK_STYLE.peak_ms),
            false,
        )
        .ok_or("step peak")?;
        assert_eq!(
            step_peak.wash_alpha_permille,
            IMAGE_EDGE_FEEDBACK_STYLE.step_wash_alpha_permille
        );
        assert_eq!(step_peak.badge_alpha_permille, 1000);
        assert!(step_peak.icon_offset_dp_tenths > 0);

        let step_prev = evaluate_image_edge_feedback(
            ImageNavigationDirection::Previous,
            ImageEdgeFeedbackKind::Step,
            120,
            false,
        )
        .ok_or("step previous")?;
        assert!(step_prev.icon_offset_dp_tenths < 0);
        assert!(step_prev.badge_alpha_permille < step_peak.badge_alpha_permille);

        assert!(
            evaluate_image_edge_feedback(
                ImageNavigationDirection::Next,
                ImageEdgeFeedbackKind::Step,
                u32::from(IMAGE_EDGE_FEEDBACK_STYLE.duration_ms),
                false,
            )
            .is_none()
        );

        let boundary = evaluate_image_edge_feedback(
            ImageNavigationDirection::Previous,
            ImageEdgeFeedbackKind::Boundary,
            u32::from(IMAGE_EDGE_FEEDBACK_STYLE.peak_ms),
            false,
        )
        .ok_or("boundary peak")?;
        assert_eq!(boundary.edge_role, ColorRole::Muted);
        assert_eq!(
            boundary.wash_alpha_permille,
            IMAGE_EDGE_FEEDBACK_STYLE.boundary_wash_alpha_permille
        );
        assert!(boundary.icon_offset_dp_tenths < 0);
        assert!(
            boundary.icon_offset_dp_tenths.abs()
                < i16::from(IMAGE_EDGE_FEEDBACK_STYLE.icon_nudge_dp) * 10
        );

        let reduced_early = evaluate_image_edge_feedback(
            ImageNavigationDirection::Next,
            ImageEdgeFeedbackKind::Step,
            10,
            true,
        )
        .ok_or("reduced motion early")?;
        let reduced_late = evaluate_image_edge_feedback(
            ImageNavigationDirection::Next,
            ImageEdgeFeedbackKind::Step,
            u32::from(IMAGE_EDGE_FEEDBACK_STYLE.reduced_motion_duration_ms) - 1,
            true,
        )
        .ok_or("reduced motion late")?;
        assert_eq!(reduced_early, reduced_late);
        assert_eq!(reduced_early.icon_offset_dp_tenths, 0);
        assert_eq!(reduced_early.badge_alpha_permille, 1000);
        assert!(
            evaluate_image_edge_feedback(
                ImageNavigationDirection::Next,
                ImageEdgeFeedbackKind::Step,
                u32::from(IMAGE_EDGE_FEEDBACK_STYLE.reduced_motion_duration_ms),
                true,
            )
            .is_none()
        );
        Ok(())
    }

    #[test]
    fn edge_feedback_geometry_respects_insets_bounds_and_boundary_classification()
    -> Result<(), &'static str> {
        let left = compute_image_edge_feedback_geometry(
            1080.0,
            2000.0,
            48.0,
            48.0,
            48.0,
            Some(10.0),
            132.0,
            ImageNavigationDirection::Previous,
        )
        .ok_or("left geometry")?;
        assert!(left.band_left >= 48.0);
        assert!(left.band_right > left.band_left);
        assert!(left.badge_center_x >= left.band_left + left.badge_radius);
        assert!(left.badge_center_y >= left.badge_radius);

        let right = compute_image_edge_feedback_geometry(
            1080.0,
            2000.0,
            48.0,
            48.0,
            48.0,
            Some(1990.0),
            132.0,
            ImageNavigationDirection::Next,
        )
        .ok_or("right geometry")?;
        assert!(right.band_right <= 1080.0 - 48.0);
        assert!(right.badge_center_x <= right.band_right - right.badge_radius);
        assert!(right.badge_center_y <= 2000.0 - right.badge_radius);

        let first_siblings = ImageSiblings {
            current_path: "a.png".into(),
            parent_directory: String::new(),
            previous_path: None,
            next_path: Some("b.png".into()),
            position: 1,
            total: 2,
        };
        assert_eq!(
            resolve_image_edge_feedback_kind(
                Some(&first_siblings),
                ImageNavigationDirection::Previous,
                0
            ),
            ImageEdgeFeedbackKind::Boundary
        );
        assert_eq!(
            resolve_image_edge_feedback_kind(
                Some(&first_siblings),
                ImageNavigationDirection::Next,
                0
            ),
            ImageEdgeFeedbackKind::Step
        );
        assert_eq!(
            resolve_image_edge_feedback_kind(
                Some(&first_siblings),
                ImageNavigationDirection::Previous,
                1
            ),
            ImageEdgeFeedbackKind::Step
        );
        Ok(())
    }
}
