use super::*;
use crate::image::exif::{
    build_minimal_exif_app1_payload, parse_exif_orientation_from_app1, update_exif_app1_orientation,
};
use crate::image::transform::apply_orientation_to_pixels;

#[test]
fn exif_orientation_rotation_composition_forms_reversible_group() {
    let all = [
        ExifOrientation::Normal,
        ExifOrientation::FlipHorizontal,
        ExifOrientation::Rotate180,
        ExifOrientation::FlipVertical,
        ExifOrientation::Transpose,
        ExifOrientation::Rotate90Cw,
        ExifOrientation::Transverse,
        ExifOrientation::Rotate270Cw,
    ];

    for orientation in all {
        assert_eq!(
            orientation
                .compose_rotation(RotationDirection::Right90)
                .compose_rotation(RotationDirection::Left90),
            orientation
        );
        assert_eq!(
            orientation
                .compose_rotation(RotationDirection::Left90)
                .compose_rotation(RotationDirection::Right90),
            orientation
        );
        let four_right = orientation
            .compose_rotation(RotationDirection::Right90)
            .compose_rotation(RotationDirection::Right90)
            .compose_rotation(RotationDirection::Right90)
            .compose_rotation(RotationDirection::Right90);
        assert_eq!(four_right, orientation);
    }
}

#[test]
fn pixel_orientation_matches_composed_rotations_across_all_eight_states()
-> Result<(), Box<dyn std::error::Error>> {
    let pixels = vec![10_u8, 20, 30, 40, 50, 60];
    let all = [
        ExifOrientation::Normal,
        ExifOrientation::FlipHorizontal,
        ExifOrientation::Rotate180,
        ExifOrientation::FlipVertical,
        ExifOrientation::Transpose,
        ExifOrientation::Rotate90Cw,
        ExifOrientation::Transverse,
        ExifOrientation::Rotate270Cw,
    ];

    for orientation in all {
        let (w1, h1, oriented) = apply_orientation_to_pixels(&pixels, 3, 2, 1, orientation)?;
        let (w_right_seq, h_right_seq, right_seq) =
            apply_orientation_to_pixels(&oriented, w1, h1, 1, ExifOrientation::Rotate90Cw)?;
        let composed_right = orientation.compose_rotation(RotationDirection::Right90);
        let (w_right_cmp, h_right_cmp, right_cmp) =
            apply_orientation_to_pixels(&pixels, 3, 2, 1, composed_right)?;
        assert_eq!(
            (w_right_seq, h_right_seq, right_seq),
            (w_right_cmp, h_right_cmp, right_cmp)
        );

        let (w_left_seq, h_left_seq, left_seq) =
            apply_orientation_to_pixels(&oriented, w1, h1, 1, ExifOrientation::Rotate270Cw)?;
        let composed_left = orientation.compose_rotation(RotationDirection::Left90);
        let (w_left_cmp, h_left_cmp, left_cmp) =
            apply_orientation_to_pixels(&pixels, 3, 2, 1, composed_left)?;
        assert_eq!(
            (w_left_seq, h_left_seq, left_seq),
            (w_left_cmp, h_left_cmp, left_cmp)
        );
    }

    Ok(())
}

#[test]
fn exif_app1_updater_updates_in_place_and_relocates_when_tag_missing() {
    let minimal = build_minimal_exif_app1_payload(ExifOrientation::Rotate90Cw);
    assert_eq!(
        parse_exif_orientation_from_app1(&minimal),
        Some(ExifOrientation::Rotate90Cw)
    );
    let updated = update_exif_app1_orientation(&minimal, ExifOrientation::Rotate270Cw);
    assert_eq!(
        updated
            .as_deref()
            .and_then(parse_exif_orientation_from_app1),
        Some(ExifOrientation::Rotate270Cw)
    );

    let mut big_endian_no_orientation = Vec::new();
    big_endian_no_orientation.extend_from_slice(b"Exif\0\0");
    big_endian_no_orientation.extend_from_slice(b"MM");
    big_endian_no_orientation.extend_from_slice(&0x002A_u16.to_be_bytes());
    big_endian_no_orientation.extend_from_slice(&8_u32.to_be_bytes());
    big_endian_no_orientation.extend_from_slice(&1_u16.to_be_bytes());
    big_endian_no_orientation.extend_from_slice(&0x010F_u16.to_be_bytes());
    big_endian_no_orientation.extend_from_slice(&2_u16.to_be_bytes());
    big_endian_no_orientation.extend_from_slice(&4_u32.to_be_bytes());
    big_endian_no_orientation.extend_from_slice(b"ZEX\0");
    big_endian_no_orientation.extend_from_slice(&0_u32.to_be_bytes());

    assert_eq!(
        parse_exif_orientation_from_app1(&big_endian_no_orientation),
        None
    );
    let relocated =
        update_exif_app1_orientation(&big_endian_no_orientation, ExifOrientation::Rotate180);
    assert_eq!(
        relocated
            .as_deref()
            .and_then(parse_exif_orientation_from_app1),
        Some(ExifOrientation::Rotate180)
    );
}
