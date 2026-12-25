use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::LintError;
use crate::lexer::Language;
use crate::size::{
    HARD_MAX_LINES, SizeBaseline, count_physical_lines, is_ignored_relative_path,
    is_size_tracked_language,
};

const INTEGRATION_REFS: &[&str] = &["origin/nightly", "nightly", "origin/main", "main"];

#[derive(Debug, Clone)]
pub(crate) struct BaseFileSnapshot {
    pub(crate) language: Language,
    pub(crate) lines: usize,
    pub(crate) content: String,
}

#[derive(Debug, Clone)]
struct BaseBlobEntry {
    language: Language,
    oid: String,
}

fn git_output(root: &Path, args: &[&str]) -> Result<std::process::Output, LintError> {
    Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .map_err(|error| LintError::StepFailed {
            step: String::from("file-size baseline"),
            detail: format!("failed to run git in {}: {error}", root.display()),
        })
}

fn is_git_repo_root(root: &Path) -> bool {
    let Ok(output) = Command::new("git")
        .current_dir(root)
        .args(["rev-parse", "--show-toplevel"])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let toplevel = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if toplevel.is_empty() {
        return false;
    }
    match (
        fs::canonicalize(root),
        fs::canonicalize(Path::new(&toplevel)),
    ) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn try_git_rev_parse(root: &Path, rev: &str) -> Option<String> {
    let spec = format!("{rev}^{{commit}}");
    let output = Command::new("git")
        .current_dir(root)
        .args(["rev-parse", "--verify", "--end-of-options", &spec])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if sha.is_empty() { None } else { Some(sha) }
}

fn try_git_merge_base(root: &Path, left: &str, right: &str) -> Option<String> {
    let output = Command::new("git")
        .current_dir(root)
        .args(["merge-base", left, right])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if sha.is_empty() { None } else { Some(sha) }
}

fn git_working_tree_is_dirty(root: &Path) -> bool {
    let Ok(output) = Command::new("git")
        .current_dir(root)
        .args(["status", "--porcelain", "--untracked-files=normal"])
        .output()
    else {
        return false;
    };
    output.status.success() && !output.stdout.is_empty()
}

pub(crate) fn resolve_baseline_commit(
    root: &Path,
    baseline: &SizeBaseline,
) -> Result<Option<String>, LintError> {
    match baseline {
        SizeBaseline::Strict => Ok(None),
        SizeBaseline::GitRev(rev) => {
            if !is_git_repo_root(root) {
                return Err(LintError::StepFailed {
                    step: String::from("file-size baseline"),
                    detail: format!(
                        "required file-size baseline `{rev}` is unavailable because {} is not a Git repository root",
                        root.display()
                    ),
                });
            }
            let spec = format!("{rev}^{{commit}}");
            let output = git_output(root, &["rev-parse", "--verify", "--end-of-options", &spec])?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                return Err(LintError::StepFailed {
                    step: String::from("file-size baseline"),
                    detail: format!(
                        "required file-size baseline `{rev}` is unavailable in {} ({stderr}); fetch the comparison commit (for example, `git fetch --no-tags --depth=1 origin {rev}`) or pass an available commit via `--base`",
                        root.display()
                    ),
                });
            }
            let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if sha.is_empty() {
                return Err(LintError::StepFailed {
                    step: String::from("file-size baseline"),
                    detail: format!("required file-size baseline `{rev}` resolved to empty SHA"),
                });
            }
            Ok(Some(sha))
        }
        SizeBaseline::Auto => {
            if !is_git_repo_root(root) {
                return Ok(None);
            }
            let Some(head_sha) = try_git_rev_parse(root, "HEAD") else {
                return Ok(None);
            };
            for candidate in INTEGRATION_REFS {
                if try_git_rev_parse(root, candidate).is_some()
                    && let Some(merge_base) = try_git_merge_base(root, candidate, "HEAD")
                {
                    return Ok(Some(merge_base));
                }
            }
            if git_working_tree_is_dirty(root) {
                return Ok(Some(head_sha));
            }
            if let Some(parent_sha) = try_git_rev_parse(root, "HEAD~1") {
                return Ok(Some(parent_sha));
            }
            Ok(Some(head_sha))
        }
    }
}

