#![forbid(unsafe_code)]

pub mod lexer;
pub mod runner;
pub mod size;
mod size_baseline;

#[cfg(test)]
mod size_tests;
#[cfg(test)]
mod tests;

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use thiserror::Error;

use crate::lexer::{Language, ViolationKind, scan_source};
use crate::size::{
    FileSizeDiagnostic, SizeBaseline, evaluate_file_sizes, is_ignored_directory,
    is_ignored_relative_file,
};

#[derive(Debug, Error)]
pub enum LintError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("check step `{step}` failed: {detail}")]
    StepFailed { step: String, detail: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Violation {
    pub path: String,
    pub language: Language,
    pub kind: ViolationKind,
    pub line: usize,
    pub column: usize,
}

impl fmt::Display for Violation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}:{}:{}: {}",
            self.path, self.line, self.column, self.kind
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LintReport {
    pub files_scanned: usize,
    pub violations: Vec<Violation>,
    pub size_baseline: Option<String>,
    pub size_warnings: Vec<FileSizeDiagnostic>,
    pub size_violations: Vec<FileSizeDiagnostic>,
}

impl LintReport {
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.violations.is_empty() && self.size_violations.is_empty()
    }

    #[must_use]
    pub fn total_violations(&self) -> usize {
        self.violations.len() + self.size_violations.len()
    }
}

#[must_use]
pub fn default_repo_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .map_or_else(|| manifest_dir.clone(), Path::to_path_buf)
}

fn normalize_relative_path(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn collect_candidate_files(
    root: &Path,
    current_dir: &Path,
    files: &mut Vec<(PathBuf, String, Language)>,
) -> Result<(), LintError> {
    let entries = fs::read_dir(current_dir).map_err(|source| LintError::Io {
        path: current_dir.to_path_buf(),
        source,
    })?;

    let mut children = Vec::new();
    for entry_result in entries {
        let entry = entry_result.map_err(|source| LintError::Io {
            path: current_dir.to_path_buf(),
            source,
        })?;
        children.push(entry);
    }
    children.sort_by_key(fs::DirEntry::file_name);

    for entry in children {
        let file_type = entry.file_type().map_err(|source| LintError::Io {
            path: entry.path(),
            source,
        })?;
        let path = entry.path();
        if file_type.is_dir() {
            if let Some(dir_name) = entry.file_name().to_str()
                && is_ignored_directory(dir_name)
            {
                continue;
            }
            collect_candidate_files(root, &path, files)?;
        } else if file_type.is_file() {
            let relative = normalize_relative_path(root, &path);
            if is_ignored_relative_file(&relative) {
                continue;
            }
            let Some(extension) = path.extension().and_then(|ext| ext.to_str()) else {
                continue;
            };
            if matches!(
                extension.to_ascii_lowercase().as_str(),
                "md" | "markdown" | "mdx"
            ) && !matches!(relative.as_str(), "AGENTS.md" | "README.md")
                && !relative.starts_with(".agents/skills/")
            {
                return Err(LintError::StepFailed {
                    step: String::from("Markdown policy"),
                    detail: format!("unexpected Markdown file: {relative}"),
                });
            }
            let Some(language) = Language::from_extension(extension) else {
                continue;
            };
            files.push((path, relative, language));
        }
    }

    Ok(())
}

pub fn check_repository(root: &Path) -> Result<LintReport, LintError> {
    check_repository_with_baseline(root, &SizeBaseline::Auto)
}

pub fn check_repository_with_baseline(
    root: &Path,
    baseline: &SizeBaseline,
) -> Result<LintReport, LintError> {
    let mut candidate_files = Vec::new();
    collect_candidate_files(root, root, &mut candidate_files)?;
    candidate_files.sort_by(|left, right| left.1.cmp(&right.1));

    let mut violations = Vec::new();
    let mut loaded_sources = Vec::with_capacity(candidate_files.len());
    for (path, relative, language) in &candidate_files {
        let content = fs::read_to_string(path).map_err(|source| LintError::Io {
            path: path.clone(),
            source,
        })?;
        for lex_violation in scan_source(*language, &content) {
            violations.push(Violation {
                path: relative.clone(),
                language: *language,
                kind: lex_violation.kind,
                line: lex_violation.line,
                column: lex_violation.column,
            });
        }
        loaded_sources.push((relative.clone(), *language, content));
    }

    let size_outcome = evaluate_file_sizes(root, &loaded_sources, baseline)?;

    Ok(LintReport {
        files_scanned: candidate_files.len(),
        violations,
        size_baseline: size_outcome.baseline,
        size_warnings: size_outcome.warnings,
        size_violations: size_outcome.violations,
    })
}
