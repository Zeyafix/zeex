use serde_json::json;
use zeex_core::{
    ChangelogSectionKind, SemVer, UpdateError, UpdatePlatform, UpdateStatus, VersionComparison,
    classify_conventional_subject, compare_versions, format_asset_size, format_release_date,
    format_structured_release_notes, parse_changelog, parse_github_release_json,
    parse_sha256_checksum, validate_update_url, verify_sha256_hex,
};

#[test]
fn semver_parsing_comparison_and_prerelease_channel_boundary()
-> Result<(), Box<dyn std::error::Error>> {
    let v010 = SemVer::parse("0.1.0")?;
    let v020 = SemVer::parse("v0.2.0")?;
    let v020_nightly = SemVer::parse("v0.2.0-nightly.1")?;
    let v020_rc2 = SemVer::parse("0.2.0-rc.2+build.9")?;
    let v020_rc10 = SemVer::parse("0.2.0-rc.10")?;

    assert_eq!(compare_versions(&v010, &v020), VersionComparison::Upgrade);
    assert_eq!(compare_versions(&v020, &v020), VersionComparison::Same);
    assert_eq!(compare_versions(&v020, &v010), VersionComparison::Downgrade);
    assert_eq!(
        compare_versions(&v010, &v020_nightly),
        VersionComparison::PrereleaseSkipped
    );
    assert_eq!(
        compare_versions(&v020_rc2, &v020_rc10),
        VersionComparison::Upgrade
    );
    assert_eq!(
        compare_versions(&v020_rc10, &v020),
        VersionComparison::Upgrade
    );

    for bad in [
        "", "0.1", "0.1.0.1", "01.2.3", "v1.2.x", "1.2.3-", "1.2.3-01",
    ] {
        assert!(SemVer::parse(bad).is_err(), "expected invalid: {bad}");
    }
    Ok(())
}

#[test]
fn structured_changelog_parses_sections_and_falls_back_gracefully() {
    let notes = format_structured_release_notes(
        &[String::from("Keep edits when switching tabs")],
        &[String::from("In-app updates with checksum verification")],
        &[String::from("Streamline Android navigation chrome")],
        &[String::from("Legacy web browser interface")],
    );
    let parsed = parse_changelog(&notes);
    assert!(parsed.is_structured());
    assert_eq!(parsed.sections.len(), 4);
    assert_eq!(
        parsed.sections.first().map(|s| s.kind),
        Some(ChangelogSectionKind::Fixed)
    );
    assert_eq!(
        parsed.sections.get(1).map(|s| s.kind),
        Some(ChangelogSectionKind::Added)
    );
    assert_eq!(
        parsed.sections.get(2).map(|s| s.kind),
        Some(ChangelogSectionKind::Changed)
    );
    assert_eq!(
        parsed.sections.get(3).map(|s| s.kind),
        Some(ChangelogSectionKind::Removed)
    );
    let plain = parsed.render_plain();
    assert!(plain.contains("Fixed\n• Keep edits when switching tabs"));
    assert!(plain.contains("Removed\n• Legacy web browser interface"));

    let freeform = parse_changelog("Minor maintenance release.\n- Faster startup on Android.\n");
    assert!(!freeform.is_structured());
    assert_eq!(freeform.fallback_notes.len(), 2);
    assert!(
        freeform
            .render_plain()
            .contains("Minor maintenance release.")
    );

    assert_eq!(
        classify_conventional_subject("fix(editor): keep cursor on rotate (#168)"),
        Some((
            ChangelogSectionKind::Fixed,
            String::from("Keep cursor on rotate")
        ))
    );
    assert_eq!(
        classify_conventional_subject("feat(update): add in-app updates (#171)"),
        Some((
            ChangelogSectionKind::Added,
            String::from("Add in-app updates")
        ))
    );
    assert_eq!(
        classify_conventional_subject("refactor(ui): remove old sidebar (#12)"),
        Some((
            ChangelogSectionKind::Removed,
            String::from("Remove old sidebar")
        ))
    );
    assert!(classify_conventional_subject("Merge pull request #99 from main").is_none());
}

