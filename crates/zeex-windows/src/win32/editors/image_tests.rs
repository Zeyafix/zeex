use std::cell::RefCell;
use std::collections::BTreeMap;

use super::*;

fn fake_hwnd(id: usize) -> HWND {
    HWND(std::ptr::without_provenance_mut(id))
}

fn fake_image_state(readonly: bool, can_rotate: bool) -> ImageViewerState {
    ImageViewerState {
        mode: Some(ImageMode::Loaded {
            path: "photo.png".to_owned(),
            meta_subtitle: "6 × 4".to_owned(),
            readonly,
            can_rotate,
            width: 6,
            height: 4,
            frames: vec![ImageAnimationFrame {
                rgba_bytes: Vec::new(),
                delay_ms: 100,
            }],
            frame_index: 0,
            loop_count: None,
            completed_loops: 0,
            next_frame_at: None,
            cached_bgra: RefCell::new(None),
        }),
        siblings: None,
        request_id: 1,
        optimistic_path: Some("photo.png".to_owned()),
        step_anchor: None,
        pending_step_delta: 0,
        zoom: MIN_ZOOM_PCT,
        pan: (12.0, -8.0),
        press_origin: None,
        drag_moved: false,
        drag_last: None,
        edge_feedback: ImageEdgeFeedbackTrack::default(),
        focused: false,
        back: fake_hwnd(1),
        title: fake_hwnd(2),
        prev: fake_hwnd(12),
        next: fake_hwnd(13),
        rotate_left: fake_hwnd(3),
        rotate_right: fake_hwnd(4),
        zoom_out: fake_hwnd(5),
        zoom_reset: fake_hwnd(6),
        zoom_in: fake_hwnd(7),
        view: fake_hwnd(8),
        status: fake_hwnd(9),
        error_label: fake_hwnd(10),
        error_back: fake_hwnd(11),
    }
}

fn collect_visibility(state: &ImageViewerState, settings_open: bool) -> BTreeMap<isize, bool> {
    let rect = RECT {
        left: 0,
        top: 0,
        right: 824,
        bottom: 611,
    };
    let out = RefCell::new(BTreeMap::new());
    state.place(
        rect,
        [20, 784, 36, 124],
        settings_open,
        0,
        &|hwnd, _, _, _, _, vis| {
            out.borrow_mut().insert(hwnd.0 as isize, vis);
        },
    );
    out.into_inner()
}

#[test]
fn readonly_or_non_rotatable_image_hides_rotation_actions_while_preserving_zoom_and_status() {
    let readonly_state = fake_image_state(true, false);
    let vis = collect_visibility(&readonly_state, false);
    assert_eq!(
        vis.get(&(readonly_state.rotate_left.0 as isize)),
        Some(&false)
    );
    assert_eq!(
        vis.get(&(readonly_state.rotate_right.0 as isize)),
        Some(&false)
    );
    assert_eq!(vis.get(&(readonly_state.prev.0 as isize)), Some(&true));
    assert_eq!(vis.get(&(readonly_state.next.0 as isize)), Some(&true));
    assert_eq!(vis.get(&(readonly_state.zoom_out.0 as isize)), Some(&true));
    assert_eq!(
        vis.get(&(readonly_state.zoom_reset.0 as isize)),
        Some(&true)
    );
    assert_eq!(vis.get(&(readonly_state.zoom_in.0 as isize)), Some(&true));
    assert_eq!(vis.get(&(readonly_state.view.0 as isize)), Some(&true));
    assert_eq!(vis.get(&(readonly_state.status.0 as isize)), Some(&true));

    let webp_state = fake_image_state(false, false);
    let webp_vis = collect_visibility(&webp_state, false);
    assert_eq!(
        webp_vis.get(&(webp_state.rotate_left.0 as isize)),
        Some(&false)
    );
    assert_eq!(
        webp_vis.get(&(webp_state.rotate_right.0 as isize)),
        Some(&false)
    );

    let editable_state = fake_image_state(false, true);
    let edit_vis = collect_visibility(&editable_state, false);
    assert_eq!(
        edit_vis.get(&(editable_state.rotate_left.0 as isize)),
        Some(&true)
    );
    assert_eq!(
        edit_vis.get(&(editable_state.rotate_right.0 as isize)),
        Some(&true)
    );
}

