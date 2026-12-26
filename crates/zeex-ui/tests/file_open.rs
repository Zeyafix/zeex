use zeex_ui::{
    FileOpenPreferences, NO_EXTENSION_KEY, SavedFileHandler, WINDOWS_DEFAULT_HANDLER_ID,
    WINDOWS_DEFAULT_HANDLER_LABEL, ZEEX_TEXT_EDITOR_LABEL, detect_mime_type, file_type_key,
    normalize_type_key,
};

#[test]
fn file_type_keys_and_mime_detection_cover_extensions_and_extensionless_names() {
    assert_eq!(file_type_key("spec.MD"), ".md");
    assert_eq!(file_type_key("folder/config.JSON"), ".json");
    assert_eq!(file_type_key("archive.tar.gz"), ".gz");
    assert_eq!(file_type_key("Makefile"), NO_EXTENSION_KEY);
    assert_eq!(file_type_key(".gitignore"), NO_EXTENSION_KEY);
    assert_eq!(normalize_type_key("YAML"), ".yaml");
    assert_eq!(normalize_type_key(".pdf"), ".pdf");

    assert_eq!(detect_mime_type("spec.md"), "text/markdown");
    assert_eq!(detect_mime_type("data.JSON"), "application/json");
    assert_eq!(detect_mime_type("manual.pdf"), "application/pdf");
    assert_eq!(detect_mime_type("clip.mp4"), "video/mp4");
    assert_eq!(detect_mime_type("Makefile"), "application/octet-stream");
}

#[test]
fn file_open_preferences_support_replacement_filtering_and_full_reversibility() {
    let mut prefs = FileOpenPreferences::default();
    assert!(prefs.is_empty());

    prefs.set(".MD", SavedFileHandler::ZeexTextEditor);
    prefs.set(
        "pdf",
        SavedFileHandler::ExternalApp {
            handler_id: WINDOWS_DEFAULT_HANDLER_ID.to_owned(),
            display_name: WINDOWS_DEFAULT_HANDLER_LABEL.to_owned(),
        },
    );
    prefs.set(NO_EXTENSION_KEY, SavedFileHandler::ZeexTextEditor);
    assert_eq!(prefs.len(), 3);
    assert_eq!(
        prefs
            .get_for_file("README.md")
            .map(SavedFileHandler::display_label),
        Some(ZEEX_TEXT_EDITOR_LABEL)
    );
    assert_eq!(
        prefs
            .get_for_file("guide.PDF")
            .map(SavedFileHandler::display_label),
        Some(WINDOWS_DEFAULT_HANDLER_LABEL)
    );
    assert_eq!(
        prefs.get_for_file("Makefile"),
        Some(&SavedFileHandler::ZeexTextEditor)
    );

    prefs.associations.insert(
        String::from("invalid key!"),
        SavedFileHandler::ZeexTextEditor,
    );
    prefs.retain_valid();
    assert_eq!(prefs.len(), 3);

    let encoded = prefs.encode();
    let mut decoded = FileOpenPreferences::decode(&encoded);
    assert_eq!(decoded, prefs);
    assert!(FileOpenPreferences::decode("corrupt payload").is_empty());

    decoded.set(".pdf", SavedFileHandler::ZeexTextEditor);
    assert_eq!(
        decoded.get_for_key(".pdf"),
        Some(&SavedFileHandler::ZeexTextEditor)
    );

    assert!(decoded.remove(".md"));
    assert!(!decoded.remove(".md"));
    assert_eq!(decoded.len(), 2);

    decoded.clear();
    assert!(decoded.is_empty());
    assert_eq!(decoded.list().len(), 0);
}
