use zeex_ui::{
    ColorRole, DrawCommand, LayoutConfig, Row, format_file_metadata_accessible,
    format_file_metadata_subtitle, format_modified_timestamp, is_inspectable_image_name,
};

#[test]
fn timestamp_and_file_metadata_formatting_handles_timezones_and_missing_fields() {
    let ts_2026_dec_25_utc = 1_798_209_000_u64;
    assert_eq!(
        format_modified_timestamp(ts_2026_dec_25_utc, 0).as_deref(),
        Some("25 Dec 2026 14:30")
    );
    assert_eq!(
        format_modified_timestamp(ts_2026_dec_25_utc, 14_400).as_deref(),
        Some("25 Dec 2026 18:30")
    );
    assert_eq!(
        format_modified_timestamp(1_709_208_000, 0).as_deref(),
        Some("29 Feb 2024 12:00")
    );

    assert_eq!(
        format_file_metadata_subtitle(1_887_437, Some(ts_2026_dec_25_utc), Some((1254, 1254)), 0,),
        "1254×1254 · 1.8 MB · 25 Dec 2026 14:30"
    );
    assert_eq!(format_file_metadata_subtitle(512, None, None, 0), "512 B");
    assert_eq!(
        format_file_metadata_accessible(1_887_437, Some(ts_2026_dec_25_utc), Some((1254, 1254)), 0,),
        "1254 by 1254, 1.8 MB, 25 Dec 2026 14:30"
    );
    assert!(is_inspectable_image_name("photo.JPG"));
    assert!(is_inspectable_image_name("diagram.svg"));
    assert!(!is_inspectable_image_name("notes.txt"));
}

#[test]
fn two_line_row_geometry_scales_from_50_to_300_without_overlap_or_clipping() {
    for scale in [50_u16, 100, 125, 150, 200, 300] {
        let config = LayoutConfig::new(360, 640, scale, false);
        let metrics = config.metrics();
        let geom = config.row_geometry(100);
        assert!(metrics.row_height >= 48);
        assert!(metrics.secondary_text_size <= metrics.text_size);
        assert!(
            !geom
                .primary_label_rect
                .intersects(geom.secondary_label_rect)
        );
        assert!(geom.primary_label_rect.y >= geom.row_rect.y);
        assert!(geom.secondary_label_rect.bottom() <= geom.row_rect.bottom());
        assert!(!geom.activate_rect.intersects(geom.toggle_rect));
    }
}

#[test]
fn row_draw_commands_and_accessibility_label_include_metadata_subtitle() {
    let mut row = Row {
        path: "Photos/sunset.jpg".into(),
        name: "sunset.jpg".into(),
        folder: false,
        selected: false,
        readonly: true,
        protected: false,
        hidden: false,
        size_bytes: 1_887_437,
        modified_unix_secs: Some(1_798_209_000),
        image_width: None,
        image_height: None,
        subtitle: None,
    };
    row.refresh_file_subtitle(0);
    assert_eq!(row.subtitle.as_deref(), Some("1.8 MB · 25 Dec 2026 14:30"));
    assert_eq!(
        row.label(),
        "File, sunset.jpg, 1.8 MB, 25 Dec 2026 14:30, read-only"
    );

    assert!(row.apply_image_dimensions(Some((1254, 1254)), 0));
    assert_eq!(
        row.subtitle.as_deref(),
        Some("1254×1254 · 1.8 MB · 25 Dec 2026 14:30")
    );
    assert_eq!(
        row.label(),
        "File, sunset.jpg, 1254 by 1254, 1.8 MB, 25 Dec 2026 14:30, read-only"
    );

    let geom = LayoutConfig::new(360, 640, 100, false).row_geometry(0);
    let commands = geom.draw_commands(&row, None, 0);
    let text_cmds: Vec<_> = commands
        .iter()
        .filter_map(|cmd| match cmd {
            DrawCommand::DrawText {
                text,
                size,
                color,
                ellipsis_middle,
                ..
            } => Some((text.as_str(), *size, *color, *ellipsis_middle)),
            _ => None,
        })
        .collect();
    assert_eq!(text_cmds.len(), 2);
    assert_eq!(
        text_cmds.first().copied(),
        Some(("sunset.jpg", 16, ColorRole::Ink, true))
    );
    assert_eq!(
        text_cmds.get(1).copied(),
        Some((
            "1254×1254 · 1.8 MB · 25 Dec 2026 14:30",
            12,
            ColorRole::Muted,
            false
        ))
    );
}