#[test]
fn image_zoom_clamps_bounds_and_resets_pan_at_minimum_zoom() {
    let mut state = fake_image_state(false, true);
    state.apply_zoom_step(true);
    assert_eq!(state.zoom, 150);
    assert_eq!(state.pan, (12.0, -8.0));

    for _ in 0..10 {
        state.apply_zoom_step(true);
    }
    assert_eq!(state.zoom, MAX_ZOOM_PCT);

    for _ in 0..10 {
        state.apply_zoom_step(false);
    }
    assert_eq!(state.zoom, MIN_ZOOM_PCT);
    assert_eq!(state.pan, (0.0, 0.0));
}

#[test]
fn image_animation_ticks_frames_respecting_loop_count_and_reduced_motion() {
    let mut state = fake_image_state(false, false);
    let start = Instant::now();
    state.mode = Some(ImageMode::Loaded {
        path: "anim.gif".to_owned(),
        meta_subtitle: "GIF · Animated (2 frames)".to_owned(),
        readonly: false,
        can_rotate: false,
        width: 4,
        height: 4,
        frames: vec![
            ImageAnimationFrame {
                rgba_bytes: vec![255; 64],
                delay_ms: 50,
            },
            ImageAnimationFrame {
                rgba_bytes: vec![0; 64],
                delay_ms: 50,
            },
        ],
        frame_index: 0,
        loop_count: Some(1),
        completed_loops: 0,
        next_frame_at: Some(start + Duration::from_millis(50)),
        cached_bgra: RefCell::new(None),
    });

    assert!(!state.tick_animation(start + Duration::from_millis(20), false));
    assert!(state.tick_animation(start + Duration::from_millis(60), false));
    assert!(matches!(
        state.mode,
        Some(ImageMode::Loaded { frame_index: 1, .. })
    ));
    assert!(!state.tick_animation(start + Duration::from_millis(120), false));
    assert!(matches!(
        state.mode,
        Some(ImageMode::Loaded {
            next_frame_at: None,
            ..
        })
    ));
    assert!(!state.tick_animation(start + Duration::from_millis(200), true));
}

#[test]
fn rapid_step_advances_request_id_and_suppresses_edge_tap_while_zoomed_or_dragging() {
    let mut state = fake_image_state(false, true);
    state.siblings = Some(ImageSiblings {
        current_path: "a.png".to_owned(),
        parent_directory: String::new(),
        previous_path: None,
        next_path: Some("b.png".to_owned()),
        position: 1,
        total: 3,
    });
    state.optimistic_path = Some("a.png".to_owned());

    state.zoom = 150;
    state.begin_drag(780, 300);
    assert_eq!(state.finish_press(780, 800, 96), None);

    state.zoom = MIN_ZOOM_PCT;
    state.begin_drag(780, 300);
    state.drag_to(750, 300, 96, fake_hwnd(8));
    assert_eq!(state.finish_press(750, 800, 96), None);

    state.begin_drag(780, 300);
    assert_eq!(
        state.finish_press(780, 800, 96),
        Some(ImageNavigationDirection::Next)
    );
    state.begin_drag(20, 300);
    assert_eq!(
        state.finish_press(20, 800, 96),
        Some(ImageNavigationDirection::Previous)
    );
    state.begin_drag(400, 300);
    assert_eq!(state.finish_press(400, 800, 96), None);

    let first = state.begin_step(ImageNavigationDirection::Next);
    let second = state.begin_step(ImageNavigationDirection::Next);
    assert_eq!(first, Some((2, "a.png".to_owned())));
    assert_eq!(second, Some((3, "b.png".to_owned())));
    assert_eq!(state.active_request_id(), 3);
}

