#![forbid(unsafe_code)]

use zeex_core::{MAX_DIRECTORY_ROWS, SessionAction};
use zeex_ui::{
    ColorRole, DrawCommand, FOLDER_LIST_CONTAINER_ID, FocusTarget, FolderSemantics, FolderWindow,
    IconKind, LayoutConfig, Palette, ROW_STYLE, Row, RowFocusPart, SelectionTransition,
    SemanticRole, ThemeMode, Viewport, runtime_id_parts, stable_node_id, virtual_node_id,
};

fn luminance(rgb: u32) -> f64 {
    let [_, r, g, b] = rgb.to_be_bytes();
    let linear = |component: u8| {
        let v = f64::from(component) / 255.;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

#[test]
fn selection_preserves_contrast_in_both_themes() {
    for theme in [ThemeMode::Light, ThemeMode::Dark] {
        let palette = Palette::for_theme(theme);
        for background_role in [ColorRole::Surface, ColorRole::SelectedSurface] {
            let background = palette.resolve(background_role);
            for foreground_role in [
                ColorRole::Ink,
                ColorRole::Folder,
                ColorRole::Action,
                ColorRole::Muted,
                ColorRole::Focus,
            ] {
                let foreground = palette.resolve(foreground_role);
                let a = luminance(background);
                let b = luminance(foreground);
                let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                assert!(
                    ratio
                        >= if foreground_role == ColorRole::Muted {
                            3.
                        } else {
                            4.5
                        }
                );
            }
        }
    }
    assert!(u32::from(ROW_STYLE.target) >= 48);
}

#[test]
fn prefetch_is_bounded_at_both_ends_and_for_oversized_windows() {
    for total in [10_000_u32, 100_000] {
        for first in [0, 1, total / 2, total - 1] {
            for count in [0, 1, 16, 32, 128, 256, u32::MAX] {
                let range = Viewport::new(first, count);
                assert!(range.offset <= first);
                assert!((1..=MAX_DIRECTORY_ROWS).contains(&range.limit));
                assert!(range.offset + range.limit >= first + count.clamp(1, MAX_DIRECTORY_ROWS));
                assert!(range.limit <= count.max(1).saturating_mul(3));
            }
        }
    }
}

#[test]
fn row_and_selection_use_distinct_actions_and_the_full_path() {
    let row = Row {
        path: "旅行/Работа".into(),
        name: "Работа".into(),
        selected: false,
        folder: true,
    };
    let nodes = row.semantics();
    assert_eq!(nodes.label, "Folder, Работа");
    assert_eq!(nodes.toggle_label, "Select Работа");
    assert_eq!(
        nodes.activate,
        SessionAction::NavigateTo {
            path: row.path.clone()
        }
    );
    assert_eq!(
        nodes.toggle,
        SessionAction::ToggleSelection {
            path: row.path.clone()
        }
    );
    assert_eq!(
        row.select(),
        SessionAction::SelectOnly {
            path: row.path.clone()
        }
    );
    let file = Row {
        folder: false,
        ..row
    };
    assert_eq!(file.activate(), file.toggle());
}

#[test]
fn row_geometry_keeps_safe_targets_non_overlapping_across_phone_desktop_and_scales() {
    let cases = [
        (360_u32, 640_u32, 100_u16, 48_u32, 16_u16, 232_u32),
        (360, 640, 150, 53, 24, 232),
        (360, 640, 200, 64, 32, 232),
        (840, 650, 100, 48, 16, 712),
        (840, 650, 150, 53, 24, 712),
        (840, 650, 200, 64, 32, 712),
    ];
    for (width, height, scale, expected_row_h, expected_text, expected_label_w) in cases {
        let config = LayoutConfig::new(width, height, scale, false);
        let metrics = config.metrics();
        assert_eq!(metrics.row_height, expected_row_h);
        assert_eq!(metrics.text_size, expected_text);
        let geom = config.row_geometry(0);
        assert_eq!(geom.label_rect.width, expected_label_w);
        assert!(geom.toggle_rect.width >= 48);
        assert!(geom.toggle_rect.height >= 48);
        assert!(!geom.activate_rect.intersects(geom.toggle_rect));
        assert_eq!(
            geom.row_rect.right() - geom.toggle_rect.right(),
            i32::from(ROW_STYLE.gutter)
        );
        assert_eq!(
            geom.hit_test(geom.label_rect.x + 1, geom.label_rect.center().y),
            Some(RowFocusPart::Row)
        );
        assert_eq!(
            geom.hit_test(geom.toggle_rect.center().x, geom.toggle_rect.center().y),
            Some(RowFocusPart::Toggle)
        );
        assert_eq!(
            geom.hit_test(geom.row_rect.right() - 1, geom.row_rect.center().y),
            None
        );
    }

    let cramped = LayoutConfig::new(96, 200, 100, false).row_geometry(0);
    assert_eq!(cramped.toggle_rect.width, 48);
    assert!(!cramped.activate_rect.intersects(cramped.toggle_rect));
}

#[test]
fn reduced_motion_switches_selection_indicator_immediately_without_intermediate_frames() {
    assert_eq!(SelectionTransition::duration_ms(true), 0);
    assert_eq!(
        SelectionTransition::duration_ms(false),
        ROW_STYLE.transition_ms
    );
    assert_eq!(SelectionTransition::progress_permille(true, 0, true), 1000);
    assert_eq!(SelectionTransition::progress_permille(false, 0, true), 0);

    let mid = SelectionTransition::progress_permille(true, 70, false);
    assert!((1..1000).contains(&mid));
    assert!(SelectionTransition::dot_radius_tenths(mid) > 0);
    assert_eq!(SelectionTransition::dot_radius_tenths(1000), 0);
    assert_eq!(SelectionTransition::dot_radius_tenths(0), 30);

    let row = Row {
        path: "very_long_report_2026_final_quarterly_archive_with_unicode_документ.txt".into(),
        name: "very_long_report_2026_final_quarterly_archive_with_unicode_документ.txt".into(),
        folder: false,
        selected: true,
    };
    let geom = LayoutConfig::new(360, 640, 200, true).row_geometry(64);
    let commands = geom.draw_commands(&row, Some(RowFocusPart::Toggle), 1000);
    assert!(commands.iter().any(|cmd| matches!(
        cmd,
        DrawCommand::FillRect {
            color: ColorRole::SelectedSurface,
            ..
        }
    )));
    assert!(commands.iter().any(|cmd| matches!(
        cmd,
        DrawCommand::StrokeIcon {
            icon: IconKind::Check,
            scale_permille: 1000,
            color: ColorRole::Action,
            ..
        }
    )));
    assert!(
        !commands
            .iter()
            .any(|cmd| matches!(cmd, DrawCommand::FillCircle { .. }))
    );
    assert!(commands.iter().any(|cmd| matches!(
        cmd,
        DrawCommand::DrawText {
            size: 32,
            ellipsis_middle: true,
            ..
        }
    )));
    assert!(commands.iter().any(|cmd| matches!(
        cmd,
        DrawCommand::StrokeRect { rect, color: ColorRole::Focus, .. } if *rect == geom.toggle_rect.inset(1)
    )));
}

#[test]
fn semantics_expose_distinct_stable_identities_bounds_roles_and_focus_order() {
    let window = FolderWindow {
        path: "Work".into(),
        selected: 1,
        actions: zeex_core::SessionContextActions {
            folder_actions: Vec::new(),
            selection_actions: Vec::new(),
        },
        revision: "rev-1".into(),
        offset: 10,
        total: 100,
        rows: vec![
            Row {
                path: "Work/Subfolder".into(),
                name: "Subfolder".into(),
                folder: true,
                selected: false,
            },
            Row {
                path: "Work/Заявка.txt".into(),
                name: "Заявка.txt".into(),
                folder: false,
                selected: true,
            },
        ],
    };
    let focus = FocusTarget {
        path: "Work/Заявка.txt".into(),
        fallback_index: 11,
        part: RowFocusPart::Toggle,
    };
    let config = LayoutConfig::new(360, 128, 100, false);
    let tree = FolderSemantics::from_window(&window, config, 10, Some(&focus));
    assert_eq!(tree.container_id, FOLDER_LIST_CONTAINER_ID);
    assert_eq!(tree.container_role, SemanticRole::List);
    assert_eq!(tree.nodes.len(), 4);
    assert_eq!(
        tree.focused_node_id.as_deref(),
        Some("toggle:Work/Заявка.txt")
    );
    let orders: Vec<u32> = tree.nodes.iter().map(|n| n.focus_order).collect();
    assert_eq!(orders, vec![20, 21, 22, 23]);

    let row_node = tree.find_by_stable_id("row:Work/Subfolder");
    let toggle_node = tree.find_by_stable_id("toggle:Work/Subfolder");
    assert!(row_node.is_some());
    assert!(toggle_node.is_some());
    if let (Some(r), Some(t)) = (row_node, toggle_node) {
        assert_eq!(r.role, SemanticRole::ListItem);
        assert_eq!(t.role, SemanticRole::Toggle);
        assert_ne!(r.virtual_id, t.virtual_id);
        assert_eq!(r.virtual_id % 2, 0);
        assert_eq!(t.virtual_id % 2, 1);
        assert!(!r.bounds.intersects(t.bounds));
        assert_eq!(
            r.primary_action,
            SessionAction::NavigateTo {
                path: "Work/Subfolder".into()
            }
        );
        assert_eq!(
            t.primary_action,
            SessionAction::ToggleSelection {
                path: "Work/Subfolder".into()
            }
        );
    }

    assert_eq!(
        stable_node_id("Work/Заявка.txt", RowFocusPart::Row),
        "row:Work/Заявка.txt"
    );
    assert_ne!(
        virtual_node_id("Work/Заявка.txt", RowFocusPart::Row),
        virtual_node_id("Work/Заявка.txt", RowFocusPart::Toggle)
    );
    assert_ne!(
        runtime_id_parts("Work/Заявка.txt", RowFocusPart::Row),
        runtime_id_parts("Work/Заявка.txt", RowFocusPart::Toggle)
    );
}
