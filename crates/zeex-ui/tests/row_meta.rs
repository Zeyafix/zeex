use zeex_ui::{
    ColorRole, DrawCommand, LayoutConfig, Row, estimate_wrapped_line_count, format_audio_bitrate,
    format_file_metadata_accessible, format_file_metadata_subtitle,
    format_folder_counts_accessible, format_folder_counts_subtitle, format_modified_timestamp,
    format_video_duration, format_video_duration_accessible, is_audio_file_name,
    is_inspectable_entry_name, is_inspectable_image_name,
};

fn empty_row(path: &str, name: &str, folder: bool) -> Row {
    Row {
        path: path.into(),
        name: name.into(),
        folder,
        selected: false,
        readonly: false,
        protected: false,
        hidden: false,
        size_bytes: 0,
        modified_unix_secs: None,
        image_width: None,
        image_height: None,
        video_width: None,
        video_height: None,
        video_duration_ms: None,
        audio_bitrate_kbps: None,
        size_meta: None,
        modified_meta: None,
        trailing_top_meta: None,
        trailing_bottom_meta: None,
        folder_count: None,
        file_count: None,
        subtitle: None,
        clipboard_state: None,
    }
}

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
        format_file_metadata_subtitle(1_887_437, Some(ts_2026_dec_25_utc), Some((1254, 1254)), 0),
        "1254×1254 · 1.8 MB · 25 Dec 2026 14:30"
    );
    assert_eq!(format_file_metadata_subtitle(512, None, None, 0), "512 B");
    assert_eq!(
        format_file_metadata_accessible(1_887_437, Some(ts_2026_dec_25_utc), Some((1254, 1254)), 0),
        "1254 by 1254, 1.8 MB, 25 Dec 2026 14:30"
    );
    assert_eq!(format_audio_bitrate(320), "320 kbps");
    assert!(is_inspectable_image_name("photo.JPG"));
    assert!(is_inspectable_image_name("diagram.svg"));
    assert!(is_audio_file_name("track.mp3"));
    assert!(is_audio_file_name("lossless.FLAC"));
    assert!(is_audio_file_name("podcast.opus"));
    assert!(is_audio_file_name("voice.wav"));
    assert!(is_audio_file_name("song.m4a"));
    assert!(is_inspectable_entry_name("track.mp3"));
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
fn image_row_places_resolution_top_right_and_size_and_date_bottom_right() -> Result<(), &'static str>
{
    let mut row = empty_row("Photos/sunset.jpg", "sunset.jpg", false);
    row.readonly = true;
    row.size_bytes = 1_887_437;
    row.modified_unix_secs = Some(1_798_209_000);
    row.refresh_file_subtitle(0);
    assert_eq!(row.size_meta.as_deref(), Some("1.8 MB"));
    assert_eq!(row.modified_meta.as_deref(), Some("25 Dec 2026 14:30"));
    assert_eq!(row.subtitle, None);
    assert_eq!(
        row.label(),
        "File, sunset.jpg, 1.8 MB, 25 Dec 2026 14:30, read-only"
    );

    assert!(row.apply_image_dimensions(Some((1254, 1254)), 0));
    assert_eq!(row.trailing_top_meta.as_deref(), Some("1254×1254"));
    assert_eq!(
        row.label(),
        "File, sunset.jpg, 1254 by 1254, 1.8 MB, 25 Dec 2026 14:30, read-only"
    );

    let config = LayoutConfig::new(360, 640, 100, false);
    let geom = config.row_geometry_for_row(0, &row);
    let commands = geom.draw_commands(&row, None, 0);
    let texts: Vec<_> = commands
        .iter()
        .filter_map(|cmd| match cmd {
            DrawCommand::DrawText {
                rect,
                text,
                align_right,
                wrap,
                ellipsis_middle,
                ..
            } => Some((*rect, text.as_str(), *align_right, *wrap, *ellipsis_middle)),
            _ => None,
        })
        .collect();
    assert_eq!(texts.len(), 4);
    let find_text = |needle: &str| texts.iter().find(|item| item.1 == needle).copied();
    let (title_rect, _, title_right, title_wrap, title_ellip) =
        find_text("sunset.jpg").ok_or("missing title command")?;
    let (res_rect, _, res_right, _, _) =
        find_text("1254×1254").ok_or("missing resolution command")?;
    let (size_rect, _, size_right, _, _) = find_text("1.8 MB").ok_or("missing size command")?;
    let (mod_rect, _, mod_right, _, _) =
        find_text("25 Dec 2026 14:30").ok_or("missing modified command")?;
    assert!(!title_right && title_wrap && !title_ellip);
    assert!(res_right && size_right && mod_right);
    assert!(!title_rect.intersects(geom.toggle_rect));
    assert!(!title_rect.intersects(res_rect));
    assert_eq!(res_rect.right(), geom.toggle_rect.right());
    assert_eq!(size_rect.right(), geom.toggle_rect.right());
    assert!(mod_rect.right() < size_rect.x);
    assert_eq!(mod_rect.y, size_rect.y);
    assert!(res_rect.bottom() <= size_rect.y);
    Ok(())
}