#[test]
fn coalesced_rapid_step_tracks_signed_steps_and_cancels_round_trip() {
    let mut state = fake_image_state(false, true);
    state.mode = Some(ImageMode::Loaded {
        path: "a.png".to_owned(),
        meta_subtitle: "6 × 4".to_owned(),
        readonly: false,
        can_rotate: true,
        width: 6,
        height: 4,
        frames: vec![ImageAnimationFrame {
            rgba_bytes: Vec::new(),
            delay_ms: 100,
        }],
        frame_index: 0,
        loop_count: None,
        completed_loops: 0,
        next_frame_at: None,
        cached_bgra: RefCell::new(None),
    });
    state.optimistic_path = Some("a.png".to_owned());

    assert_eq!(
        state.begin_coalesced_step(ImageNavigationDirection::Next),
        Some((2, "a.png".to_owned(), ImageNavigationDirection::Next, 1))
    );
    assert_eq!(
        state.begin_coalesced_step(ImageNavigationDirection::Next),
        Some((3, "a.png".to_owned(), ImageNavigationDirection::Next, 2))
    );
    assert_eq!(
        state.begin_coalesced_step(ImageNavigationDirection::Next),
        Some((4, "a.png".to_owned(), ImageNavigationDirection::Next, 3))
    );
    assert_eq!(
        state.begin_coalesced_step(ImageNavigationDirection::Previous),
        Some((5, "a.png".to_owned(), ImageNavigationDirection::Next, 2))
    );
    assert_eq!(
        state.begin_coalesced_step(ImageNavigationDirection::Previous),
        Some((6, "a.png".to_owned(), ImageNavigationDirection::Next, 1))
    );
    assert_eq!(
        state.begin_coalesced_step(ImageNavigationDirection::Previous),
        None
    );
    assert_eq!(state.active_request_id(), 7);
}

#[test]
fn edge_tap_feedback_tracks_step_boundary_reduced_motion_and_clears_on_zoom_or_expiry() {
    let mut state = fake_image_state(false, true);
    state.siblings = Some(ImageSiblings {
        current_path: "a.png".to_owned(),
        parent_directory: String::new(),
        previous_path: None,
        next_path: Some("b.png".to_owned()),
        position: 1,
        total: 2,
    });
    assert_eq!(
        ImageEdgeFeedbackTrack::classify(
            state.siblings.as_ref(),
            ImageNavigationDirection::Previous,
            0
        ),
        ImageEdgeFeedbackKind::Boundary
    );
    assert_eq!(
        ImageEdgeFeedbackTrack::classify(
            state.siblings.as_ref(),
            ImageNavigationDirection::Next,
            0
        ),
        ImageEdgeFeedbackKind::Step
    );

    let start = Instant::now();
    state.edge_feedback.trigger(
        ImageNavigationDirection::Next,
        ImageEdgeFeedbackKind::Step,
        Some(240),
        start,
    );
    assert!(state.tick_animation(start + Duration::from_millis(40), false));
    assert!(state.edge_feedback.is_active());
    assert!(state.tick_animation(start + Duration::from_millis(260), false));
    assert!(!state.edge_feedback.is_active());
    assert!(!state.tick_animation(start + Duration::from_millis(300), false));

    state.edge_feedback.trigger(
        ImageNavigationDirection::Previous,
        ImageEdgeFeedbackKind::Boundary,
        Some(300),
        start,
    );
    let reduced = state
        .edge_feedback
        .evaluate(start + Duration::from_millis(80), true);
    assert!(matches!(
        reduced,
        Some((frame, Some(300)))
            if frame.kind == ImageEdgeFeedbackKind::Boundary && frame.icon_offset_dp_tenths == 0
    ));
    assert!(state.tick_animation(start + Duration::from_millis(180), true));
    assert!(!state.edge_feedback.is_active());

    state.edge_feedback.trigger(
        ImageNavigationDirection::Next,
        ImageEdgeFeedbackKind::Step,
        Some(200),
        start,
    );
    state.apply_zoom_step(true);
    assert!(!state.edge_feedback.is_active());
}
