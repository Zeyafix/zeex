use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::Command;

use zeex_core::{CoreEvent, ImageFormat, TransportSecurityMode};
use zeex_protocol::PairingChallengeKind;
use zeex_server::auth::PairingClaimOutcome;
use zeex_server::server::PcAccessServer;
use zeex_server::transport::NetworkIdentity;

use crate::support::{TempTestDir, TestResult, data_str, run_cli_json_err, run_cli_json_ok};

fn fixtures_dir() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("missing workspace root")?;
    Ok(root.join("tests/fixtures/images"))
}

fn assert_local_still_format(
    root_arg: &str,
    name: &str,
    expected_fmt: ImageFormat,
    expected_dims: (u32, u32),
    expected_vector: bool,
) -> TestResult {
    let inspected = run_cli_json_ok(&[
        "--json",
        "image-inspect",
        "--local",
        root_arg,
        "--path",
        name,
    ])?;
    let CoreEvent::ImageInspected { metadata, .. } = serde_json::from_value(
        inspected
            .get("data")
            .cloned()
            .ok_or("missing image-inspect data")?,
    )?
    else {
        return Err("expected ImageInspected".into());
    };
    assert_eq!(metadata.format, expected_fmt);
    assert_eq!(
        (metadata.display_width, metadata.display_height),
        expected_dims
    );
    assert!(!metadata.supports_lossless_rotation);
    assert_eq!(metadata.is_vector, expected_vector);

    let preview = run_cli_json_ok(&[
        "--json",
        "image-preview",
        "--local",
        root_arg,
        "--path",
        name,
        "--max-width",
        "240",
        "--max-height",
        "240",
    ])?;
    let CoreEvent::ImagePreviewLoaded { preview, .. } = serde_json::from_value(
        preview
            .get("data")
            .cloned()
            .ok_or("missing image-preview data")?,
    )?
    else {
        return Err("expected ImagePreviewLoaded".into());
    };
    assert_eq!(preview.format, expected_fmt);
    assert_ne!(preview.rgba_bytes.len(), 0);

    let rotate_err = run_cli_json_err(&[
        "--json",
        "image-rotate",
        "--local",
        root_arg,
        "--path",
        name,
        "--direction",
        "right",
    ])?;
    assert_eq!(
        data_str(&rotate_err, "code"),
        Some("unsupported_image_format")
    );
    Ok(())
}

fn assert_local_animation_format(
    root_arg: &str,
    name: &str,
    expected_fmt: ImageFormat,
) -> TestResult {
    let anim_resp = run_cli_json_ok(&[
        "--json",
        "image-animation",
        "--local",
        root_arg,
        "--path",
        name,
        "--max-width",
        "64",
        "--max-height",
        "64",
    ])?;
    let CoreEvent::ImageAnimationLoaded { animation, .. } = serde_json::from_value(
        anim_resp
            .get("data")
            .cloned()
            .ok_or("missing image-animation data")?,
    )?
    else {
        return Err("expected ImageAnimationLoaded".into());
    };
    assert_eq!(animation.format, expected_fmt);
    assert_eq!(animation.frames.len(), 3);
    assert!(!animation.static_fallback);

    let reduced_resp = run_cli_json_ok(&[
        "--json",
        "image-animation",
        "--local",
        root_arg,
        "--path",
        name,
        "--max-width",
        "64",
        "--max-height",
        "64",
        "--reduced-motion",
    ])?;
    let CoreEvent::ImageAnimationLoaded { animation, .. } = serde_json::from_value(
        reduced_resp
            .get("data")
            .cloned()
            .ok_or("missing reduced image-animation data")?,
    )?
    else {
        return Err("expected reduced ImageAnimationLoaded".into());
    };
    assert_eq!(animation.frames.len(), 1);
    assert!(animation.static_fallback);
    Ok(())
}