#[test]
fn folder_counts_formatting_and_row_accessibility_cover_singular_plural_and_empty() {
    assert_eq!(format_folder_counts_subtitle(0, 0), "Empty");
    assert_eq!(format_folder_counts_subtitle(1, 0), "1 folder");
    assert_eq!(format_folder_counts_subtitle(3, 0), "3 folders");
    assert_eq!(format_folder_counts_subtitle(0, 1), "1 file");
    assert_eq!(format_folder_counts_subtitle(0, 12), "12 files");
    assert_eq!(format_folder_counts_subtitle(1, 1), "1 folder · 1 file");
    assert_eq!(format_folder_counts_subtitle(3, 12), "3 folders · 12 files");
    assert_eq!(
        format_folder_counts_accessible(3, 12),
        "3 folders, 12 files"
    );

    let mut folder_row = empty_row("Documents/Archive", "Archive", true);
    assert_eq!(folder_row.label(), "Folder, Archive");

    assert!(folder_row.apply_folder_counts(Some((2, 3))));
    assert_eq!(folder_row.subtitle.as_deref(), Some("2 folders · 3 files"));
    assert_eq!(folder_row.label(), "Folder, Archive, 2 folders, 3 files");

    let geom = LayoutConfig::new(360, 640, 100, false).row_geometry_for_row(0, &folder_row);
    let commands = geom.draw_commands(&folder_row, None, 0);
    let text_cmds: Vec<_> = commands
        .iter()
        .filter_map(|cmd| match cmd {
            DrawCommand::DrawText {
                text,
                size,
                color,
                wrap,
                ..
            } => Some((text.as_str(), *size, *color, *wrap)),
            _ => None,
        })
        .collect();
    assert_eq!(text_cmds.len(), 2);
    assert!(text_cmds.contains(&("Archive", 16, ColorRole::Ink, true)));
    assert!(text_cmds.contains(&("2 folders · 3 files", 12, ColorRole::Muted, false)));

    assert!(folder_row.apply_folder_counts(Some((0, 0))));
    assert_eq!(folder_row.subtitle.as_deref(), Some("Empty"));
    assert_eq!(folder_row.label(), "Folder, Archive, Empty");

    assert!(folder_row.apply_folder_counts(None));
    assert_eq!(folder_row.subtitle, None);
    assert_eq!(folder_row.label(), "Folder, Archive");
}

#[test]
fn video_duration_formatting_omits_zero_components_and_exposes_accessible_speech() {
    assert_eq!(format_video_duration(0), "0s");
    assert_eq!(format_video_duration(499), "0s");
    assert_eq!(format_video_duration(500), "1s");
    assert_eq!(format_video_duration(9_000), "9s");
    assert_eq!(format_video_duration(42_000), "42s");
    assert_eq!(format_video_duration(59_400), "59s");
    assert_eq!(format_video_duration(60_000), "1m");
    assert_eq!(format_video_duration(120_000), "2m");
    assert_eq!(format_video_duration(85_000), "1m 25s");
    assert_eq!(format_video_duration(3_600_000), "1h");
    assert_eq!(format_video_duration(3_605_000), "1h 5s");
    assert_eq!(format_video_duration(3_660_000), "1h 1m");
    assert_eq!(format_video_duration(3_725_000), "1h 2m 5s");
    assert_eq!(format_video_duration(7_322_000), "2h 2m 2s");

    assert_eq!(format_video_duration_accessible(0), "0 seconds");
    assert_eq!(format_video_duration_accessible(1_000), "1 second");
    assert_eq!(format_video_duration_accessible(42_000), "42 seconds");
    assert_eq!(format_video_duration_accessible(60_000), "1 minute");
    assert_eq!(format_video_duration_accessible(120_000), "2 minutes");
    assert_eq!(
        format_video_duration_accessible(85_000),
        "1 minute, 25 seconds"
    );
    assert_eq!(format_video_duration_accessible(3_600_000), "1 hour");
    assert_eq!(
        format_video_duration_accessible(3_725_000),
        "1 hour, 2 minutes, 5 seconds"
    );
    assert!(is_inspectable_entry_name("clip.mp4"));
    assert!(is_inspectable_entry_name("photo.png"));
    assert!(!is_inspectable_entry_name("notes.txt"));
}

