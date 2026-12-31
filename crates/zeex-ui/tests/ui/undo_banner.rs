use zeex_ui::{UNDO_BANNER_TIMEOUT_MS, is_undo_banner_expired};

#[test]
fn undo_banner_timeout_is_five_seconds_with_inclusive_expiry_boundary() {
    assert_eq!(UNDO_BANNER_TIMEOUT_MS, 5_000);
    assert!(!is_undo_banner_expired(0));
    assert!(!is_undo_banner_expired(1));
    assert!(!is_undo_banner_expired(UNDO_BANNER_TIMEOUT_MS - 1));
    assert!(is_undo_banner_expired(UNDO_BANNER_TIMEOUT_MS));
    assert!(is_undo_banner_expired(UNDO_BANNER_TIMEOUT_MS + 1));
    assert!(is_undo_banner_expired(u64::MAX));
}
