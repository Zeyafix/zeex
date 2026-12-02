use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{LintError, check_repository};

fn npm_program() -> &'static str {
    if cfg!(windows) { "npm.cmd" } else { "npm" }
}

fn gradle_program(android_dir: &Path) -> PathBuf {
    if cfg!(windows) {
        android_dir.join("gradlew.bat")
    } else {
        android_dir.join("gradlew")
    }
}

fn discover_fallback_java_home() -> Option<PathBuf> {
    if env::var_os("JAVA_HOME").is_some() {
        return None;
    }

    let mut candidates = Vec::new();
    if let Some(local_app_data) = env::var_os("LOCALAPPDATA") {
        let base = PathBuf::from(local_app_data);
        candidates.push(
            base.join("Programs")
                .join("Android")
                .join("android-studio")
                .join("jbr"),
        );
        candidates.push(base.join("Programs").join("Android Studio").join("jbr"));
    }
    if let Some(program_files) = env::var_os("ProgramFiles") {
        candidates.push(
            PathBuf::from(program_files)
                .join("Android")
                .join("Android Studio")
                .join("jbr"),
        );
    }

    candidates
        .into_iter()
        .find(|candidate| candidate.join("bin").exists())
}

fn discover_fallback_android_home() -> Option<PathBuf> {
    if env::var_os("ANDROID_HOME").is_some() || env::var_os("ANDROID_SDK_ROOT").is_some() {
        return None;
    }

    if let Some(local_app_data) = env::var_os("LOCALAPPDATA") {
        let sdk = PathBuf::from(local_app_data).join("Android").join("Sdk");
        if sdk.exists() {
            return Some(sdk);
        }
    }
    None
}

fn prepend_path_dir(dir: &Path) -> OsString {
    let mut paths = vec![dir.to_path_buf()];
    if let Some(existing) = env::var_os("PATH") {
        paths.extend(env::split_paths(&existing));
    }
    env::join_paths(paths).unwrap_or_else(|_| dir.as_os_str().to_os_string())
}

fn run_command(
    step_name: &str,
    program: &Path,
    args: &[&str],
    working_dir: &Path,
    extra_env: &[(String, OsString)],
) -> Result<(), LintError> {
    println!("==> {step_name}");
    let mut command = Command::new(program);
    command.args(args).current_dir(working_dir);
    for (key, value) in extra_env {
        command.env(key, value);
    }

    let status = command.status().map_err(|error| LintError::StepFailed {
        step: String::from(step_name),
        detail: format!("failed to launch `{}`: {error}", program.display()),
    })?;

    if status.success() {
        Ok(())
    } else {
        Err(LintError::StepFailed {
            step: String::from(step_name),
            detail: format!("exited with status {status}"),
        })
    }
}

fn run_rust_checks(repo_root: &Path) -> Result<(), LintError> {
    let cargo = Path::new("cargo");
    run_command(
        "rustfmt check",
        cargo,
        &["fmt", "--all", "--", "--check"],
        repo_root,
        &[],
    )?;
    run_command(
        "cargo clippy",
        cargo,
        &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ],
        repo_root,
        &[],
    )?;
    run_command(
        "build zeex-uniffi library",
        cargo,
        &["build", "-p", "zeex-uniffi", "--lib"],
        repo_root,
        &[],
    )?;
    run_command(
        "cargo test",
        cargo,
        &["test", "--workspace"],
        repo_root,
        &[],
    )?;
    run_command(
        "TypeScript and JSON Schema contract drift check",
        cargo,
        &[
            "run",
            "-p",
            "zeex-core",
            "--bin",
            "zeex-contracts",
            "--",
            "check",
        ],
        repo_root,
        &[],
    )?;
    run_command(
        "Kotlin UniFFI binding drift check",
        cargo,
        &[
            "run",
            "-p",
            "zeex-uniffi",
            "--bin",
            "uniffi-bindgen",
            "--",
            "check",
        ],
        repo_root,
        &[],
    )?;
    run_command(
        "Rust aarch64-linux-android check",
        cargo,
        &[
            "check",
            "--target",
            "aarch64-linux-android",
            "-p",
            "zeex-core",
            "-p",
            "zeex-server",
            "-p",
            "zeex-uniffi",
            "--lib",
        ],
        repo_root,
        &[],
    )
}

fn run_web_checks(repo_root: &Path) -> Result<(), LintError> {
    let web_dir = repo_root.join("web");
    run_command(
        "web typecheck, eslint, and build",
        Path::new(npm_program()),
        &["run", "check"],
        &web_dir,
        &[],
    )
}

fn run_android_checks(repo_root: &Path) -> Result<(), LintError> {
    let android_dir = repo_root.join("android");
    let mut gradle_env = Vec::new();
    if let Some(java_home) = discover_fallback_java_home() {
        let bin_dir = java_home.join("bin");
        gradle_env.push((String::from("JAVA_HOME"), java_home.into_os_string()));
        gradle_env.push((String::from("PATH"), prepend_path_dir(&bin_dir)));
    }
    if let Some(android_home) = discover_fallback_android_home() {
        gradle_env.push((String::from("ANDROID_HOME"), android_home.into_os_string()));
    }

    let gradlew = gradle_program(&android_dir);
    run_command(
        "android ktlint, detekt, and debug Kotlin compilation",
        &gradlew,
        &[
            ":app:ktlintCheck",
            ":app:detektDebug",
            ":app:compileDebugKotlin",
            "--no-daemon",
        ],
        &android_dir,
        &gradle_env,
    )
}

pub fn run_all_checks(repo_root: &Path) -> Result<(), LintError> {
    println!("==> zeex-lint zero-comment and Kotlin guard");
    let report = check_repository(repo_root)?;
    if !report.is_clean() {
        for violation in &report.violations {
            eprintln!("{violation}");
        }
        return Err(LintError::StepFailed {
            step: String::from("zeex-lint"),
            detail: format!(
                "found {} violation(s) across {} scanned files",
                report.violations.len(),
                report.files_scanned
            ),
        });
    }
    println!(
        "zeex-lint passed ({} files scanned, 0 violations)",
        report.files_scanned
    );

    run_rust_checks(repo_root)?;
    run_web_checks(repo_root)?;
    run_android_checks(repo_root)?;

    println!("all ZeEx quality checks passed");
    Ok(())
}