#[test]
fn video_rows_expand_for_wrapping_names_and_keep_title_clear_of_toggle() -> Result<(), &'static str>
{
    let mut video = empty_row(
        "Videos/04-landscape_video_1080p_summer_documentary_cut_final.mp4",
        "04-landscape_video_1080p_summer_documentary_cut_final.mp4",
        false,
    );
    video.readonly = true;
    video.size_bytes = 2_097_152;
    video.modified_unix_secs = Some(1_798_209_000);
    video.refresh_file_subtitle(0);
    assert!(video.apply_video_details(Some((1080, 1920)), Some(85_000)));
    assert_eq!(video.trailing_top_meta.as_deref(), Some("1080×1920"));
    assert_eq!(video.trailing_bottom_meta.as_deref(), Some("1m 25s"));
    assert_eq!(
        video.label(),
        "File, 04-landscape_video_1080p_summer_documentary_cut_final.mp4, 1080 by 1920, 1 minute, 25 seconds, 2.0 MB, 25 Dec 2026 14:30, read-only"
    );

    for (width, scale) in [
        (360_u32, 100_u16),
        (360, 200),
        (360, 300),
        (840, 100),
        (840, 150),
    ] {
        let config = LayoutConfig::new(width, 640, scale, false);
        let min_height = config.metrics().row_height;
        let geom = config.row_geometry_for_row(0, &video);
        assert!(geom.row_rect.height >= min_height);
        if width == 360 {
            assert!(
                estimate_wrapped_line_count(
                    &video.name,
                    config.row_title_width(&video),
                    config.metrics().text_size
                ) >= 2
            );
            assert!(geom.row_rect.height > min_height);
        }
        let cmds = geom.draw_commands(&video, None, 0);
        let texts: Vec<_> = cmds
            .iter()
            .filter_map(|cmd| match cmd {
                DrawCommand::DrawText {
                    rect,
                    text,
                    align_right,
                    wrap,
                    ..
                } => Some((*rect, text.as_str(), *align_right, *wrap)),
                _ => None,
            })
            .collect();
        let (title_rect, _, title_right, title_wrap) = texts
            .iter()
            .find(|t| t.1 == video.name)
            .copied()
            .ok_or("missing video title")?;
        let (res_rect, _, res_right, _) = texts
            .iter()
            .find(|t| t.1 == "1080×1920")
            .copied()
            .ok_or("missing video res")?;
        let (dur_rect, _, dur_right, _) = texts
            .iter()
            .find(|t| t.1 == "1m 25s")
            .copied()
            .ok_or("missing video dur")?;
        let (size_rect, _, size_right, _) = texts
            .iter()
            .find(|t| t.1 == "2.0 MB")
            .copied()
            .ok_or("missing video size")?;
        assert!(!title_right && title_wrap);
        assert!(res_right && dur_right && size_right);
        assert!(!title_rect.intersects(geom.toggle_rect));
        assert!(!title_rect.intersects(res_rect));
        assert!(!title_rect.intersects(dur_rect));
        assert!(!res_rect.intersects(dur_rect));
        assert!(dur_rect.y > res_rect.y);
        assert!(dur_rect.bottom() <= size_rect.y);
        assert_eq!(res_rect.right(), geom.toggle_rect.right());
        assert_eq!(dur_rect.right(), geom.toggle_rect.right());
        assert_eq!(size_rect.right(), geom.toggle_rect.right());
    }
    Ok(())
}

#[test]
fn audio_row_places_bitrate_kbps_top_right_and_exposes_accessible_label() {
    let mut audio = empty_row(
        "Music/06-master_soundtrack_symphony_no_9_studio_edition_320kbps.mp3",
        "06-master_soundtrack_symphony_no_9_studio_edition_320kbps.mp3",
        false,
    );
    audio.size_bytes = 4_194_304;
    audio.modified_unix_secs = Some(1_798_209_000);
    audio.refresh_file_subtitle(0);
    assert!(audio.apply_audio_details(Some(320)));
    assert_eq!(audio.trailing_top_meta.as_deref(), Some("320 kbps"));
    assert_eq!(audio.trailing_bottom_meta, None);
    assert_eq!(
        audio.label(),
        "File, 06-master_soundtrack_symphony_no_9_studio_edition_320kbps.mp3, 320 kbps, 4.0 MB, 25 Dec 2026 14:30"
    );

    let config = LayoutConfig::new(360, 640, 100, false);
    let geom = config.row_geometry_for_row(0, &audio);
    let cmds = geom.draw_commands(&audio, None, 0);
    assert!(cmds.iter().any(|cmd| matches!(
        cmd,
        DrawCommand::DrawText {
            text,
            align_right: true,
            ..
        } if text == "320 kbps"
    )));
}
