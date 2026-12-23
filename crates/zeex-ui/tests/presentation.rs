#![forbid(unsafe_code)]

use zeex_core::{MAX_DIRECTORY_ROWS, SessionAction};
use zeex_ui::{Palette, ROW_STYLE, Row, Viewport};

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
    for palette in [Palette::LIGHT, Palette::DARK] {
        for background in [palette.surface, palette.selected] {
            for foreground in [palette.ink, palette.folder, palette.action, palette.muted] {
                let a = luminance(background);
                let b = luminance(foreground);
                let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                assert!(ratio >= if foreground == palette.muted { 3. } else { 4.5 });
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
