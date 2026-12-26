use serde_json::{Value, json};
use zeex_core::{
    UpdatePlatform, ZeexError, parse_github_release_json, parse_sha256_checksum, verify_sha256_hex,
};

fn internal(detail: &str) -> ZeexError {
    ZeexError::Internal {
        detail: detail.to_owned(),
    }
}

pub(crate) fn evaluate_update_release(
    current_version: &str,
    release_json: &str,
    allow_local_http: bool,
) -> Result<Value, ZeexError> {
    let report = parse_github_release_json(
        release_json.as_bytes(),
        current_version,
        UpdatePlatform::AndroidArm,
        allow_local_http,
    )
    .map_err(|err| internal(&err.to_string()))?;
    serde_json::to_value(report).map_err(|err| internal(&err.to_string()))
}

pub(crate) fn verify_update_checksum(
    sha256_text: &str,
    expected_filename: &str,
    actual_sha256: &str,
) -> Result<Value, ZeexError> {
    let expected = parse_sha256_checksum(sha256_text, expected_filename)
        .map_err(|err| internal(&err.to_string()))?;
    verify_sha256_hex(actual_sha256, &expected).map_err(|err| internal(&err.to_string()))?;
    Ok(json!({ "ok": true, "sha256": expected }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_update_bridge_evaluates_releases_and_verifies_sha256() {
        let release = json!({
            "tag_name": "v0.2.0",
            "draft": false,
            "prerelease": false,
            "published_at": "2026-12-26T16:00:00Z",
            "body": "## Fixed\n- Restore tabs across restarts\n\n## Added\n- In-app updates\n",
            "assets": [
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
        })
        .to_string();

        let report = evaluate_update_release("0.1.0", &release, false);
        assert!(report.is_ok());
        if let Ok(val) = report {
            assert_eq!(
                val.get("status").and_then(Value::as_str),
                Some("update_available")
            );
            assert_eq!(
                val.pointer("/release/asset/name").and_then(Value::as_str),
                Some("ZeEx-0.2.0-android-arm.apk")
            );
        }

        let digest = "c".repeat(64);
        let sha_file = format!("{digest}  ZeEx-0.2.0-android-arm.apk\n");
        let ok = verify_update_checksum(&sha_file, "ZeEx-0.2.0-android-arm.apk", &digest);
        assert!(ok.is_ok());

        let bad = verify_update_checksum(&sha_file, "ZeEx-0.2.0-android-arm.apk", &"d".repeat(64));
        assert!(bad.is_err());
    }
}
