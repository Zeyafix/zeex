use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::LintError;
use crate::lexer::Language;
use crate::size_baseline::{
    detect_git_renames, load_base_snapshots, match_renamed_base_paths, resolve_baseline_commit,
};

pub const COMFORTABLE_MAX_LINES: usize = 500;
pub const ACCEPTABLE_MAX_LINES: usize = 1_000;
pub const HARD_MAX_LINES: usize = 1_500;

pub const IGNORED_DIRECTORIES: &[&str] = &[
    ".git",
    ".gradle",
    ".idea",
    ".kotlin",
    "build",
    "generated",
    "target",
    "temp",
];

pub const IGNORED_RELATIVE_FILES: &[&str] = &["android/gradlew", "android/gradlew.bat"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileSizeBand {
    Comfortable,
    Acceptable,
    ReviewWarning,
    OverLimit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileSizeRule {
    ReviewThreshold,
    MaxLines,
    NoGrowthAboveLimit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSizeDiagnostic {
    pub path: String,
    pub language: Language,
    pub lines: usize,
    pub threshold: usize,
    pub base_lines: Option<usize>,
    pub base_path: Option<String>,
    pub rule: FileSizeRule,
}

impl fmt::Display for FileSizeDiagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rename_note = self
            .base_path
            .as_deref()
            .map_or_else(String::new, |old| format!(" (renamed from {old})"));
        match self.rule {
            FileSizeRule::ReviewThreshold => write!(
                formatter,
                "{}: {} lines exceeds {}-line review threshold (limit {}){}",
                self.path, self.lines, self.threshold, HARD_MAX_LINES, rename_note
            ),
            FileSizeRule::MaxLines => {
                if let Some(previous) = self.base_lines {
                    write!(
                        formatter,
                        "{}: {} lines exceeds {}-line limit (was {} in base){}",
                        self.path, self.lines, self.threshold, previous, rename_note
                    )
                } else {
                    write!(
                        formatter,
                        "{}: {} lines exceeds {}-line limit{}",
                        self.path, self.lines, self.threshold, rename_note
                    )
                }
            }
            FileSizeRule::NoGrowthAboveLimit => {
                if self.lines > self.threshold {
                    write!(
                        formatter,
                        "{}: {} lines grew above {}-line base ceiling (limit {}){}",
                        self.path, self.lines, self.threshold, HARD_MAX_LINES, rename_note
                    )
                } else {
                    write!(
                        formatter,
                        "{}: {} lines remains above {}-line limit (base ceiling {}){}",
                        self.path, self.lines, HARD_MAX_LINES, self.threshold, rename_note
                    )
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSizeBands {
    pub up_to_500: usize,
    pub lines_501_to_1000: usize,
    pub lines_1001_to_1500: usize,
    pub over_1500: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceSizeSummary {
    pub comfortable_max_lines: usize,
    pub acceptable_max_lines: usize,
    pub hard_max_lines: usize,
    pub total_files: usize,
    pub rust_files: usize,
    pub kotlin_files: usize,
    pub total_lines: usize,
    pub rust_lines: usize,
    pub kotlin_lines: usize,
    pub mean_lines: f64,
    pub median_lines: f64,
    pub max_lines: usize,
    pub bands: SourceSizeBands,
    pub warning_files: usize,
    pub over_limit_files: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SizeBaseline {
    Auto,
    GitRev(String),
    Strict,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFileRecord {
    pub path: String,
    pub language: Language,
    pub lines: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeCheckOutcome {
    pub baseline: Option<String>,
    pub warnings: Vec<FileSizeDiagnostic>,
    pub violations: Vec<FileSizeDiagnostic>,
}

#[must_use]
pub fn is_ignored_directory(name: &str) -> bool {
    IGNORED_DIRECTORIES.contains(&name)
}

#[must_use]
pub fn is_ignored_relative_file(relative_path: &str) -> bool {
    IGNORED_RELATIVE_FILES.contains(&relative_path)
}

#[must_use]
pub fn is_ignored_relative_path(relative_path: &str) -> bool {
    if is_ignored_relative_file(relative_path) {
        return true;
    }
    let mut parts = relative_path.split('/');
    let Some(last) = parts.next_back() else {
        return false;
    };
    let _ = last;
    parts.any(is_ignored_directory)
}

#[must_use]
pub const fn is_size_tracked_language(language: Language) -> bool {
    matches!(language, Language::Rust | Language::Kotlin)
}

#[must_use]
pub fn count_physical_lines(source: &str) -> usize {
    source.lines().count()
}

#[must_use]
pub const fn classify_line_count(lines: usize) -> FileSizeBand {
    if lines <= COMFORTABLE_MAX_LINES {
        FileSizeBand::Comfortable
    } else if lines <= ACCEPTABLE_MAX_LINES {
        FileSizeBand::Acceptable
    } else if lines <= HARD_MAX_LINES {
        FileSizeBand::ReviewWarning
    } else {
        FileSizeBand::OverLimit
    }
}

fn mean_lines_rounded(total_lines: usize, total_files: usize) -> f64 {
    if total_files == 0 {
        return 0.0;
    }
    let numerator = (total_lines as u128)
        .saturating_mul(100)
        .saturating_add((total_files as u128) / 2);
    let scaled = numerator / (total_files as u128);
    u32::try_from(scaled).map_or(f64::from(u32::MAX) / 100.0, |value| {
        f64::from(value) / 100.0
    })
}

fn median_lines_exact(sorted_counts: &[usize]) -> f64 {
    let count = sorted_counts.len();
    if count == 0 {
        return 0.0;
    }
    let mid = count / 2;
    if count % 2 == 1 {
        return sorted_counts
            .get(mid)
            .copied()
            .and_then(|value| u32::try_from(value).ok())
            .map_or(0.0, f64::from);
    }
    let left = sorted_counts
        .get(mid.saturating_sub(1))
        .copied()
        .unwrap_or(0);
    let right = sorted_counts.get(mid).copied().unwrap_or(0);
    u32::try_from(left.saturating_add(right))
        .ok()
        .map_or(0.0, |sum| f64::from(sum) / 2.0)
}

#[must_use]
pub fn summarize_source_sizes(files: &[SourceFileRecord]) -> SourceSizeSummary {
    let mut rust_files = 0usize;
    let mut kotlin_files = 0usize;
    let mut rust_lines = 0usize;
    let mut kotlin_lines = 0usize;
    let mut up_to_500 = 0usize;
    let mut lines_501_to_1000 = 0usize;
    let mut lines_1001_to_1500 = 0usize;
    let mut over_1500 = 0usize;
    let mut counts = Vec::with_capacity(files.len());

    for file in files {
        match file.language {
            Language::Rust => {
                rust_files += 1;
                rust_lines += file.lines;
            }
            Language::Kotlin => {
                kotlin_files += 1;
                kotlin_lines += file.lines;
            }
            _ => continue,
        }
        counts.push(file.lines);
        match classify_line_count(file.lines) {
            FileSizeBand::Comfortable => up_to_500 += 1,
            FileSizeBand::Acceptable => lines_501_to_1000 += 1,
            FileSizeBand::ReviewWarning => lines_1001_to_1500 += 1,
            FileSizeBand::OverLimit => over_1500 += 1,
        }
    }

    counts.sort_unstable();
    let total_files = counts.len();
    let total_lines = rust_lines + kotlin_lines;
    let max_lines = counts.last().copied().unwrap_or(0);

    SourceSizeSummary {
        comfortable_max_lines: COMFORTABLE_MAX_LINES,
        acceptable_max_lines: ACCEPTABLE_MAX_LINES,
        hard_max_lines: HARD_MAX_LINES,
        total_files,
        rust_files,
        kotlin_files,
        total_lines,
        rust_lines,
        kotlin_lines,
        mean_lines: mean_lines_rounded(total_lines, total_files),
        median_lines: median_lines_exact(&counts),
        max_lines,
        bands: SourceSizeBands {
            up_to_500,
            lines_501_to_1000,
            lines_1001_to_1500,
            over_1500,
        },
        warning_files: lines_1001_to_1500,
        over_limit_files: over_1500,
    }
}

pub fn collect_source_inventory(root: &Path) -> Result<SourceSizeSummary, LintError> {
    let mut files = Vec::new();
    collect_tracked_source_files(root, root, &mut files)?;
    files.sort_by(|left, right| left.0.cmp(&right.0));
    let mut records = Vec::with_capacity(files.len());
    for (relative, full_path, language) in files {
        let content = fs::read_to_string(&full_path).map_err(|source| LintError::Io {
            path: full_path,
            source,
        })?;
        records.push(SourceFileRecord {
            path: relative,
            language,
            lines: count_physical_lines(&content),
        });
    }
    Ok(summarize_source_sizes(&records))
}

fn normalize_relative_path(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn collect_tracked_source_files(
    root: &Path,
    current_dir: &Path,
    files: &mut Vec<(String, PathBuf, Language)>,
) -> Result<(), LintError> {
    let entries = fs::read_dir(current_dir).map_err(|source| LintError::Io {
        path: current_dir.to_path_buf(),
        source,
    })?;
    let mut children = Vec::new();
    for entry_result in entries {
        children.push(entry_result.map_err(|source| LintError::Io {
            path: current_dir.to_path_buf(),
            source,
        })?);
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
            collect_tracked_source_files(root, &path, files)?;
        } else if file_type.is_file() {
            let relative = normalize_relative_path(root, &path);
            if is_ignored_relative_path(&relative) {
                continue;
            }
            let Some(extension) = path.extension().and_then(|ext| ext.to_str()) else {
                continue;
            };
            let Some(language) = Language::from_extension(extension) else {
                continue;
            };
            if is_size_tracked_language(language) {
                files.push((relative, path, language));
            }
        }
    }
    Ok(())
}

fn record_file_size_diagnostic(
    path: &str,
    language: Language,
    lines: usize,
    base_lines: Option<usize>,
    base_path: Option<String>,
    warnings: &mut Vec<FileSizeDiagnostic>,
    violations: &mut Vec<FileSizeDiagnostic>,
) {
    match classify_line_count(lines) {
        FileSizeBand::Comfortable | FileSizeBand::Acceptable => {}
        FileSizeBand::ReviewWarning => {
            warnings.push(FileSizeDiagnostic {
                path: path.to_owned(),
                language,
                lines,
                threshold: ACCEPTABLE_MAX_LINES,
                base_lines,
                base_path,
                rule: FileSizeRule::ReviewThreshold,
            });
        }
        FileSizeBand::OverLimit => {
            if let Some(previous) = base_lines
                && previous > HARD_MAX_LINES
            {
                let diagnostic = FileSizeDiagnostic {
                    path: path.to_owned(),
                    language,
                    lines,
                    threshold: previous,
                    base_lines: Some(previous),
                    base_path,
                    rule: FileSizeRule::NoGrowthAboveLimit,
                };
                if lines > previous {
                    violations.push(diagnostic);
                } else {
                    warnings.push(diagnostic);
                }
            } else {
                violations.push(FileSizeDiagnostic {
                    path: path.to_owned(),
                    language,
                    lines,
                    threshold: HARD_MAX_LINES,
                    base_lines,
                    base_path,
                    rule: FileSizeRule::MaxLines,
                });
            }
        }
    }
}

pub fn evaluate_file_sizes(
    root: &Path,
    current_files: &[(String, Language, String)],
    baseline: &SizeBaseline,
) -> Result<SizeCheckOutcome, LintError> {
    let resolved_sha = resolve_baseline_commit(root, baseline)?;
    let base_snapshots = match resolved_sha.as_deref() {
        Some(sha) => load_base_snapshots(root, sha)?,
        None => BTreeMap::new(),
    };
    let git_renames = resolved_sha
        .as_deref()
        .map_or_else(BTreeMap::new, |sha| detect_git_renames(root, sha));
    let matched_renames = match_renamed_base_paths(current_files, &base_snapshots, &git_renames);

    let mut warnings = Vec::new();
    let mut violations = Vec::new();
    for (path, language, content) in current_files {
        if !is_size_tracked_language(*language) {
            continue;
        }
        let lines = count_physical_lines(content);
        let (base_lines, base_path) = if let Some(snapshot) = base_snapshots.get(path) {
            (Some(snapshot.lines), None)
        } else if let Some(old_path) = matched_renames.get(path) {
            (
                base_snapshots.get(old_path).map(|snapshot| snapshot.lines),
                Some(old_path.clone()),
            )
        } else {
            (None, None)
        };
        record_file_size_diagnostic(
            path,
            *language,
            lines,
            base_lines,
            base_path,
            &mut warnings,
            &mut violations,
        );
    }

    Ok(SizeCheckOutcome {
        baseline: resolved_sha,
        warnings,
        violations,
    })
}