#[test]
fn cli_local_image_commands_cover_webp_avif_heif_gif_svg_animation_and_errors() -> TestResult {
    let temp = TempTestDir::create("cli-image-formats")?;
    let photos = temp.path().join("photos");
    fs::create_dir_all(&photos)?;

    let src = fixtures_dir()?;
    for name in [
        "valid.webp",
        "oriented.webp",
        "transparent.webp",
        "animated.webp",
        "valid.avif",
        "oriented.avif",
        "transparent.avif",
        "valid.heic",
        "valid.heif",
        "oriented.heic",
        "transparent.heic",
        "valid.gif",
        "transparent.gif",
        "animated.gif",
        "valid.svg",
        "transparent.svg",
    ] {
        fs::copy(src.join(name), photos.join(name))?;
    }
    fs::copy(src.join("valid.avif"), photos.join("wrong.heic"))?;
    fs::write(photos.join("corrupt.heic"), b"not-a-valid-image")?;
    fs::write(
        photos.join("xxe.svg"),
        br#"<!DOCTYPE svg [<!ENTITY x SYSTEM "file:///etc/passwd">]><svg xmlns="http://www.w3.org/2000/svg"/>"#,
    )?;

    let root_arg = temp.path().to_string_lossy().into_owned();
    for (name, expected_fmt, expected_dims, expected_vector) in [
        (
            "photos/valid.webp",
            ImageFormat::Webp,
            (32_u32, 16_u32),
            false,
        ),
        ("photos/oriented.webp", ImageFormat::Webp, (16, 32), false),
        ("photos/valid.avif", ImageFormat::Avif, (32, 16), false),
        ("photos/oriented.avif", ImageFormat::Avif, (16, 32), false),
        ("photos/valid.heic", ImageFormat::Heif, (32, 16), false),
        ("photos/valid.heif", ImageFormat::Heif, (32, 16), false),
        ("photos/oriented.heic", ImageFormat::Heif, (16, 32), false),
        ("photos/valid.gif", ImageFormat::Gif, (32, 16), false),
        ("photos/valid.svg", ImageFormat::Svg, (120, 60), true),
    ] {
        assert_local_still_format(
            &root_arg,
            name,
            expected_fmt,
            expected_dims,
            expected_vector,
        )?;
    }

    for (name, expected_fmt) in [
        ("photos/animated.gif", ImageFormat::Gif),
        ("photos/animated.webp", ImageFormat::Webp),
    ] {
        assert_local_animation_format(&root_arg, name, expected_fmt)?;
    }

    assert_local_still_format(
        &root_arg,
        "photos/wrong.heic",
        ImageFormat::Avif,
        (32, 16),
        false,
    )?;

    let corrupt_err = run_cli_json_err(&[
        "--json",
        "image-inspect",
        "--local",
        &root_arg,
        "--path",
        "photos/corrupt.heic",
    ])?;
    assert_eq!(data_str(&corrupt_err, "code"), Some("invalid_image_data"));

    let xxe_err = run_cli_json_err(&[
        "--json",
        "image-preview",
        "--local",
        &root_arg,
        "--path",
        "photos/xxe.svg",
    ])?;
    assert_eq!(data_str(&xxe_err, "code"), Some("invalid_image_data"));
    Ok(())
}

