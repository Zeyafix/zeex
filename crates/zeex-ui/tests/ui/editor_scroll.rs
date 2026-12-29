use zeex_ui::{
    clamp_scroll_offset, compute_scrollbar_metrics, drag_y_to_scroll_offset, step_inertial_scroll,
};

#[test]
fn scrollbar_hides_when_content_fits_and_scales_thumb_with_minimum_floor() {
    let short = compute_scrollbar_metrics(0.0, 800.0, 600.0, 760.0, 36.0);
    assert!(!short.visible);
    assert_eq!(short.max_scroll, 0.0);

    let huge = compute_scrollbar_metrics(0.0, 800.0, 120_000.0, 760.0, 48.0);
    assert!(huge.visible);
    assert!((huge.thumb_height - 48.0).abs() < 0.01);
    assert!((huge.thumb_top - 0.0).abs() < 0.01);
    assert!((huge.max_scroll - 119_200.0).abs() < 0.01);

    let bottom = compute_scrollbar_metrics(119_200.0, 800.0, 120_000.0, 760.0, 48.0);
    assert!((bottom.thumb_top - (760.0 - 48.0)).abs() < 0.01);
}

#[test]
fn drag_mapping_clamps_bounds_and_preserves_grab_anchor() {
    let m = compute_scrollbar_metrics(2_000.0, 1_000.0, 5_000.0, 800.0, 40.0);
    assert!(m.visible);
    assert!((m.thumb_height - 160.0).abs() < 0.01);
    assert!((m.thumb_top - 320.0).abs() < 0.01);

    let grab_offset = 60.0;
    let stay = drag_y_to_scroll_offset(
        10.0 + m.thumb_top + grab_offset,
        10.0,
        800.0,
        m.thumb_height,
        grab_offset,
        m.max_scroll,
    );
    assert!((stay - 2_000.0).abs() < 0.5);

    let top = drag_y_to_scroll_offset(
        -200.0,
        10.0,
        800.0,
        m.thumb_height,
        grab_offset,
        m.max_scroll,
    );
    assert_eq!(top, 0.0);

    let end = drag_y_to_scroll_offset(
        2_000.0,
        10.0,
        800.0,
        m.thumb_height,
        grab_offset,
        m.max_scroll,
    );
    assert!((end - 4_000.0).abs() < 0.01);
}

#[test]
fn scroll_clamping_and_inertial_stepping_respect_bounds_and_reduced_motion() {
    assert_eq!(clamp_scroll_offset(-50.0, 2_000.0, 500.0), 0.0);
    assert_eq!(clamp_scroll_offset(5_000.0, 2_000.0, 500.0), 1_500.0);

    let (instant, active) = step_inertial_scroll(0.0, 360.0, true);
    assert_eq!(instant, 360.0);
    assert!(!active);

    let mut pos = 0.0;
    let mut steps = 0;
    loop {
        let (next, more) = step_inertial_scroll(pos, 360.0, false);
        assert!(next >= pos);
        pos = next;
        steps += 1;
        if !more || steps > 60 {
            break;
        }
    }
    assert!((pos - 360.0).abs() < 0.01);
    assert!(steps > 2 && steps <= 40);
}
