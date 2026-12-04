#![forbid(unsafe_code)]

use std::any::TypeId;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::time::SystemTime;

use zeex_uniffi::bindgen::{
    BindgenError, KOTLIN_BINDINGS_FILE_NAME, KOTLIN_CORE_CONTRACTS_REL_PATH,
    KOTLIN_PACKAGE_REL_DIR, check_kotlin_bindings, default_repo_root, discover_library_path,
    render_kotlin_bindings, sanitize_kotlin_source, write_kotlin_bindings,
};
use zeex_uniffi::{
    ConflictOperation, ConflictPolicy, ConflictResolution, ContextAction, ContractVersion,
    CoreCommand, CoreEvent, PcAccessTransportSettings, SessionId, StorageEntryKind, TabId,
    TransferEntryOutcome, TransportSecurityMode, ZeexCoreRuntime, ZeexError, contract_version,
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
