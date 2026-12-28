#![forbid(unsafe_code)]

use zeex_core::StorageEntryKind;
use zeex_ui::rename_selection_range;

#[test]
fn rename_selection_range_selects_stem_for_regular_and_multi_dot_files() {
    assert_eq!(
        rename_selection_range("photo.jpg", StorageEntryKind::File),
        (0, 5)
    );
    assert_eq!(
        rename_selection_range("archive.tar.gz", StorageEntryKind::File),
        (0, 11)
    );
    assert_eq!(
        rename_selection_range(".env.local", StorageEntryKind::File),
        (0, 4)
    );
    assert_eq!(
        rename_selection_range("a..txt", StorageEntryKind::File),
        (0, 2)
    );
}

#[test]
fn rename_selection_range_selects_full_name_for_folders_dotfiles_no_ext_and_trailing_dot() {
    assert_eq!(
        rename_selection_range("Release v0.2.0", StorageEntryKind::Directory),
        (0, 14)
    );
    assert_eq!(
        rename_selection_range(".git", StorageEntryKind::Directory),
        (0, 4)
    );
    assert_eq!(
        rename_selection_range("README", StorageEntryKind::File),
        (0, 6)
    );
    assert_eq!(
        rename_selection_range(".gitignore", StorageEntryKind::File),
        (0, 10)
    );
    assert_eq!(
        rename_selection_range("draft.", StorageEntryKind::File),
        (0, 6)
    );
    assert_eq!(
        rename_selection_range("..hidden", StorageEntryKind::File),
        (0, 8)
    );
    assert_eq!(rename_selection_range("..", StorageEntryKind::File), (0, 2));
    assert_eq!(rename_selection_range("", StorageEntryKind::File), (0, 0));
    assert_eq!(
        rename_selection_range("", StorageEntryKind::Directory),
        (0, 0)
    );
}

#[test]
fn rename_selection_range_counts_utf16_code_units_for_unicode_and_emoji_names() {
    assert_eq!(
        rename_selection_range("фото.png", StorageEntryKind::File),
        (0, 4)
    );
    assert_eq!(
        rename_selection_range("документ.tar.gz", StorageEntryKind::File),
        (0, 12)
    );
    assert_eq!(
        rename_selection_range("🎉photo.png", StorageEntryKind::File),
        (0, 7)
    );
    assert_eq!(
        rename_selection_range("фото_🎉.png", StorageEntryKind::File),
        (0, 7)
    );
    assert_eq!(
        rename_selection_range("🎉.png", StorageEntryKind::File),
        (0, 2)
    );
    assert_eq!(rename_selection_range("🎉", StorageEntryKind::File), (0, 2));
    assert_eq!(
        rename_selection_range("a.🎉", StorageEntryKind::File),
        (0, 1)
    );
    assert_eq!(
        rename_selection_range("🎉.v1.0", StorageEntryKind::Directory),
        (0, 7)
    );
}