#[test]
fn github_release_parser_enforces_https_platform_assets_downgrade_and_checksums() {
    let payload = json!({
        "tag_name": "v0.2.0",
        "draft": false,
        "prerelease": false,
        "published_at": "2026-12-26T15:00:00Z",
        "html_url": "https://github.com/Zeyafix/zeex/releases/tag/v0.2.0",
        "body": "## Fixed\n- Prevent tab loss on restart\n\n## Added\n- In-app updates\n",
        "assets": [
            {
                "name": "ZeEx-0.2.0-windows-x64.exe",
                "browser_download_url": "https://github.com/Zeyafix/zeex/releases/download/v0.2.0/ZeEx-0.2.0-windows-x64.exe",
                "size": 8_388_608_u64
            },
            {
                "name": "ZeEx-0.2.0-windows-x64.exe.sha256",
                "browser_download_url": "https://github.com/Zeyafix/zeex/releases/download/v0.2.0/ZeEx-0.2.0-windows-x64.exe.sha256",
                "size": 96_u64
            },
            {
                "name": "ZeEx-0.2.0-android-arm.apk",
                "browser_download_url": "https://github.com/Zeyafix/zeex/releases/download/v0.2.0/ZeEx-0.2.0-android-arm.apk",
                "size": 12_582_912_u64
            },
            {
                "name": "ZeEx-0.2.0-android-arm.apk.sha256",
                "browser_download_url": "https://github.com/Zeyafix/zeex/releases/download/v0.2.0/ZeEx-0.2.0-android-arm.apk.sha256",
                "size": 96_u64
            }
        ]
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();

    let win = parse_github_release_json(&bytes, "0.1.0", UpdatePlatform::WindowsX64, false);
    assert!(win.is_ok());
    if let Ok(report) = win {
        assert_eq!(report.status, UpdateStatus::UpdateAvailable);
        let rel = report.release;
        assert!(rel.is_some());
        if let Some(rel) = rel {
            assert_eq!(rel.version, "0.2.0");
            assert_eq!(rel.asset.name, "ZeEx-0.2.0-windows-x64.exe");
            assert_eq!(format_asset_size(rel.asset.size_bytes), "8.0 MB");
            assert_eq!(
                format_release_date(rel.published_at.as_deref()),
                "2026-12-26"
            );
            assert_eq!(rel.changelog.sections.len(), 2);
        }
    }

    let same = parse_github_release_json(&bytes, "0.2.0", UpdatePlatform::AndroidArm, false);
    assert!(matches!(
        same,
        Ok(report) if report.status == UpdateStatus::UpToDate && report.release.is_none()
    ));

    let down = parse_github_release_json(&bytes, "0.3.0", UpdatePlatform::AndroidArm, false);
    assert!(matches!(
        down,
        Ok(report) if report.status == UpdateStatus::DowngradeBlocked && report.release.is_none()
    ));

    assert!(
        validate_update_url(
            "https://api.github.com/repos/Zeyafix/zeex/releases/latest",
            false
        )
        .is_ok()
    );
    assert!(validate_update_url("http://example.com/ZeEx.exe", false).is_err());
    assert!(validate_update_url("http://127.0.0.1:8080/release.json", false).is_err());
    assert!(validate_update_url("http://127.0.0.1:8080/release.json", true).is_ok());

    let valid_hash = "a".repeat(64);
    let sha_file = format!("{valid_hash}  ZeEx-0.2.0-windows-x64.exe\n");
    assert_eq!(
        parse_sha256_checksum(&sha_file, "ZeEx-0.2.0-windows-x64.exe"),
        Ok(valid_hash.clone())
    );
    assert!(parse_sha256_checksum(&sha_file, "other.exe").is_err());
    assert!(verify_sha256_hex(&valid_hash, &valid_hash.to_uppercase()).is_ok());
    assert!(matches!(
        verify_sha256_hex(&"b".repeat(64), &valid_hash),
        Err(UpdateError::ChecksumMismatch { .. })
    ));
}
