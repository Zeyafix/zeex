#![forbid(unsafe_code)]

use std::any::TypeId;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::time::SystemTime;

use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder, SamplingFactor};
use png::{BitDepth, ColorType as PngColorType, Compression, Encoder as PngEncoder};
use zeex_uniffi::bindgen::{
    BindgenError, KOTLIN_BINDINGS_FILE_NAME, KOTLIN_CORE_CONTRACTS_REL_PATH,
    KOTLIN_PACKAGE_REL_DIR, check_kotlin_bindings, default_repo_root, discover_library_path,
    render_kotlin_bindings, sanitize_kotlin_source, write_kotlin_bindings,
};
use zeex_uniffi::{
    ConflictOperation, ConflictPolicy, ConflictResolution, ContextAction, ContractVersion,
    CoreCommand, CoreEvent, ExifOrientation, ImageChangeEvent, ImageFormat, ImageMetadata,
    ImagePreview, ImageRotationReport, JpegRotationMode, PcAccessTransportSettings, PreviewRequest,
    RotationDirection, SessionId, StorageEntryKind, TabId, TransferEntryOutcome,
    TransportSecurityMode, ZeexCoreRuntime, ZeexError, contract_version,
    default_pc_access_transport_settings, dispatch_core_command,
    validate_pc_access_transport_settings,
};

