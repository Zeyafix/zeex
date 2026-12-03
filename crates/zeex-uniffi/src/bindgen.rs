use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::time::SystemTime;

use camino::Utf8PathBuf;
use thiserror::Error;
use uniffi::{GenerateOptions, TargetLanguage};

pub const KOTLIN_PACKAGE_REL_DIR: &str = "android/app/src/main/java/com/zeex/core/uniffi";
pub const KOTLIN_BINDINGS_FILE_NAME: &str = "zeex_uniffi.kt";
pub const KOTLIN_CORE_CONTRACTS_REL_PATH: &str = "contracts/zeex_core.kt";

#[derive(Debug, Error)]
pub enum BindgenError {
    #[error("compiled zeex_uniffi cdylib artifact not found under {search_root}")]
    LibraryNotFound { search_root: PathBuf },

    #[error("path is not valid UTF-8: {path}")]
    NonUtf8Path { path: PathBuf },

    #[error("uniffi Kotlin generation failed: {message}")]
    GenerationFailed { message: String },

    #[error("expected generated Kotlin binding file missing: {relative_path}")]
    MissingExpectedBinding { relative_path: &'static str },

    #[error("forbidden Kotlin token `{token}` remained at line {line}")]
    ForbiddenKotlinToken { token: &'static str, line: usize },

    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Kotlin UniFFI binding drift detected:\n{}", .differences.join("\n"))]
    DriftDetected { differences: Vec<String> },
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn create(repo_root: &Path, label: &str) -> Result<Self, BindgenError> {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let path = repo_root
            .join("temp")
            .join(format!("{label}-{}-{nanos}", process::id()));
        fs::create_dir_all(&path).map_err(|source| BindgenError::Io {
            path: path.clone(),
            source,
        })?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn to_utf8_path(path: &Path) -> Result<Utf8PathBuf, BindgenError> {
    Utf8PathBuf::from_path_buf(path.to_path_buf())
        .map_err(|original| BindgenError::NonUtf8Path { path: original })
}

#[must_use]
pub fn default_repo_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .map_or_else(|| manifest_dir.clone(), Path::to_path_buf)
}

fn is_zeex_uniffi_cdylib(name: &str) -> bool {
    (name.starts_with("zeex_uniffi")
        && Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll")))
        || (name.starts_with("libzeex_uniffi")
            && Path::new(name).extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("so") || ext.eq_ignore_ascii_case("dylib")
            }))
}

fn collect_cdylib_candidates(directory: &Path, candidates: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        if is_zeex_uniffi_cdylib(name) {
            candidates.push(path);
        }
    }
}

fn collect_build_out_dirs(profile_dir: &Path, search_dirs: &mut Vec<PathBuf>) {
    for crate_dir_name in ["zeex-uniffi", "zeex_uniffi"] {
        let crate_build_dir = profile_dir.join("build").join(crate_dir_name);
        let Ok(entries) = fs::read_dir(&crate_build_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let out_dir = entry.path().join("out");
            if out_dir.is_dir() {
                search_dirs.push(out_dir);
            }
        }
    }
}

pub fn discover_library_path(repo_root: &Path) -> Result<PathBuf, BindgenError> {
    let mut search_dirs = Vec::new();
    if let Ok(exe_path) = std::env::current_exe()
        && let Some(exe_dir) = exe_path.parent()
    {
        search_dirs.push(exe_dir.to_path_buf());
        search_dirs.push(exe_dir.join("deps"));
        if let Some(parent) = exe_dir.parent() {
            search_dirs.push(parent.to_path_buf());
            search_dirs.push(parent.join("deps"));
        }
    }
    let debug_dir = repo_root.join("target").join("debug");
    let release_dir = repo_root.join("target").join("release");
    search_dirs.push(debug_dir.clone());
    search_dirs.push(debug_dir.join("deps"));
    collect_build_out_dirs(&debug_dir, &mut search_dirs);
    search_dirs.push(release_dir.clone());
    search_dirs.push(release_dir.join("deps"));
    collect_build_out_dirs(&release_dir, &mut search_dirs);

    let mut candidates = Vec::new();
    for dir in search_dirs {
        collect_cdylib_candidates(&dir, &mut candidates);
    }

    candidates
        .into_iter()
        .max_by_key(|path| {
            fs::metadata(path)
                .and_then(|meta| meta.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH)
        })
        .ok_or_else(|| BindgenError::LibraryNotFound {
            search_root: repo_root.join("target"),
        })
}

fn strip_kotlin_comments(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut pos = 0;

    while let Some(&byte) = bytes.get(pos) {
        if bytes.get(pos..pos + 3) == Some(b"\"\"\"") {
            out.extend_from_slice(b"\"\"\"");
            pos += 3;
            while pos < bytes.len() {
                if bytes.get(pos..pos + 3) == Some(b"\"\"\"") {
                    if bytes.get(pos + 3) == Some(&b'"') {
                        out.push(b'"');
                        pos += 1;
                    } else {
                        out.extend_from_slice(b"\"\"\"");
                        pos += 3;
                        break;
                    }
                } else if let Some(&inner) = bytes.get(pos) {
                    out.push(inner);
                    pos += 1;
                }
            }
            continue;
        }

        if byte == b'"' {
            out.push(b'"');
            pos += 1;
            while let Some(&inner) = bytes.get(pos) {
                out.push(inner);
                pos += 1;
                if inner == b'\\' {
                    if let Some(&escaped) = bytes.get(pos) {
                        out.push(escaped);
                        pos += 1;
                    }
                } else if inner == b'"' {
                    break;
                }
            }
            continue;
        }

        if byte == b'\'' {
            out.push(b'\'');
            pos += 1;
            while let Some(&inner) = bytes.get(pos) {
                out.push(inner);
                pos += 1;
                if inner == b'\\' {
                    if let Some(&escaped) = bytes.get(pos) {
                        out.push(escaped);
                        pos += 1;
                    }
                } else if inner == b'\'' {
                    break;
                }
            }
            continue;
        }

        if bytes.get(pos..pos + 2) == Some(b"//") {
            pos += 2;
            while let Some(&inner) = bytes.get(pos) {
                if inner == b'\n' {
                    break;
                }
                pos += 1;
            }
            continue;
        }

        if bytes.get(pos..pos + 2) == Some(b"/*") {
            let needs_space_before = out
                .last()
                .is_some_and(|prev| prev.is_ascii_alphanumeric() || *prev == b'_');
            let mut depth: usize = 1;
            pos += 2;
            while depth > 0 && pos < bytes.len() {
                if bytes.get(pos..pos + 2) == Some(b"/*") {
                    depth += 1;
                    pos += 2;
                } else if bytes.get(pos..pos + 2) == Some(b"*/") {
                    depth -= 1;
                    pos += 2;
                } else {
                    pos += 1;
                }
            }
            let needs_space_after = bytes
                .get(pos)
                .is_some_and(|next| next.is_ascii_alphanumeric() || *next == b'_');
            if needs_space_before && needs_space_after {
                out.push(b' ');
            }
            continue;
        }

        out.push(byte);
        pos += 1;
    }

    String::from_utf8_lossy(&out).into_owned()
}

fn replace_uniffi_non_null_assertions(source: &str) -> String {
    source
        .replace(
            "rbuf.data!!.getByteBuffer(0, rbuf.capacity)",
            "checkNotNull(rbuf.data).getByteBuffer(0, rbuf.capacity)",
        )
        .replace("rbuf.asByteBuffer()!!", "checkNotNull(rbuf.asByteBuffer())")
        .replace("buffer.get()!!", "checkNotNull(buffer.get())")
        .replace(
            "value.asByteBuffer()!!.get(byteArr)",
            "checkNotNull(value.asByteBuffer()).get(byteArr)",
        )
        .replace(
            "rbuf.asByteBuffer()!!.put(byteBuf)",
            "checkNotNull(rbuf.asByteBuffer()).put(byteBuf)",
        )
}

fn verify_clean_kotlin_tokens(source: &str) -> Result<(), BindgenError> {
    let bytes = source.as_bytes();
    let mut pos = 0;
    let mut line: usize = 1;

    while let Some(&byte) = bytes.get(pos) {
        if bytes.get(pos..pos + 3) == Some(b"\"\"\"") {
            pos += 3;
            while pos < bytes.len() {
                if bytes.get(pos..pos + 3) == Some(b"\"\"\"") {
                    if bytes.get(pos + 3) == Some(&b'"') {
                        pos += 1;
                    } else {
                        pos += 3;
                        break;
                    }
                } else {
                    if bytes.get(pos) == Some(&b'\n') {
                        line += 1;
                    }
                    pos += 1;
                }
            }
            continue;
        }

        if byte == b'"' {
            pos += 1;
            while let Some(&inner) = bytes.get(pos) {
                if inner == b'\n' {
                    line += 1;
                }
                pos += 1;
                if inner == b'\\' {
                    if bytes.get(pos) == Some(&b'\n') {
                        line += 1;
                    }
                    if pos < bytes.len() {
                        pos += 1;
                    }
                } else if inner == b'"' {
                    break;
                }
            }
            continue;
        }

        if byte == b'\'' {
            pos += 1;
            while let Some(&inner) = bytes.get(pos) {
                pos += 1;
                if inner == b'\\' && pos < bytes.len() {
                    pos += 1;
                } else if inner == b'\'' {
                    break;
                }
            }
            continue;
        }

        if bytes.get(pos..pos + 2) == Some(b"//") {
            return Err(BindgenError::ForbiddenKotlinToken { token: "//", line });
        }
        if bytes.get(pos..pos + 2) == Some(b"/*") {
            return Err(BindgenError::ForbiddenKotlinToken { token: "/*", line });
        }
        if bytes.get(pos..pos + 2) == Some(b"!!") {
            return Err(BindgenError::ForbiddenKotlinToken { token: "!!", line });
        }

        if byte == b'\n' {
            line += 1;
        }
        pos += 1;
    }

    Ok(())
}

fn normalize_kotlin_layout(source: &str) -> String {
    let lf = source.replace("\r\n", "\n");
    let mut normalized_lines = Vec::new();
    let mut previous_blank = true;

    for raw_line in lf.lines() {
        let trimmed_end = raw_line.trim_end();
        if trimmed_end.is_empty() {
            if !previous_blank {
                normalized_lines.push("");
                previous_blank = true;
            }
        } else {
            normalized_lines.push(trimmed_end);
            previous_blank = false;
        }
    }

    while normalized_lines.last().is_some_and(|line| line.is_empty()) {
        normalized_lines.pop();
    }

    let mut result = normalized_lines.join("\n");
    result.push('\n');
    result
}

pub fn sanitize_kotlin_source(raw: &str) -> Result<String, BindgenError> {
    let without_comments = strip_kotlin_comments(raw);
    let without_bang_bang = replace_uniffi_non_null_assertions(&without_comments);
    let normalized = normalize_kotlin_layout(&without_bang_bang);
    verify_clean_kotlin_tokens(&normalized)?;
    Ok(normalized)
}

fn normalize_relative_path(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn collect_files_recursive(
    root: &Path,
    current_dir: &Path,
    files: &mut BTreeMap<String, PathBuf>,
) -> Result<(), BindgenError> {
    let entries = fs::read_dir(current_dir).map_err(|source| BindgenError::Io {
        path: current_dir.to_path_buf(),
        source,
    })?;

    for entry_result in entries {
        let entry = entry_result.map_err(|source| BindgenError::Io {
            path: current_dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.is_dir() {
            collect_files_recursive(root, &path, files)?;
        } else if path.is_file() {
            let rel = normalize_relative_path(root, &path);
            files.insert(rel, path);
        }
    }
    Ok(())
}

fn remove_empty_subdirs(root: &Path, current_dir: &Path) -> Result<(), BindgenError> {
    let entries = fs::read_dir(current_dir).map_err(|source| BindgenError::Io {
        path: current_dir.to_path_buf(),
        source,
    })?;

    for entry_result in entries {
        let entry = entry_result.map_err(|source| BindgenError::Io {
            path: current_dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.is_dir() {
            remove_empty_subdirs(root, &path)?;
        }
    }

    if current_dir != root {
        let is_empty = fs::read_dir(current_dir)
            .map_err(|source| BindgenError::Io {
                path: current_dir.to_path_buf(),
                source,
            })?
            .next()
            .is_none();
        if is_empty {
            fs::remove_dir(current_dir).map_err(|source| BindgenError::Io {
                path: current_dir.to_path_buf(),
                source,
            })?;
        }
    }
    Ok(())
}

pub fn render_kotlin_bindings(
    repo_root: &Path,
    library_path: &Path,
) -> Result<BTreeMap<String, String>, BindgenError> {
    let temp_dir = TempDirGuard::create(repo_root, "uniffi-bindgen")?;
    let options = GenerateOptions {
        languages: vec![TargetLanguage::Kotlin],
        source: to_utf8_path(library_path)?,
        out_dir: to_utf8_path(temp_dir.path())?,
        format: false,
        ..GenerateOptions::default()
    };

    uniffi::generate(options).map_err(|error| BindgenError::GenerationFailed {
        message: error.to_string(),
    })?;

    let generated_root = temp_dir
        .path()
        .join("com")
        .join("zeex")
        .join("core")
        .join("uniffi");
    let mut raw_files = BTreeMap::new();
    collect_files_recursive(&generated_root, &generated_root, &mut raw_files)?;

    let mut rendered = BTreeMap::new();
    for (relative_path, file_path) in raw_files {
        let raw = fs::read_to_string(&file_path).map_err(|source| BindgenError::Io {
            path: file_path,
            source,
        })?;
        rendered.insert(relative_path, sanitize_kotlin_source(&raw)?);
    }

    for required in [KOTLIN_BINDINGS_FILE_NAME, KOTLIN_CORE_CONTRACTS_REL_PATH] {
        if !rendered.contains_key(required) {
            return Err(BindgenError::MissingExpectedBinding {
                relative_path: required,
            });
        }
    }

    Ok(rendered)
}

pub fn write_kotlin_bindings(
    repo_root: &Path,
    library_path: &Path,
) -> Result<Vec<PathBuf>, BindgenError> {
    let rendered = render_kotlin_bindings(repo_root, library_path)?;
    let target_dir = repo_root.join(KOTLIN_PACKAGE_REL_DIR);
    fs::create_dir_all(&target_dir).map_err(|source| BindgenError::Io {
        path: target_dir.clone(),
        source,
    })?;

    let expected_paths: BTreeSet<&str> = rendered.keys().map(String::as_str).collect();
    let mut existing = BTreeMap::new();
    collect_files_recursive(&target_dir, &target_dir, &mut existing)?;
    for (relative_path, full_path) in existing {
        if !expected_paths.contains(relative_path.as_str()) {
            fs::remove_file(&full_path).map_err(|source| BindgenError::Io {
                path: full_path,
                source,
            })?;
        }
    }
    remove_empty_subdirs(&target_dir, &target_dir)?;

    let mut written = Vec::with_capacity(rendered.len());
    for (relative_path, content) in rendered {
        let target_file = target_dir.join(&relative_path);
        if let Some(parent) = target_file.parent() {
            fs::create_dir_all(parent).map_err(|source| BindgenError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        fs::write(&target_file, content.as_bytes()).map_err(|source| BindgenError::Io {
            path: target_file.clone(),
            source,
        })?;
        written.push(target_file);
    }

    Ok(written)
}

pub fn check_kotlin_bindings(repo_root: &Path, library_path: &Path) -> Result<(), BindgenError> {
    let expected = render_kotlin_bindings(repo_root, library_path)?;
    let target_dir = repo_root.join(KOTLIN_PACKAGE_REL_DIR);
    let mut differences = Vec::new();

    if !target_dir.exists() {
        differences.push(format!("missing directory: {}", target_dir.display()));
        return Err(BindgenError::DriftDetected { differences });
    }

    let mut actual_files = BTreeMap::new();
    collect_files_recursive(&target_dir, &target_dir, &mut actual_files)?;

    for (relative_path, expected_content) in &expected {
        let target_file = target_dir.join(relative_path);
        if actual_files.remove(relative_path).is_some() {
            let actual_raw =
                fs::read_to_string(&target_file).map_err(|source| BindgenError::Io {
                    path: target_file.clone(),
                    source,
                })?;
            let actual_normalized = actual_raw.replace("\r\n", "\n");
            if actual_normalized != *expected_content {
                differences.push(format!(
                    "outdated Kotlin bindings file: {}",
                    target_file.display()
                ));
            }
        } else {
            differences.push(format!(
                "missing Kotlin bindings file: {}",
                target_file.display()
            ));
        }
    }

    for stale_path in actual_files.into_values() {
        differences.push(format!(
            "stale generated Kotlin file: {}",
            stale_path.display()
        ));
    }

    if differences.is_empty() {
        Ok(())
    } else {
        Err(BindgenError::DriftDetected { differences })
    }
}