fn list_base_blobs(
    root: &Path,
    base_sha: &str,
) -> Result<BTreeMap<String, BaseBlobEntry>, LintError> {
    let output = git_output(root, &["ls-tree", "-r", "-z", base_sha])?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(LintError::StepFailed {
            step: String::from("file-size baseline"),
            detail: format!("failed to inspect baseline tree `{base_sha}`: {stderr}"),
        });
    }

    let mut entries = BTreeMap::new();
    for raw_record in output.stdout.split(|&byte| byte == 0) {
        if raw_record.is_empty() {
            continue;
        }
        let Ok(record) = std::str::from_utf8(raw_record) else {
            continue;
        };
        let Some((meta, path)) = record.split_once('\t') else {
            continue;
        };
        if is_ignored_relative_path(path) {
            continue;
        }
        let mut meta_parts = meta.split_whitespace();
        let _mode = meta_parts.next();
        let Some(object_type) = meta_parts.next() else {
            continue;
        };
        let Some(oid) = meta_parts.next() else {
            continue;
        };
        if object_type != "blob" {
            continue;
        }
        let Some(extension) = Path::new(path).extension().and_then(|ext| ext.to_str()) else {
            continue;
        };
        let Some(language) = Language::from_extension(extension) else {
            continue;
        };
        if !is_size_tracked_language(language) {
            continue;
        }
        entries.insert(
            path.to_owned(),
            BaseBlobEntry {
                language,
                oid: oid.to_owned(),
            },
        );
    }
    Ok(entries)
}

fn run_git_cat_file_batch(
    root: &Path,
    base_sha: &str,
    input_bytes: Vec<u8>,
) -> Result<Vec<u8>, LintError> {
    let mut child = Command::new("git")
        .current_dir(root)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| LintError::StepFailed {
            step: String::from("file-size baseline"),
            detail: format!("failed to launch `git cat-file --batch`: {error}"),
        })?;

    let mut stdin = child.stdin.take();
    let (write_result, output_result) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || -> std::io::Result<()> {
            if let Some(mut pipe) = stdin.take() {
                pipe.write_all(&input_bytes)?;
                pipe.flush()?;
            }
            Ok(())
        });
        let output = child.wait_with_output();
        let wrote = writer.join().map_err(|_| LintError::StepFailed {
            step: String::from("file-size baseline"),
            detail: String::from("failed to feed object IDs to `git cat-file --batch`"),
        })?;
        Ok::<_, LintError>((wrote, output))
    })?;

    write_result.map_err(|error| LintError::StepFailed {
        step: String::from("file-size baseline"),
        detail: format!("failed writing to `git cat-file --batch`: {error}"),
    })?;
    let output = output_result.map_err(|error| LintError::StepFailed {
        step: String::from("file-size baseline"),
        detail: format!("failed waiting for `git cat-file --batch`: {error}"),
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(LintError::StepFailed {
            step: String::from("file-size baseline"),
            detail: format!("`git cat-file --batch` failed for `{base_sha}`: {stderr}"),
        });
    }
    Ok(output.stdout)
}

fn parse_batch_blob_record(
    stdout: &[u8],
    cursor: &mut usize,
    path: &str,
    base_sha: &str,
) -> Result<String, LintError> {
    let Some(newline_rel) = stdout
        .get(*cursor..)
        .and_then(|rest| rest.iter().position(|&byte| byte == b'\n'))
    else {
        return Err(LintError::StepFailed {
            step: String::from("file-size baseline"),
            detail: format!("truncated `git cat-file --batch` header for `{path}`"),
        });
    };
    let header_bytes = stdout.get(*cursor..*cursor + newline_rel).unwrap_or(&[]);
    let header = String::from_utf8_lossy(header_bytes)
        .trim_end_matches('\r')
        .to_owned();
    *cursor += newline_rel + 1;

    let mut parts = header.split_whitespace();
    let _oid = parts.next();
    let Some(kind) = parts.next() else {
        return Err(LintError::StepFailed {
            step: String::from("file-size baseline"),
            detail: format!("malformed `git cat-file --batch` header `{header}`"),
        });
    };
    if kind == "missing" {
        return Err(LintError::StepFailed {
            step: String::from("file-size baseline"),
            detail: format!("missing blob for `{path}` in baseline `{base_sha}`"),
        });
    }
    let Some(size_str) = parts.next() else {
        return Err(LintError::StepFailed {
            step: String::from("file-size baseline"),
            detail: format!("missing blob size in header `{header}`"),
        });
    };
    let size = size_str
        .parse::<usize>()
        .map_err(|error| LintError::StepFailed {
            step: String::from("file-size baseline"),
            detail: format!("invalid blob size `{size_str}` for `{path}`: {error}"),
        })?;
    let Some(body_bytes) = stdout.get(*cursor..cursor.saturating_add(size)) else {
        return Err(LintError::StepFailed {
            step: String::from("file-size baseline"),
            detail: format!("truncated blob body for `{path}` in baseline `{base_sha}`"),
        });
    };
    let content = String::from_utf8_lossy(body_bytes).into_owned();
    *cursor = cursor.saturating_add(size);
    if stdout.get(*cursor) == Some(&b'\n') {
        *cursor += 1;
    }
    Ok(content)
}