type TestResult = Result<(), Box<dyn Error>>;

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn create(repo_root: &Path, name: &str) -> Result<Self, Box<dyn Error>> {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let path = repo_root
            .join("temp")
            .join(format!("{name}-{}-{nanos}", process::id()));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn uniffi_reexports_authoritative_core_types_without_duplication() -> TestResult {
    assert_eq!(
        TypeId::of::<ContractVersion>(),
        TypeId::of::<zeex_core::ContractVersion>()
    );
    assert_eq!(
        TypeId::of::<SessionId>(),
        TypeId::of::<zeex_core::SessionId>()
    );
    assert_eq!(TypeId::of::<TabId>(), TypeId::of::<zeex_core::TabId>());
    assert_eq!(
        TypeId::of::<StorageEntryKind>(),
        TypeId::of::<zeex_core::StorageEntryKind>()
    );
    assert_eq!(
        TypeId::of::<ConflictPolicy>(),
        TypeId::of::<zeex_core::ConflictPolicy>()
    );
    assert_eq!(
        TypeId::of::<ConflictResolution>(),
        TypeId::of::<zeex_core::ConflictResolution>()
    );
    assert_eq!(
        TypeId::of::<TransportSecurityMode>(),
        TypeId::of::<zeex_core::TransportSecurityMode>()
    );
    assert_eq!(
        TypeId::of::<PcAccessTransportSettings>(),
        TypeId::of::<zeex_core::PcAccessTransportSettings>()
    );
    assert_eq!(
        TypeId::of::<ContextAction>(),
        TypeId::of::<zeex_core::ContextAction>()
    );
    assert_eq!(
        TypeId::of::<ZeexError>(),
        TypeId::of::<zeex_core::ZeexError>()
    );
    assert_eq!(
        TypeId::of::<CoreCommand>(),
        TypeId::of::<zeex_core::CoreCommand>()
    );
    assert_eq!(
        TypeId::of::<CoreEvent>(),
        TypeId::of::<zeex_core::CoreEvent>()
    );
    assert_eq!(
        TypeId::of::<ImageFormat>(),
        TypeId::of::<zeex_core::ImageFormat>()
    );
    assert_eq!(
        TypeId::of::<RotationDirection>(),
        TypeId::of::<zeex_core::RotationDirection>()
    );
    assert_eq!(
        TypeId::of::<ExifOrientation>(),
        TypeId::of::<zeex_core::ExifOrientation>()
    );
    assert_eq!(
        TypeId::of::<JpegRotationMode>(),
        TypeId::of::<zeex_core::JpegRotationMode>()
    );
    assert_eq!(
        TypeId::of::<PreviewRequest>(),
        TypeId::of::<zeex_core::PreviewRequest>()
    );
    assert_eq!(
        TypeId::of::<ImageMetadata>(),
        TypeId::of::<zeex_core::ImageMetadata>()
    );
    assert_eq!(
        TypeId::of::<ImagePreview>(),
        TypeId::of::<zeex_core::ImagePreview>()
    );
    assert_eq!(
        TypeId::of::<ImageChangeEvent>(),
        TypeId::of::<zeex_core::ImageChangeEvent>()
    );
    assert_eq!(
        TypeId::of::<ImageRotationReport>(),
        TypeId::of::<zeex_core::ImageRotationReport>()
    );

    let uniffi_lib_rs = fs::read_to_string(
        default_repo_root()
            .join("crates")
            .join("zeex-uniffi")
            .join("src")
            .join("lib.rs"),
    )?;
    assert!(!uniffi_lib_rs.contains("pub struct "));
    assert!(!uniffi_lib_rs.contains("pub enum "));
    assert!(!uniffi_lib_rs.contains("impl From<"));
    assert!(!uniffi_lib_rs.contains("impl TryFrom<"));
    Ok(())
}

#[test]
fn uniffi_entrypoints_mirror_core_behavior() -> TestResult {
    let version = contract_version();
    assert_eq!(version, zeex_core::ContractVersion::current());

    let defaults = default_pc_access_transport_settings();
    assert_eq!(defaults.security_mode, TransportSecurityMode::Tls);
    assert!(defaults.auto_reset_http_to_tls_on_disable);
    assert!(defaults.auto_reset_http_to_tls_on_network_change);
    validate_pc_access_transport_settings(&defaults)?;

    let invalid = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("192.168.1.5"),
        port: 8080,
        allow_http_override_acknowledged: false,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    assert!(matches!(
        validate_pc_access_transport_settings(&invalid),
        Err(ZeexError::TransportSecurityViolation { .. })
    ));

    let session_id = SessionId::new("android-session")?;
    let opened = dispatch_core_command(CoreCommand::OpenTab {
        session_id: session_id.clone(),
        path: String::from("/storage/emulated/0"),
    })?;
    let CoreEvent::TabOpened { tab_id, .. } = opened else {
        return Err("expected TabOpened event".into());
    };
    let closed = dispatch_core_command(CoreCommand::CloseTab { session_id, tab_id })?;
    assert!(matches!(closed, CoreEvent::TabClosed { .. }));
    Ok(())
}

#[test]
fn uniffi_core_runtime_executes_conflict_aware_copy_trash_and_restore() -> TestResult {
    let root = default_repo_root();
    let temp = TempTestDir::create(&root, "zeex-uniffi-runtime")?;
    let storage_root = temp.path().to_string_lossy().into_owned();
    let runtime = ZeexCoreRuntime::open(storage_root)?;
    let session_id = SessionId::new("android-ffi")?;

    runtime.execute(CoreCommand::CreateDirectory {
        session_id: session_id.clone(),
        path: String::from("src"),
    })?;
    runtime.execute(CoreCommand::CreateDirectory {
        session_id: session_id.clone(),
        path: String::from("dst"),
    })?;
    fs::write(temp.path().join("src").join("doc.txt"), b"v2-from-android")?;
    fs::write(temp.path().join("dst").join("doc.txt"), b"v1-original")?;

    let paused = runtime.execute(CoreCommand::CopyEntries {
        session_id: session_id.clone(),
        sources: vec![String::from("src/doc.txt")],
        destination_dir: String::from("dst"),
        conflict_resolution: None,
    })?;
    let CoreEvent::ConflictRequired {
        conflict_id,
        prompt,
        ..
    } = paused
    else {
        return Err("expected ConflictRequired from ZeexCoreRuntime".into());
    };
    assert_eq!(prompt.operation, ConflictOperation::Copy);
    assert_eq!(prompt.destination_relative_path, "dst/doc.txt");

    let resolved = runtime.execute(CoreCommand::ResolveConflict {
        session_id: session_id.clone(),
        conflict_id,
        resolution: ConflictResolution {
            policy: ConflictPolicy::Overwrite,
            apply_to_all: false,
        },
    })?;
    let CoreEvent::TransferCompleted { entries, .. } = resolved else {
        return Err("expected TransferCompleted after ResolveConflict".into());
    };
    let Some(TransferEntryOutcome::Copied {
        overwritten_trash_item_id: Some(replaced_id),
        ..
    }) = entries.first()
    else {
        return Err("expected Copied outcome with overwritten trash id".into());
    };
    assert_eq!(
        fs::read(temp.path().join("dst").join("doc.txt"))?,
        b"v2-from-android"
    );

    let restored = runtime.execute(CoreCommand::RestoreFromTrash {
        session_id,
        item_ids: vec![replaced_id.clone()],
        conflict_resolution: Some(ConflictResolution {
            policy: ConflictPolicy::Overwrite,
            apply_to_all: false,
        }),
    })?;
    assert!(matches!(restored, CoreEvent::TrashRestored { .. }));
    assert_eq!(
        fs::read(temp.path().join("dst").join("doc.txt"))?,
        b"v1-original"
    );
    Ok(())
}

#[test]
fn kotlin_sanitizer_strips_comments_and_keeps_string_literals() -> TestResult {
    let sample = concat!(
        "// header comment\n",
        "/* outer /* nested */ comment */\n",
        "val url = \"https://example.com/a//b\"\n",
        "val msg = \"something is very wrong!!\"\n",
        "val raw = \"\"\"https://raw//path /* keep */ !!\"\"\"\n",
        "val buf = rbuf.asByteBuffer()!!\n",
    );

    let sanitized = sanitize_kotlin_source(sample)?;
    assert!(sanitized.contains("val url = \"https://example.com/a//b\""));
    assert!(sanitized.contains("val msg = \"something is very wrong!!\""));
    assert!(sanitized.contains("val raw = \"\"\"https://raw//path /* keep */ !!\"\"\""));
    assert!(sanitized.contains("val buf = checkNotNull(rbuf.asByteBuffer())"));
    assert!(!sanitized.contains("header comment"));
    assert!(!sanitized.contains("nested"));

    let unreplaced_bang = "val broken = unknownValue!!\n";
    assert!(matches!(
        sanitize_kotlin_source(unreplaced_bang),
        Err(BindgenError::ForbiddenKotlinToken { token: "!!", .. })
    ));
    Ok(())
}

#[test]
fn generated_kotlin_bindings_reflect_authoritative_core_contracts() -> TestResult {
    let root = default_repo_root();
    let library = discover_library_path(&root)?;
    let rendered = render_kotlin_bindings(&root, &library)?;

    let core_kt = rendered
        .get(KOTLIN_CORE_CONTRACTS_REL_PATH)
        .ok_or("missing generated zeex_core.kt")?;
    assert!(core_kt.contains("package com.zeex.core.uniffi.contracts"));
    assert!(core_kt.contains("data class ContractVersion"));
    assert!(core_kt.contains("data class PcAccessTransportSettings"));
    assert!(core_kt.contains("sealed class CoreCommand"));
    assert!(core_kt.contains("sealed class CoreEvent"));
    assert!(core_kt.contains("sealed class ZeexException"));
    assert!(core_kt.contains("enum class ImageFormat"));
    assert!(core_kt.contains("enum class RotationDirection"));
    assert!(core_kt.contains("data class ImagePreview"));
    assert!(core_kt.contains("data class ImageRotationReport"));
    assert!(core_kt.contains("data class LoadImagePreview"));
    assert!(core_kt.contains("data class RotateImage"));
    assert!(core_kt.contains("data class ImagePreviewLoaded"));
    assert!(core_kt.contains("data class ImageRotated"));
    assert!(core_kt.contains("public typealias SessionId = kotlin.String"));
    assert!(core_kt.contains("public typealias TabId = kotlin.String"));

    let uniffi_kt = rendered
        .get(KOTLIN_BINDINGS_FILE_NAME)
        .ok_or("missing generated zeex_uniffi.kt")?;
    assert!(uniffi_kt.contains("package com.zeex.core.uniffi"));
    assert!(uniffi_kt.contains("import com.zeex.core.uniffi.contracts.ContractVersion"));
    assert!(uniffi_kt.contains("import com.zeex.core.uniffi.contracts.CoreCommand"));
    assert!(uniffi_kt.contains("import com.zeex.core.uniffi.contracts.CoreEvent"));
    assert!(uniffi_kt.contains("open class ZeexCoreRuntime"));
    assert!(!uniffi_kt.contains("data class ContractVersion"));
    assert!(!uniffi_kt.contains("sealed class CoreCommand"));
    Ok(())
}

#[test]
fn generated_kotlin_bindings_have_no_drift() -> TestResult {
    let root = default_repo_root();
    let library = discover_library_path(&root)?;
    check_kotlin_bindings(&root, &library)?;
    Ok(())
}

#[test]
fn kotlin_drift_check_fails_when_core_or_uniffi_bindings_are_modified() -> TestResult {
    let root = default_repo_root();
    let library = discover_library_path(&root)?;
    let temp_root = TempTestDir::create(&root, "zeex-uniffi-drift")?;

    write_kotlin_bindings(temp_root.path(), &library)?;
    check_kotlin_bindings(temp_root.path(), &library)?;

    let core_file = temp_root
        .path()
        .join(KOTLIN_PACKAGE_REL_DIR)
        .join(KOTLIN_CORE_CONTRACTS_REL_PATH);
    fs::write(&core_file, "package com.zeex.core.uniffi.contracts\n")?;
    let core_drift = check_kotlin_bindings(temp_root.path(), &library);
    assert!(matches!(
        core_drift,
        Err(BindgenError::DriftDetected { .. })
    ));

    write_kotlin_bindings(temp_root.path(), &library)?;
    let uniffi_file = temp_root
        .path()
        .join(KOTLIN_PACKAGE_REL_DIR)
        .join(KOTLIN_BINDINGS_FILE_NAME);
    fs::write(&uniffi_file, "package com.zeex.core.uniffi\n")?;
    let uniffi_drift = check_kotlin_bindings(temp_root.path(), &library);
    assert!(matches!(
        uniffi_drift,
        Err(BindgenError::DriftDetected { .. })
    ));

    write_kotlin_bindings(temp_root.path(), &library)?;
    let stale_file = temp_root
        .path()
        .join(KOTLIN_PACKAGE_REL_DIR)
        .join("stale.kt");
    fs::write(&stale_file, "package com.zeex.core.uniffi\n")?;
    let stale_drift = check_kotlin_bindings(temp_root.path(), &library);
    assert!(matches!(
        stale_drift,
        Err(BindgenError::DriftDetected { .. })
    ));
    Ok(())
}

fn build_uniffi_test_jpeg(width: u16, height: u16) -> Result<Vec<u8>, Box<dyn Error>> {
    let w = usize::from(width);
    let h = usize::from(height);
    let mut pixels = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        for col in 0..w {
            let color = match (row < h / 2, col < w / 2) {
                (true, true) => [210_u8, 40, 40],
                (true, false) => [40_u8, 210, 40],
                (false, true) => [40_u8, 40, 210],
                (false, false) => [220_u8, 210, 50],
            };
            pixels.extend_from_slice(&color);
        }
    }
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new(&mut out, 88);
    encoder.set_sampling_factor(SamplingFactor::F_1_1);
    encoder.encode(&pixels, width, height, JpegColorType::Rgb)?;
    Ok(out)
}

