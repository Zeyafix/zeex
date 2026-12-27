#![forbid(unsafe_code)]

use zeex_core::{
    BreadcrumbSegment, ClientKind, ClipboardMode, ConflictOperation, ConflictPrompt,
    FolderContextAction, MAX_DIRECTORY_ROWS, SelectionContextAction, SelectionState, SessionAction,
    SessionClipboard, SessionContextActions, SessionId, SessionSnapshot, StorageEntryKind,
    StorageVolumeInfo, TabId, TabSnapshot, TrashItemId, TrashItemMetadata, TrashReason, VolumeId,
    default_primary_volume_label,
};
use zeex_ui::{
    ActionIcon, ColorRole, ConflictDialogView, DrawCommand, FOLDER_LIST_CONTAINER_ID, FocusTarget,
    FolderSemantics, FolderToolbar, FolderWindow, IconKind, LayoutConfig, Navigation, Palette,
    ROW_STYLE, Row, RowFocusPart, SelectionTransition, SemanticRole, StorageVolumeView, ThemeMode,
    ToolbarActionId, ToolbarGroupKind, TrashEntryView, Viewport, format_tab_badge, join_child_path,
    runtime_id_parts, stable_node_id, tabs_accessible_name, virtual_node_id,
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
    assert_eq!(Palette::LIGHT.ink, 0x39_39_41);
    assert_eq!(Palette::LIGHT.action, 0x0053_5f32);
    assert_eq!(Palette::LIGHT.folder, 0x36_5b_7e);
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
                ColorRole::Danger,
            ] {
                let foreground = palette.resolve(foreground_role);
                let a = luminance(background);
                let b = luminance(foreground);
                let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                let minimum = if foreground_role == ColorRole::Muted
                    && background_role == ColorRole::SelectedSurface
                {
                    3.0
                } else {
                    4.5
                };
                assert!(ratio >= minimum);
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
        (360_u32, 640_u32, 100_u16, 56_u32, 16_u16, 212_u32),
        (360, 640, 150, 75, 24, 203),
        (360, 640, 200, 94, 32, 193),
        (840, 650, 100, 56, 16, 692),
        (840, 650, 150, 75, 24, 683),
        (840, 650, 200, 94, 32, 673),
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
    assert!(!commands.iter().any(|cmd| matches!(
        cmd,
        DrawCommand::FillCircle {
            color: ColorRole::Muted,
            ..
        }
    )));
    assert!(commands.iter().any(|cmd| matches!(
        cmd,
        DrawCommand::DrawText {
            size: 32,
            ellipsis_middle: false,
            wrap: true,
            ..
        }
    )));
    assert!(commands.iter().any(|cmd| matches!(
        cmd,
        DrawCommand::StrokeRect { rect, color: ColorRole::Focus, .. } if *rect == geom.toggle_rect.inset(1)
    )));
}

