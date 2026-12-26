use zeex_core::{ImageNavigationDirection, ImageSiblings};
use zeex_ui::{
    ImageEdgeZone, classify_image_edge_tap, image_boundary_notice, image_position_label,
    next_image_accessible_name, previous_image_accessible_name,
};

#[test]
fn edge_tap_classification_respects_gesture_insets_zoom_and_panning() {
    assert_eq!(
        classify_image_edge_tap(10.0, 1080.0, 48.0, 48.0, 48.0, 100, false),
        ImageEdgeZone::Center
    );
    assert_eq!(
        classify_image_edge_tap(1070.0, 1080.0, 48.0, 48.0, 48.0, 100, false),
        ImageEdgeZone::Center
    );
    assert_eq!(
        classify_image_edge_tap(100.0, 1080.0, 48.0, 48.0, 48.0, 100, false),
        ImageEdgeZone::Previous
    );
    assert_eq!(
        classify_image_edge_tap(960.0, 1080.0, 48.0, 48.0, 48.0, 100, false),
        ImageEdgeZone::Next
    );
    assert_eq!(
        classify_image_edge_tap(540.0, 1080.0, 48.0, 48.0, 48.0, 100, false),
        ImageEdgeZone::Center
    );
    assert_eq!(
        classify_image_edge_tap(100.0, 1080.0, 48.0, 48.0, 48.0, 150, false),
        ImageEdgeZone::Center
    );
    assert_eq!(
        classify_image_edge_tap(960.0, 1080.0, 48.0, 48.0, 48.0, 100, true),
        ImageEdgeZone::Center
    );
}

#[test]
fn accessible_names_and_boundary_notices_describe_sibling_state() {
    let middle = ImageSiblings {
        current_path: "photos/b.png".into(),
        parent_directory: "photos".into(),
        previous_path: Some("photos/a.png".into()),
        next_path: Some("photos/c.png".into()),
        position: 2,
        total: 3,
    };
    assert_eq!(image_position_label(&middle).as_deref(), Some("2 / 3"));
    assert_eq!(
        previous_image_accessible_name(Some(&middle)),
        "Previous image: a.png"
    );
    assert_eq!(
        next_image_accessible_name(Some(&middle)),
        "Next image: c.png"
    );

    let first = ImageSiblings {
        current_path: "photos/a.png".into(),
        parent_directory: "photos".into(),
        previous_path: None,
        next_path: Some("photos/b.png".into()),
        position: 1,
        total: 3,
    };
    assert_eq!(
        previous_image_accessible_name(Some(&first)),
        "Previous image (at first image)"
    );
    assert_eq!(
        image_boundary_notice(ImageNavigationDirection::Previous, &first),
        "First image (1 of 3)"
    );
}