fn build_uniffi_test_png(width: u32, height: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let pixel_width = usize::try_from(width)?;
    let pixel_height = usize::try_from(height)?;
    let mut pixels = Vec::with_capacity(pixel_width * pixel_height * 4);
    for row in 0..pixel_height {
        for col in 0..pixel_width {
            let red = u8::try_from((col * 11 + row * 7) % 256)?;
            let green = u8::try_from((row * 9 + col * 5 + 31) % 256)?;
            let blue = u8::try_from((col * 3 + row * 13 + 73) % 256)?;
            pixels.extend_from_slice(&[red, green, blue, 255]);
        }
    }
    let mut out = Vec::new();
    {
        let mut encoder = PngEncoder::new(&mut out, width, height);
        encoder.set_color(PngColorType::Rgba);
        encoder.set_depth(BitDepth::Eight);
        encoder.set_compression(Compression::Fast);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&pixels)?;
    }
    Ok(out)
}

fn verify_uniffi_png_and_image_errors(runtime: &ZeexCoreRuntime, viewer: SessionId) -> TestResult {
    let CoreEvent::ImageRotated {
        report: png_report, ..
    } = runtime.execute(CoreCommand::RotateImage {
        session_id: viewer.clone(),
        path: String::from("icon.png"),
        direction: RotationDirection::Left90,
    })?
    else {
        return Err("expected PNG ImageRotated".into());
    };
    assert_eq!(png_report.format, ImageFormat::Png);
    assert_eq!((png_report.width, png_report.height), (16, 32));

    assert!(matches!(
        runtime.execute(CoreCommand::InspectImage {
            session_id: viewer.clone(),
            path: String::from("notes.txt"),
        }),
        Err(ZeexError::UnsupportedImageFormat { .. })
    ));
    assert!(matches!(
        runtime.execute(CoreCommand::LoadImagePreview {
            session_id: viewer,
            path: String::from("broken.png"),
            request: PreviewRequest::new(32, 32),
        }),
        Err(ZeexError::InvalidImageData { .. })
    ));
    Ok(())
}