pub(crate) fn load_base_snapshots(
    root: &Path,
    base_sha: &str,
) -> Result<BTreeMap<String, BaseFileSnapshot>, LintError> {
    let entries = list_base_blobs(root, base_sha)?;
    if entries.is_empty() {
        return Ok(BTreeMap::new());
    }

    let ordered: Vec<(&String, &BaseBlobEntry)> = entries.iter().collect();
    let mut input_bytes = Vec::with_capacity(ordered.len() * 41);
    for (_, entry) in &ordered {
        input_bytes.extend_from_slice(entry.oid.as_bytes());
        input_bytes.push(b'\n');
    }

    let stdout = run_git_cat_file_batch(root, base_sha, input_bytes)?;
    let mut cursor = 0usize;
    let mut snapshots = BTreeMap::new();
    for (path, entry) in ordered {
        let content = parse_batch_blob_record(&stdout, &mut cursor, path, base_sha)?;
        let lines = count_physical_lines(&content);
        snapshots.insert(
            path.clone(),
            BaseFileSnapshot {
                language: entry.language,
                lines,
                content,
            },
        );
    }

    Ok(snapshots)
}

pub(crate) fn detect_git_renames(root: &Path, base_sha: &str) -> BTreeMap<String, String> {
    let Ok(output) = Command::new("git")
        .current_dir(root)
        .args(["diff", "--find-renames", "--name-status", "-z", base_sha])
        .output()
    else {
        return BTreeMap::new();
    };
    if !output.status.success() {
        return BTreeMap::new();
    }

    let tokens: Vec<String> = output
        .stdout
        .split(|&byte| byte == 0)
        .filter(|slice| !slice.is_empty())
        .map(|slice| String::from_utf8_lossy(slice).into_owned())
        .collect();

    let mut renames = BTreeMap::new();
    let mut index = 0usize;
    while let Some(status) = tokens.get(index) {
        if status.starts_with('R') {
            if let (Some(old_path), Some(new_path)) = (tokens.get(index + 1), tokens.get(index + 2))
            {
                renames.insert(new_path.clone(), old_path.clone());
            }
            index += 3;
        } else if status.starts_with('C') {
            index += 3;
        } else {
            index += 2;
        }
    }
    renames
}

fn line_multiset(source: &str) -> (BTreeMap<&str, usize>, usize) {
    let mut counts = BTreeMap::new();
    let mut total = 0usize;
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        *counts.entry(trimmed).or_insert(0) += 1;
        total += 1;
    }
    (counts, total)
}

fn line_similarity_permille(left: &str, right: &str) -> usize {
    if left == right {
        return 1_000;
    }
    let (left_map, left_total) = line_multiset(left);
    let (right_map, right_total) = line_multiset(right);
    let denom = left_total.saturating_add(right_total);
    if denom == 0 {
        return 0;
    }
    let mut shared = 0usize;
    for (line, left_count) in left_map {
        if let Some(right_count) = right_map.get(line) {
            shared = shared.saturating_add(left_count.min(*right_count));
        }
    }
    shared.saturating_mul(2_000).checked_div(denom).unwrap_or(0)
}

pub(crate) fn match_renamed_base_paths(
    current_files: &[(String, Language, String)],
    base_snapshots: &BTreeMap<String, BaseFileSnapshot>,
    git_renames: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let current_paths: BTreeSet<&str> = current_files
        .iter()
        .filter(|(_, language, _)| is_size_tracked_language(*language))
        .map(|(path, _, _)| path.as_str())
        .collect();

    let mut claimed_base_paths = BTreeSet::new();
    for path in &current_paths {
        if base_snapshots.contains_key(*path) {
            claimed_base_paths.insert((*path).to_owned());
        }
    }

    let mut matched_renames = BTreeMap::new();
    for (path, language, _) in current_files {
        if !is_size_tracked_language(*language) || base_snapshots.contains_key(path) {
            continue;
        }
        if let Some(old_path) = git_renames.get(path)
            && let Some(old_snapshot) = base_snapshots.get(old_path)
            && old_snapshot.language == *language
            && !current_paths.contains(old_path.as_str())
            && !claimed_base_paths.contains(old_path)
        {
            claimed_base_paths.insert(old_path.clone());
            matched_renames.insert(path.clone(), old_path.clone());
        }
    }

    for (path, language, content) in current_files {
        if !is_size_tracked_language(*language)
            || base_snapshots.contains_key(path)
            || matched_renames.contains_key(path)
        {
            continue;
        }
        if count_physical_lines(content) <= HARD_MAX_LINES {
            continue;
        }
        let mut best_match: Option<(usize, String)> = None;
        for (old_path, old_snapshot) in base_snapshots {
            if old_snapshot.language != *language
                || old_snapshot.lines <= HARD_MAX_LINES
                || current_paths.contains(old_path.as_str())
                || claimed_base_paths.contains(old_path)
            {
                continue;
            }
            let score = line_similarity_permille(&old_snapshot.content, content);
            if score >= 500
                && best_match
                    .as_ref()
                    .is_none_or(|(best_score, _)| score > *best_score)
            {
                best_match = Some((score, old_path.clone()));
            }
        }
        if let Some((_, old_path)) = best_match {
            claimed_base_paths.insert(old_path.clone());
            matched_renames.insert(path.clone(), old_path);
        }
    }

    matched_renames
}