async fn run_remote_cli_command(
    server: &PcAccessServer,
    server_url: &str,
    fingerprint: &str,
    subcommand: &str,
    extra: &[&str],
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let now = PcAccessServer::now_unix_secs();
    let issued = server
        .with_auth_mut(|auth| {
            let cert_bytes = [0x42_u8; 32];
            let cert_hex = "42".repeat(32);
            let challenge = auth.create_pairing_challenge(
                "127.0.0.1",
                PairingChallengeKind::Qr,
                "Format Parity CLI",
                TransportSecurityMode::Tls,
                None,
                Some(cert_bytes),
                now,
            )?;
            let nonce = challenge.verification_nonce.as_deref().ok_or("no nonce")?;
            auth.approve_pairing_challenge(
                &challenge.challenge_id,
                Some(nonce),
                Some(&cert_hex),
                None,
                Some(cert_bytes),
                now,
            )?;
            match auth.claim_pairing_challenge(
                "127.0.0.1",
                &challenge.challenge_id,
                &challenge.claim_secret,
                now,
            )? {
                PairingClaimOutcome::Approved(issued) => {
                    Ok::<_, Box<dyn std::error::Error>>(issued)
                }
                other => Err(format!("unexpected claim: {other:?}").into()),
            }
        })
        .await?;
    let mut args = vec![
        String::from("--json"),
        subcommand.to_owned(),
        String::from("--server-url"),
        server_url.to_owned(),
        String::from("--token"),
        issued.bearer_token,
        String::from("--tls-fingerprint"),
        fingerprint.to_owned(),
    ];
    for item in extra {
        args.push((*item).to_owned());
    }
    let output = tokio::task::spawn_blocking(move || {
        Command::new(crate::support::cli_binary())
            .args(&args)
            .output()
    })
    .await??;
    assert!(
        output.status.success(),
        "remote cli failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_remote_https_image_commands_support_webp_avif_heif_gif_svg_and_animation() -> TestResult
{
    let state_dir = TempTestDir::create("cli-remote-fmt-state")?;
    let storage_dir = TempTestDir::create("cli-remote-fmt-storage")?;
    let src = fixtures_dir()?;
    for name in [
        "valid.webp",
        "valid.avif",
        "valid.heic",
        "valid.gif",
        "animated.gif",
        "animated.webp",
        "valid.svg",
    ] {
        fs::copy(src.join(name), storage_dir.path().join(name))?;
    }

    let server = PcAccessServer::with_state_and_storage_dir(state_dir.path(), storage_dir.path())?;
    let network = NetworkIdentity::new(
        "wifi:formats",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 9, 20))],
    )?;
    let _ = server.enable_with_ephemeral_port(network).await?;
    let addr = server
        .local_addr()
        .await
        .ok_or("missing bound listener addr")?;
    let fingerprint = server
        .leaf_sha256_fingerprint()
        .await
        .ok_or("missing leaf TLS fingerprint")?;
    let server_url = format!("https://127.0.0.1:{}", addr.port());

    for (name, expected_fmt) in [
        ("valid.webp", ImageFormat::Webp),
        ("valid.avif", ImageFormat::Avif),
        ("valid.heic", ImageFormat::Heif),
        ("valid.gif", ImageFormat::Gif),
        ("valid.svg", ImageFormat::Svg),
    ] {
        let resp = run_remote_cli_command(
            &server,
            &server_url,
            &fingerprint,
            "image-preview",
            &["--path", name, "--max-width", "64", "--max-height", "64"],
        )
        .await?;
        let CoreEvent::ImagePreviewLoaded { preview, .. } =
            serde_json::from_value(resp.get("data").cloned().ok_or("missing data")?)?
        else {
            return Err("expected remote ImagePreviewLoaded".into());
        };
        assert_eq!(preview.format, expected_fmt);
        assert_ne!(preview.rgba_bytes.len(), 0);
    }

    let anim_resp = run_remote_cli_command(
        &server,
        &server_url,
        &fingerprint,
        "image-animation",
        &[
            "--path",
            "animated.webp",
            "--max-width",
            "64",
            "--max-height",
            "64",
        ],
    )
    .await?;
    let CoreEvent::ImageAnimationLoaded { animation, .. } =
        serde_json::from_value(anim_resp.get("data").cloned().ok_or("missing anim data")?)?
    else {
        return Err("expected remote ImageAnimationLoaded".into());
    };
    assert_eq!(animation.format, ImageFormat::Webp);
    assert_eq!(animation.frames.len(), 3);

    let _ = server.disable().await;
    Ok(())
}

#[test]
fn cli_local_image_commands_detect_misnamed_jpg_by_file_bytes() -> TestResult {
    let dir = TempTestDir::create("cli-misnamed-jpg")?;
    let src = fixtures_dir()?;
    fs::copy(src.join("valid.webp"), dir.path().join("misnamed_webp.jpg"))?;
    fs::copy(src.join("valid.gif"), dir.path().join("misnamed_gif.jpg"))?;
    let root_arg = dir.path().to_str().ok_or("non-utf8 temp dir")?.to_owned();

    assert_local_still_format(
        &root_arg,
        "misnamed_webp.jpg",
        ImageFormat::Webp,
        (32, 16),
        false,
    )?;
    assert_local_still_format(
        &root_arg,
        "misnamed_gif.jpg",
        ImageFormat::Gif,
        (32, 16),
        false,
    )?;
    Ok(())
}