fn simple_row(path: &str, name: &str, folder: bool, selected: bool) -> Row {
    Row {
        path: path.into(),
        name: name.into(),
        folder,
        selected,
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
fn semantics_expose_distinct_stable_identities_bounds_roles_and_focus_order() {
    let window = FolderWindow {
        path: "Work".into(),
        selected: 1,
        readonly: false,
        actions: zeex_core::SessionContextActions {
            folder_actions: Vec::new(),
            selection_actions: Vec::new(),
        },
        revision: "rev-1".into(),
        offset: 10,
        total: 100,
        rows: vec![
            simple_row("Work/Subfolder", "Subfolder", true, false),
            simple_row("Work/Заявка.txt", "Заявка.txt", false, true),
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

#[test]
fn action_icons_fit_within_the_shared_viewbox() {
    assert_eq!(ActionIcon::ALL.len(), 39);
    for &icon in ActionIcon::ALL {
        let strokes = icon.strokes();
        assert_ne!(strokes.len(), 0);
        for stroke in strokes {
            assert!(stroke.len() >= 2);
            for &(x, y) in *stroke {
                assert!(x <= ROW_STYLE.icon && y <= ROW_STYLE.icon);
            }
        }
        let command = DrawCommand::StrokeActionIcon {
            icon,
            center: zeex_ui::Point { x: 24, y: 24 },
            size: 20,
            color: ColorRole::Action,
        };
        assert_eq!(
            command,
            DrawCommand::StrokeActionIcon {
                icon,
                center: zeex_ui::Point { x: 24, y: 24 },
                size: 20,
                color: ColorRole::Action,
            }
        );
    }

    let scissors = ActionIcon::Scissors.strokes();
    assert_eq!(scissors.len(), 4);
    assert_ne!(scissors, ActionIcon::Clear.strokes());
    let closed_loops: Vec<_> = scissors
        .iter()
        .filter(|stroke| stroke.len() >= 5 && stroke.first() == stroke.last())
        .collect();
    assert_eq!(closed_loops.len(), 2);
    for ring in &closed_loops {
        let min_x = ring.iter().map(|&(x, _)| x).min().unwrap_or(0);
        let max_x = ring.iter().map(|&(x, _)| x).max().unwrap_or(0);
        let min_y = ring.iter().map(|&(_, y)| y).min().unwrap_or(0);
        let max_y = ring.iter().map(|&(_, y)| y).max().unwrap_or(0);
        assert!(max_x - min_x >= 6);
        assert!(max_y - min_y >= 6);
    }

    assert_eq!(format_tab_badge(1), "1");
    assert_eq!(format_tab_badge(99), "99");
    assert_eq!(format_tab_badge(100), "99+");
    assert_eq!(tabs_accessible_name(3), "Tabs (3)");

    assert!(ROW_STYLE.stroke(IconKind::Video).len() >= 4);
    for &(x, y) in ROW_STYLE.stroke(IconKind::Video) {
        assert!(x <= ROW_STYLE.icon && y <= ROW_STYLE.icon);
    }
    assert!(zeex_ui::is_video_file_name("clip.mp4"));
    assert!(zeex_ui::is_video_file_name("MOVIE.MKV"));
    assert!(zeex_ui::is_thumbnailable_name("clip.webm"));
    assert!(zeex_ui::is_thumbnailable_name("photo.png"));
    assert!(!zeex_ui::is_thumbnailable_name("notes.txt"));
    let video_row = Row {
        path: "clip.mp4".into(),
        name: "clip.mp4".into(),
        folder: false,
        selected: false,
        readonly: false,
        protected: false,
        hidden: false,
        size_bytes: 1024,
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
        subtitle: Some("1.0 KB".into()),
        clipboard_state: None,
    };
    let cmds = LayoutConfig::new(360, 640, 100, false)
        .row_geometry(0)
        .draw_commands(&video_row, None, 0);
    assert!(cmds.iter().any(|cmd| matches!(
        cmd,
        DrawCommand::StrokeIcon {
            icon: IconKind::Video,
            ..
        }
    )));
}

#[test]
fn clipboard_row_markers_dim_cut_rows_and_expose_accessibility_state() {
    let base_row = Row {
        path: "clip.mp4".into(),
        name: "clip.mp4".into(),
        folder: false,
        selected: false,
        readonly: false,
        protected: false,
        hidden: false,
        size_bytes: 1024,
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
        subtitle: Some("1.0 KB".into()),
        clipboard_state: None,
    };
    let cut_row = Row {
        clipboard_state: Some(zeex_core::ClipboardMode::Cut),
        ..base_row.clone()
    };
    assert!(cut_row.label().contains("cut to clipboard"));
    let cut_cmds = LayoutConfig::new(360, 640, 100, false)
        .row_geometry(0)
        .draw_commands(&cut_row, None, 0);
    assert!(cut_cmds.iter().any(|cmd| matches!(
        cmd,
        DrawCommand::DrawText {
            color: ColorRole::Muted,
            ..
        }
    )));
    assert!(cut_cmds.iter().any(|cmd| matches!(
        cmd,
        DrawCommand::StrokeActionIcon {
            icon: ActionIcon::Scissors,
            ..
        }
    )));

    let copy_row = Row {
        clipboard_state: Some(zeex_core::ClipboardMode::Copy),
        ..base_row
    };
    assert!(copy_row.label().contains("copied to clipboard"));
    let copy_cmds = LayoutConfig::new(360, 640, 100, false)
        .row_geometry(0)
        .draw_commands(&copy_row, None, 0);
    assert!(copy_cmds.iter().any(|cmd| matches!(
        cmd,
        DrawCommand::StrokeActionIcon {
            icon: ActionIcon::Copy,
            color: ColorRole::Action,
            ..
        }
    )));
}

fn make_toolbar_session(
    selected: Vec<String>,
    clipboard: Option<SessionClipboard>,
    folder_actions: Vec<FolderContextAction>,
    selection_actions: Vec<SelectionContextAction>,
) -> Result<SessionSnapshot, Box<dyn std::error::Error>> {
    let tab_id = TabId::new("tab-1")?;
    Ok(SessionSnapshot {
        session_id: SessionId::new("android-main")?,
        client_kind: ClientKind::Android,
        active_tab_id: tab_id.clone(),
        tabs: vec![TabSnapshot {
            tab_id,
            volume_id: VolumeId::primary(),
            volume_label: default_primary_volume_label(),
            current_path: "Docs".into(),
            breadcrumbs: vec![BreadcrumbSegment {
                name: "Docs".into(),
                relative_path: "Docs".into(),
            }],
            selection: SelectionState {
                selected_paths: selected,
            },
            readonly: false,
            protection: zeex_core::PathProtection::None,
            active_view: zeex_core::TabActiveView::Folder,
        }],
        closed_tabs: Vec::new(),
        clipboard,
        context_actions: SessionContextActions {
            folder_actions,
            selection_actions,
        },
        pending_events_count: 0,
    })
}

#[test]
fn toolbar_and_dialogs_project_authoritative_actions() -> Result<(), Box<dyn std::error::Error>> {
    let folder_clip = make_toolbar_session(
        Vec::new(),
        Some(SessionClipboard {
            mode: ClipboardMode::Copy,
            volume_id: None,
            entries: vec!["a.txt".into()],
        }),
        vec![
            FolderContextAction::CreateFile,
            FolderContextAction::CreateDirectory,
            FolderContextAction::Paste,
            FolderContextAction::CancelClipboard,
        ],
        Vec::new(),
    )?;
    let toolbar = FolderToolbar::from_session(&folder_clip, 3).ok_or("missing toolbar")?;
    assert!(!toolbar.selection_mode);
    assert_eq!(toolbar.clipboard_count, 1);
    assert!(toolbar.danger.is_none());
    let ids: Vec<ToolbarActionId> = toolbar.primary.iter().map(|c| c.id).collect();
    assert_eq!(
        ids,
        vec![
            ToolbarActionId::CreateFile,
            ToolbarActionId::CreateFolder,
            ToolbarActionId::Paste,
            ToolbarActionId::CancelClipboard,
            ToolbarActionId::SelectAll,
        ]
    );
    let group_kinds: Vec<ToolbarGroupKind> =
        toolbar.primary_groups.iter().map(|g| g.kind).collect();
    assert_eq!(
        group_kinds,
        vec![
            ToolbarGroupKind::Create,
            ToolbarGroupKind::Clipboard,
            ToolbarGroupKind::Selection,
        ]
    );
    assert_eq!(ToolbarGroupKind::Create.label(), "Create");
    assert_eq!(ToolbarGroupKind::Clipboard.label(), "Clipboard");
    assert_eq!(ToolbarGroupKind::FileActions.label(), "File actions");
    assert_eq!(ToolbarGroupKind::Selection.label(), "Selection");

    let single_selected = make_toolbar_session(
        vec!["Docs/note.txt".into()],
        None,
        vec![
            FolderContextAction::CreateFile,
            FolderContextAction::CreateDirectory,
        ],
        vec![
            SelectionContextAction::Open,
            SelectionContextAction::Copy,
            SelectionContextAction::Cut,
            SelectionContextAction::Rename,
            SelectionContextAction::Delete,
        ],
    )?;
    let sel_bar = FolderToolbar::from_session(&single_selected, 3).ok_or("missing sel toolbar")?;
    assert!(sel_bar.selection_mode);
    assert!(
        sel_bar
            .danger
            .as_ref()
            .is_some_and(|d| d.destructive && d.id == ToolbarActionId::Delete)
    );
    let sel_ids: Vec<ToolbarActionId> = sel_bar.primary.iter().map(|c| c.id).collect();
    assert_eq!(
        sel_ids,
        vec![
            ToolbarActionId::Copy,
            ToolbarActionId::Cut,
            ToolbarActionId::Rename,
            ToolbarActionId::SelectAll,
            ToolbarActionId::ClearSelection,
        ]
    );
    let sel_group_kinds: Vec<ToolbarGroupKind> =
        sel_bar.primary_groups.iter().map(|g| g.kind).collect();
    assert_eq!(
        sel_group_kinds,
        vec![ToolbarGroupKind::FileActions, ToolbarGroupKind::Selection]
    );
    let sel_group_sizes: Vec<usize> = sel_bar
        .primary_groups
        .iter()
        .map(|g| g.controls.len())
        .collect();
    assert_eq!(sel_group_sizes, vec![3, 2]);
    Ok(())
}

#[test]
fn conflict_and_trash_views_format_reversible_metadata() -> Result<(), Box<dyn std::error::Error>> {
    let conflict = ConflictDialogView::from_core(
        &ConflictPrompt {
            operation: ConflictOperation::Copy,
            source_relative_path: "Inbox/report.txt".into(),
            destination_relative_path: "Docs/report.txt".into(),
            source_kind: StorageEntryKind::File,
            existing_kind: StorageEntryKind::File,
            suggested_rename_relative_path: "Docs/report (1).txt".into(),
            trash_item_id: None,
        },
        2,
    );
    assert_eq!(conflict.suggested_rename.as_deref(), Some("report (1).txt"));
    assert!(conflict.message.contains("Overwrite"));

    let trash_view = TrashEntryView::from_metadata(&TrashItemMetadata {
        id: TrashItemId::new("trash-1")?,
        volume_id: VolumeId::primary(),
        original_relative_path: "Docs/report.txt".into(),
        original_name: "report.txt".into(),
        kind: StorageEntryKind::File,
        size_bytes: 2048,
        deleted_unix_secs: 100,
        reason: TrashReason::OverwrittenByCopy,
    });
    assert_eq!(trash_view.reason_label, "Overwritten");
    assert_eq!(trash_view.size_label, "2.0 KB");
    assert_eq!(join_child_path("Docs", "new.txt"), "Docs/new.txt");
    assert_eq!(join_child_path("", "new.txt"), "new.txt");
    Ok(())
}

#[test]
fn storage_volume_view_formats_usage_and_navigation_labels_non_primary_volumes()
-> Result<(), Box<dyn std::error::Error>> {
    let sd_id = VolumeId::new("sd-card")?;
    let volumes = vec![
        StorageVolumeInfo {
            volume_id: VolumeId::primary(),
            label: "Internal storage".into(),
            is_primary: true,
            removable: false,
            readonly: false,
            total_bytes: 64 * 1024 * 1024 * 1024,
            used_bytes: 42 * 1024 * 1024 * 1024,
            free_bytes: 22 * 1024 * 1024 * 1024,
        },
        StorageVolumeInfo {
            volume_id: sd_id.clone(),
            label: "SD card".into(),
            is_primary: false,
            removable: true,
            readonly: false,
            total_bytes: 1000,
            used_bytes: 950,
            free_bytes: 50,
        },
    ];
    let views = StorageVolumeView::from_list(&volumes, &sd_id);
    assert_eq!(views.len(), 2);
    let primary_view = views.first().ok_or("missing primary")?;
    assert_eq!(primary_view.icon, ActionIcon::HardDrive);
    assert!(!primary_view.active);
    assert!(!primary_view.high_usage);
    assert_eq!(
        primary_view.usage_summary,
        "42.0 GB used · 22.0 GB free of 64.0 GB"
    );
    let sd_view = views.get(1).ok_or("missing sd")?;
    assert_eq!(sd_view.icon, ActionIcon::SdCard);
    assert!(sd_view.active);
    assert!(sd_view.high_usage);
    assert_eq!(sd_view.usage_permille, 950);
    assert_eq!(sd_view.usage_percent, 95);
    assert_eq!(sd_view.used_label, "950 B");
    assert_eq!(sd_view.free_label, "50 B");
    assert!(sd_view.accessible_label.contains("SD card"));
    assert!(sd_view.accessible_label.contains("active"));
    assert!(sd_view.accessible_label.contains("removable"));

    let tab_id = TabId::new("tab-2")?;
    let snapshot = SessionSnapshot {
        session_id: SessionId::new("android-main")?,
        client_kind: ClientKind::Android,
        active_tab_id: tab_id.clone(),
        tabs: vec![TabSnapshot {
            tab_id,
            volume_id: sd_id,
            volume_label: "SD card".into(),
            current_path: "DCIM/Camera".into(),
            breadcrumbs: vec![
                BreadcrumbSegment {
                    name: "/".into(),
                    relative_path: String::new(),
                },
                BreadcrumbSegment {
                    name: "DCIM".into(),
                    relative_path: "DCIM".into(),
                },
                BreadcrumbSegment {
                    name: "Camera".into(),
                    relative_path: "DCIM/Camera".into(),
                },
            ],
            selection: SelectionState::default(),
            readonly: false,
            protection: zeex_core::PathProtection::None,
            active_view: zeex_core::TabActiveView::Folder,
        }],
        closed_tabs: Vec::new(),
        clipboard: None,
        context_actions: SessionContextActions {
            folder_actions: Vec::new(),
            selection_actions: Vec::new(),
        },
        pending_events_count: 0,
    };
    let nav = Navigation::from_session(&snapshot).ok_or("missing nav")?;
    assert_eq!(nav.volume_label, "SD card");
    assert_eq!(nav.breadcrumbs, vec!["SD card", "DCIM", "Camera"]);
    assert_eq!(
        nav.tabs.first().map(|t| t.title.as_str()),
        Some("SD card · DCIM/Camera")
    );
    Ok(())
}

#[test]
fn thumbnail_slot_scales_cleanly_and_aspect_fit_never_crops() {
    let phone_50 = LayoutConfig::new(360, 640, 50, false);
    let phone_100 = LayoutConfig::new(360, 640, 100, false);
    let phone_200 = LayoutConfig::new(360, 640, 200, false);
    let phone_300 = LayoutConfig::new(360, 640, 300, false);
    let narrow_100 = LayoutConfig::new(220, 640, 100, false);

    assert_eq!(
        phone_100.thumbnail_slot_size(),
        zeex_ui::THUMBNAIL_SLOT_BASE_DP
    );
    assert!(phone_50.thumbnail_slot_size() >= zeex_ui::THUMBNAIL_SLOT_MIN_DP);
    assert!(phone_50.thumbnail_slot_size() < phone_100.thumbnail_slot_size());
    assert!(phone_100.thumbnail_slot_size() < phone_200.thumbnail_slot_size());
    assert!(phone_200.thumbnail_slot_size() < phone_300.thumbnail_slot_size());
    assert!(phone_300.thumbnail_slot_size() <= zeex_ui::THUMBNAIL_SLOT_MAX_DP);
    assert!(narrow_100.thumbnail_slot_size() <= 52);

    let image_row = simple_row("photo.jpg", "photo.jpg", false, false);
    let text_row = simple_row("note.txt", "note.txt", false, false);
    let image_geom = phone_100.row_geometry_for_row(0, &image_row);
    let text_geom = phone_100.row_geometry_for_row(0, &text_row);
    assert!(
        image_geom.row_rect.height
            >= image_geom.thumbnail_size + zeex_ui::THUMBNAIL_SLOT_PAD_DP * 2
    );
    assert!(image_geom.row_rect.height > text_geom.row_rect.height);

    let slot = zeex_ui::thumbnail_slot_rect(image_geom.icon_rect, image_geom.thumbnail_size);
    assert!(slot.is_some());
    if let Some(slot) = slot {
        assert!((slot.width - 56.0).abs() < 0.01);
        assert!((slot.height - 56.0).abs() < 0.01);

        let square = zeex_ui::aspect_fit_rect(slot, 400, 400);
        assert!(square.is_some());
        if let Some(r) = square {
            assert!((r.width - 56.0).abs() < 0.01);
            assert!((r.height - 56.0).abs() < 0.01);
        }

        let wide = zeex_ui::aspect_fit_rect(slot, 1600, 900);
        assert!(wide.is_some());
        if let Some(r) = wide {
            assert!((r.width - 56.0).abs() < 0.01);
            assert!((r.height - 31.5).abs() < 0.05);
            assert!(r.y > slot.y && r.y + r.height < slot.y + slot.height);
        }

        let tall = zeex_ui::aspect_fit_rect(slot, 600, 1400);
        assert!(tall.is_some());
        if let Some(r) = tall {
            assert!((r.height - 56.0).abs() < 0.01);
            assert!((r.width - 24.0).abs() < 0.05);
            assert!(r.x > slot.x && r.x + r.width < slot.x + slot.width);
        }

        let banner = zeex_ui::aspect_fit_rect(slot, 4000, 400);
        assert!(banner.is_some());
        if let Some(r) = banner {
            assert!((r.width - 56.0).abs() < 0.01);
            assert!((r.height - 5.6).abs() < 0.05);
        }

        assert!(zeex_ui::aspect_fit_rect(slot, 0, 100).is_none());
        assert!(zeex_ui::aspect_fit_rect(slot, 100, 0).is_none());

        let badge = zeex_ui::thumbnail_badge_rect(slot);
        assert!(badge.is_some());
        if let Some(badge) = badge {
            assert!(badge.x >= slot.x && badge.x + badge.width <= slot.x + slot.width);
            assert!(badge.y >= slot.y && badge.y + badge.height <= slot.y + slot.height);
            let area_ratio = (badge.width * badge.height) / (slot.width * slot.height);
            assert!(area_ratio < 0.20);
            let dx = (badge.x + badge.width * 0.5) - (slot.x + slot.width * 0.5);
            let dy = (badge.y + badge.height * 0.5) - (slot.y + slot.height * 0.5);
            assert!(dx.hypot(dy) >= badge.width * 0.9);
        }
    }

    assert_eq!(zeex_ui::requested_thumbnail_pixels(56, 100), 128);
    assert_eq!(zeex_ui::requested_thumbnail_pixels(56, 263), 160);
    assert_eq!(zeex_ui::requested_thumbnail_pixels(56, 300), 192);
    assert_eq!(zeex_ui::requested_thumbnail_pixels(84, 300), 192);
}