fn verify_uniffi_reverse_jpeg_png_and_errors(
    runtime: &ZeexCoreRuntime,
    viewer: SessionId,
    initial_rgba_bytes: &[u8],
) -> TestResult {
    let CoreEvent::ImageRotated {
        report: back_report,
        ..
    } = runtime.execute(CoreCommand::RotateImage {
        session_id: viewer.clone(),
        path: String::from("photo.jpg"),
        direction: RotationDirection::Left90,
    })?
    else {
        return Err("expected reverse ImageRotated".into());
    };
    assert_eq!((back_report.width, back_report.height), (64, 32));

    let CoreEvent::ImagePreviewLoaded {
        preview: restored_preview,
        ..
    } = runtime.execute(CoreCommand::LoadImagePreview {
        session_id: viewer.clone(),
        path: String::from("photo.jpg"),
        request: PreviewRequest::new(32, 32),
    })?
    else {
        return Err("expected restored ImagePreviewLoaded".into());
    };
    assert_eq!(restored_preview.rgba_bytes, initial_rgba_bytes);
    verify_uniffi_png_and_image_errors(runtime, viewer)
}

#[test]
fn uniffi_core_runtime_executes_image_preview_cache_and_reversible_rotation() -> TestResult {
    let root = default_repo_root();
    let temp = TempTestDir::create(&root, "zeex-uniffi-image")?;
    let storage_root = temp.path().to_string_lossy().into_owned();
    let runtime = ZeexCoreRuntime::open(storage_root)?;
    let viewer = SessionId::new("android-viewer")?;
    let secondary = SessionId::new("android-secondary")?;

    fs::write(
        temp.path().join("photo.jpg"),
        build_uniffi_test_jpeg(64, 32)?,
    )?;
    fs::write(temp.path().join("icon.png"), build_uniffi_test_png(32, 16)?)?;
    fs::write(temp.path().join("notes.txt"), b"not an image")?;
    fs::write(temp.path().join("broken.png"), b"\x89PNG\r\n\x1a\nbroken")?;

    let CoreEvent::ImageInspected { metadata, .. } =
        runtime.execute(CoreCommand::InspectImage {
            session_id: viewer.clone(),
            path: String::from("photo.jpg"),
        })?
    else {
        return Err("expected ImageInspected from ZeexCoreRuntime".into());
    };
    assert_eq!(metadata.format, ImageFormat::Jpeg);
    assert_eq!((metadata.display_width, metadata.display_height), (64, 32));

    let CoreEvent::ImagePreviewLoaded {
        preview: initial_preview,
        cache_hit: first_hit,
        ..
    } = runtime.execute(CoreCommand::LoadImagePreview {
        session_id: viewer.clone(),
        path: String::from("photo.jpg"),
        request: PreviewRequest::new(32, 32),
    })?
    else {
        return Err("expected ImagePreviewLoaded".into());
    };
    assert!(!first_hit);
    assert_eq!((initial_preview.width, initial_preview.height), (32, 16));

    let CoreEvent::ImagePreviewLoaded {
        preview: cached_preview,
        cache_hit: second_hit,
        ..
    } = runtime.execute(CoreCommand::LoadImagePreview {
        session_id: secondary.clone(),
        path: String::from("photo.jpg"),
        request: PreviewRequest::new(32, 32),
    })?
    else {
        return Err("expected cached ImagePreviewLoaded".into());
    };
    assert!(second_hit);
    assert_eq!(cached_preview, initial_preview);

    let CoreEvent::ImageRotated { report, .. } = runtime.execute(CoreCommand::RotateImage {
        session_id: viewer.clone(),
        path: String::from("photo.jpg"),
        direction: RotationDirection::Right90,
    })?
    else {
        return Err("expected ImageRotated".into());
    };
    assert_eq!(
        report.jpeg_rotation_mode,
        Some(JpegRotationMode::LosslessDct)
    );
    assert_eq!((report.width, report.height), (32, 64));
    assert_eq!(report.invalidated_cache_entries, 1);

    let CoreEvent::ImagePreviewLoaded {
        preview: rotated_preview,
        cache_hit: after_rotate_hit,
        ..
    } = runtime.execute(CoreCommand::LoadImagePreview {
        session_id: secondary,
        path: String::from("photo.jpg"),
        request: PreviewRequest::new(32, 32),
    })?
    else {
        return Err("expected refreshed ImagePreviewLoaded".into());
    };
    assert!(!after_rotate_hit);
    assert_eq!((rotated_preview.width, rotated_preview.height), (16, 32));
    verify_uniffi_reverse_jpeg_png_and_errors(&runtime, viewer, &initial_preview.rgba_bytes)
}
