use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use crate::lexer::Language;
use crate::size::{
    ACCEPTABLE_MAX_LINES, COMFORTABLE_MAX_LINES, FileSizeBand, FileSizeRule, HARD_MAX_LINES,
    SizeBaseline, SourceFileRecord, classify_line_count, collect_source_inventory,
    count_physical_lines, is_ignored_relative_path, summarize_source_sizes,
};
use crate::{check_repository, check_repository_with_baseline, default_repo_root};

type TestResult = Result<(), Box<dyn Error>>;

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempRepo {
    path: PathBuf,
}

impl TempRepo {
    fn create(name: &str) -> Result<Self, Box<dyn Error>> {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let seq = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = default_repo_root()
            .join("temp")
            .join(format!("{name}-{}-{nanos}-{seq}", process::id()));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write_file(&self, rel_path: &str, content: &str) -> Result<(), Box<dyn Error>> {
        let full_path = self.path.join(rel_path);
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(full_path, content)?;
        Ok(())
    }

    fn remove_file(&self, rel_path: &str) -> Result<(), Box<dyn Error>> {
        fs::remove_file(self.path.join(rel_path))?;
        Ok(())
    }

    fn git(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let output = Command::new("git")
            .current_dir(&self.path)
            .args(args)
            .output()?;
        if !output.status.success() {
            return Err(format!(
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    fn init_git(&self, branch: &str) -> Result<(), Box<dyn Error>> {
        self.git(&["init", "-b", branch])?;
        self.git(&["config", "user.email", "test@zeex.local"])?;
        self.git(&["config", "user.name", "ZeEx Test"])?;
        Ok(())
    }

    fn commit_all(&self, message: &str) -> Result<String, Box<dyn Error>> {
        self.git(&["add", "-A"])?;
        self.git(&["commit", "-m", message])?;
        self.git(&["rev-parse", "HEAD"])
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn named_rust_lines(
    prefix: &str,
    count: usize,
    line_ending: &str,
    trailing_newline: bool,
) -> String {
    let mut out = String::new();
    for idx in 0..count {
        let _ = write!(out, "pub const {prefix}_{idx}: usize = {idx};");
        if idx + 1 < count || trailing_newline {
            out.push_str(line_ending);
        }
    }
    out
}

fn rust_lines(count: usize, line_ending: &str, trailing_newline: bool) -> String {
    named_rust_lines("C", count, line_ending, trailing_newline)
}

fn kotlin_lines(count: usize) -> String {
    let mut out = String::new();
    for idx in 0..count {
        let _ = writeln!(out, "const val K_{idx}: Int = {idx}");
    }
    out
}

#[test]
fn physical_line_counter_handles_lf_crlf_blanks_and_missing_final_newline() {
    assert_eq!(count_physical_lines(""), 0);
    assert_eq!(count_physical_lines("a\n"), 1);
    assert_eq!(count_physical_lines("a\r\n"), 1);
    assert_eq!(count_physical_lines("a"), 1);
    assert_eq!(count_physical_lines("a\nb\n"), 2);
    assert_eq!(count_physical_lines("a\r\nb\r\n"), 2);
    assert_eq!(count_physical_lines("a\nb"), 2);
    assert_eq!(count_physical_lines("a\r\nb"), 2);
    assert_eq!(count_physical_lines("a\n\nb\n"), 3);
    assert_eq!(count_physical_lines("\n\n"), 2);
    assert_eq!(count_physical_lines("\r\n\r\n"), 2);
    assert_eq!(count_physical_lines("a\r\nb\nc"), 3);
    assert_eq!(
        count_physical_lines(&rust_lines(1_500, "\n", true)),
        count_physical_lines(&rust_lines(1_500, "\r\n", true))
    );
    assert_eq!(count_physical_lines(&rust_lines(1_500, "\n", false)), 1_500);
}

#[test]
fn thresholds_classify_exact_boundaries() {
    assert_eq!(COMFORTABLE_MAX_LINES, 500);
    assert_eq!(ACCEPTABLE_MAX_LINES, 1_000);
    assert_eq!(HARD_MAX_LINES, 1_500);

    assert_eq!(classify_line_count(0), FileSizeBand::Comfortable);
    assert_eq!(classify_line_count(1), FileSizeBand::Comfortable);
    assert_eq!(classify_line_count(500), FileSizeBand::Comfortable);
    assert_eq!(classify_line_count(501), FileSizeBand::Acceptable);
    assert_eq!(classify_line_count(1_000), FileSizeBand::Acceptable);
    assert_eq!(classify_line_count(1_001), FileSizeBand::ReviewWarning);
    assert_eq!(classify_line_count(1_500), FileSizeBand::ReviewWarning);
    assert_eq!(classify_line_count(1_501), FileSizeBand::OverLimit);
}

#[test]
fn ignored_paths_exclude_build_outputs_and_generated_sources() {
    assert!(is_ignored_relative_path("target/debug/build/out.rs"));
    assert!(is_ignored_relative_path(
        "android/app/build/generated/Gen.kt"
    ));
    assert!(is_ignored_relative_path("crates/demo/generated/api.rs"));
    assert!(is_ignored_relative_path("temp/scratch.rs"));
    assert!(is_ignored_relative_path(".gradle/cache.kt"));
    assert!(is_ignored_relative_path("android/gradlew"));
    assert!(!is_ignored_relative_path("crates/zeex-core/src/lib.rs"));
    assert!(!is_ignored_relative_path(
        "android/app/src/main/java/com/zeex/app/MainActivity.kt"
    ));
}

#[test]
fn summarize_source_sizes_computes_deterministic_stats_and_bands() {
    let records = vec![
        SourceFileRecord {
            path: String::from("a.rs"),
            language: Language::Rust,
            lines: 500,
        },
        SourceFileRecord {
            path: String::from("b.rs"),
            language: Language::Rust,
            lines: 501,
        },
        SourceFileRecord {
            path: String::from("c.rs"),
            language: Language::Rust,
            lines: 1_000,
        },
        SourceFileRecord {
            path: String::from("d.kt"),
            language: Language::Kotlin,
            lines: 1_001,
        },
        SourceFileRecord {
            path: String::from("e.rs"),
            language: Language::Rust,
            lines: 1_500,
        },
        SourceFileRecord {
            path: String::from("f.kt"),
            language: Language::Kotlin,
            lines: 1_501,
        },
    ];

    let summary = summarize_source_sizes(&records);
    assert_eq!(summary.total_files, 6);
    assert_eq!(summary.rust_files, 4);
    assert_eq!(summary.kotlin_files, 2);
    assert_eq!(summary.total_lines, 6_003);
    assert_eq!(summary.rust_lines, 3_501);
    assert_eq!(summary.kotlin_lines, 2_502);
    assert!((summary.mean_lines - 1_000.5).abs() < f64::EPSILON);
    assert!((summary.median_lines - 1_000.5).abs() < f64::EPSILON);
    assert_eq!(summary.max_lines, 1_501);
    assert_eq!(summary.bands.up_to_500, 1);
    assert_eq!(summary.bands.lines_501_to_1000, 2);
    assert_eq!(summary.bands.lines_1001_to_1500, 2);
    assert_eq!(summary.bands.over_1500, 1);
    assert_eq!(summary.warning_files, 2);
    assert_eq!(summary.over_limit_files, 1);
}

#[test]
fn non_git_repo_enforces_exact_boundaries_ignores_generated_and_preserves_lex_errors() -> TestResult
{
    let temp = TempRepo::create("size-boundaries")?;
    temp.write_file("src/ok_500.rs", &rust_lines(500, "\n", true))?;
    temp.write_file("src/ok_501.rs", &rust_lines(501, "\r\n", true))?;
    temp.write_file("src/ok_1000.rs", &rust_lines(1_000, "\n", false))?;
    temp.write_file("src/warn_1001.rs", &rust_lines(1_001, "\n", true))?;
    temp.write_file("android/Warn1500.kt", &kotlin_lines(1_500))?;
    temp.write_file("target/generated_2000.rs", &rust_lines(2_000, "\n", true))?;
    temp.write_file(
        "android/app/build/generated/Gen2000.kt",
        &kotlin_lines(2_000),
    )?;
    temp.write_file(
        "crates/x/generated/Gen2000.rs",
        &rust_lines(2_000, "\n", true),
    )?;

    let report = check_repository(temp.path())?;
    assert!(report.is_clean());
    assert!(report.size_baseline.is_none());
    assert_eq!(report.size_violations.len(), 0);
    assert_eq!(report.size_warnings.len(), 2);

    let first_warning = report
        .size_warnings
        .first()
        .ok_or("missing first warning")?;
    assert_eq!(first_warning.path, "android/Warn1500.kt");
    assert_eq!(first_warning.lines, 1_500);
    assert_eq!(first_warning.threshold, 1_000);
    assert_eq!(first_warning.rule, FileSizeRule::ReviewThreshold);

    let second_warning = report
        .size_warnings
        .get(1)
        .ok_or("missing second warning")?;
    assert_eq!(second_warning.path, "src/warn_1001.rs");
    assert_eq!(second_warning.lines, 1_001);
    assert_eq!(second_warning.threshold, 1_000);

    let json = serde_json::to_string(&report)?;
    assert!(json.contains("\"path\":\"src/warn_1001.rs\""));
    assert!(json.contains("\"lines\":1001"));
    assert!(json.contains("\"threshold\":1000"));

    let inventory = collect_source_inventory(temp.path())?;
    assert_eq!(inventory.total_files, 5);
    assert_eq!(inventory.warning_files, 2);
    assert_eq!(inventory.over_limit_files, 0);

    temp.write_file("src/fail_1501.rs", &rust_lines(1_501, "\r\n", false))?;
    let failed = check_repository(temp.path())?;
    assert!(!failed.is_clean());
    assert_eq!(failed.size_violations.len(), 1);
    let violation = failed
        .size_violations
        .first()
        .ok_or("missing size violation")?;
    assert_eq!(violation.path, "src/fail_1501.rs");
    assert_eq!(violation.lines, 1_501);
    assert_eq!(violation.threshold, 1_500);
    assert_eq!(violation.rule, FileSizeRule::MaxLines);
    assert!(violation.to_string().contains("1501 lines"));

    temp.write_file("src/comment.rs", "pub fn x() {\n    // bad\n}\n")?;
    let both = check_repository(temp.path())?;
    assert_eq!(both.violations.len(), 1);
    assert_eq!(both.size_violations.len(), 1);
    assert_eq!(both.total_violations(), 2);

    let missing_base =
        check_repository_with_baseline(temp.path(), &SizeBaseline::GitRev(String::from("HEAD")));
    assert!(missing_base.is_err());
    Ok(())
}

#[test]
fn git_baseline_enforces_growth_shrinkage_crossing_and_deletions() -> TestResult {
    let repo = TempRepo::create("size-git-rules")?;
    repo.init_git("nightly")?;
    repo.write_file(
        "src/legacy.rs",
        &named_rust_lines("LEGACY", 1_600, "\n", true),
    )?;
    repo.write_file(
        "src/near_limit.rs",
        &named_rust_lines("NEAR", 1_500, "\n", true),
    )?;
    repo.write_file(
        "src/to_delete.rs",
        &named_rust_lines("DELETED", 1_700, "\n", true),
    )?;
    let base_sha = repo.commit_all("initial baseline")?;

    let unchanged =
        check_repository_with_baseline(repo.path(), &SizeBaseline::GitRev(base_sha.clone()))?;
    assert!(unchanged.is_clean());
    assert_eq!(unchanged.size_baseline.as_deref(), Some(base_sha.as_str()));
    assert_eq!(unchanged.size_warnings.len(), 3);

    repo.write_file(
        "src/legacy.rs",
        &named_rust_lines("LEGACY", 1_601, "\n", true),
    )?;
    let grew =
        check_repository_with_baseline(repo.path(), &SizeBaseline::GitRev(base_sha.clone()))?;
    assert!(!grew.is_clean());
    assert_eq!(grew.size_violations.len(), 1);
    let grew_diag = grew.size_violations.first().ok_or("missing growth diag")?;
    assert_eq!(grew_diag.path, "src/legacy.rs");
    assert_eq!(grew_diag.lines, 1_601);
    assert_eq!(grew_diag.threshold, 1_600);
    assert_eq!(grew_diag.rule, FileSizeRule::NoGrowthAboveLimit);

    repo.write_file(
        "src/legacy.rs",
        &named_rust_lines("LEGACY", 1_550, "\n", true),
    )?;
    repo.remove_file("src/to_delete.rs")?;
    let shrank =
        check_repository_with_baseline(repo.path(), &SizeBaseline::GitRev(base_sha.clone()))?;
    assert!(shrank.is_clean());

    repo.write_file(
        "src/near_limit.rs",
        &named_rust_lines("NEAR", 1_501, "\n", true),
    )?;
    let crossed =
        check_repository_with_baseline(repo.path(), &SizeBaseline::GitRev(base_sha.clone()))?;
    assert!(!crossed.is_clean());
    assert_eq!(crossed.size_violations.len(), 1);
    let crossed_diag = crossed
        .size_violations
        .first()
        .ok_or("missing crossed diag")?;
    assert_eq!(crossed_diag.path, "src/near_limit.rs");
    assert_eq!(crossed_diag.threshold, 1_500);
    assert_eq!(crossed_diag.rule, FileSizeRule::MaxLines);

    repo.write_file(
        "src/near_limit.rs",
        &named_rust_lines("NEAR", 1_500, "\n", true),
    )?;
    repo.write_file(
        "src/brand_new.rs",
        &named_rust_lines("BRAND_NEW", 1_501, "\n", true),
    )?;
    let brand_new = check_repository_with_baseline(repo.path(), &SizeBaseline::GitRev(base_sha))?;
    assert!(!brand_new.is_clean());
    assert_eq!(
        brand_new
            .size_violations
            .first()
            .map(|diag| diag.path.as_str()),
        Some("src/brand_new.rs")
    );
    Ok(())
}

#[test]
fn git_baseline_tracks_renames_rejects_copies_and_resets_after_compliance() -> TestResult {
    let repo = TempRepo::create("size-git-renames")?;
    repo.init_git("nightly")?;
    repo.write_file(
        "src/legacy.rs",
        &named_rust_lines("LEGACY", 1_600, "\n", true),
    )?;
    let base_sha = repo.commit_all("initial baseline")?;

    repo.write_file(
        "src/legacy_copy.rs",
        &named_rust_lines("LEGACY", 1_550, "\n", true),
    )?;
    let copied =
        check_repository_with_baseline(repo.path(), &SizeBaseline::GitRev(base_sha.clone()))?;
    assert!(!copied.is_clean());
    assert_eq!(
        copied
            .size_violations
            .first()
            .map(|diag| diag.path.as_str()),
        Some("src/legacy_copy.rs")
    );
    repo.remove_file("src/legacy_copy.rs")?;

    repo.remove_file("src/legacy.rs")?;
    repo.write_file(
        "src/legacy_renamed.rs",
        &named_rust_lines("LEGACY", 1_550, "\n", true),
    )?;
    let renamed_shrank =
        check_repository_with_baseline(repo.path(), &SizeBaseline::GitRev(base_sha.clone()))?;
    assert!(renamed_shrank.is_clean());
    assert!(renamed_shrank.size_warnings.iter().any(|diag| {
        diag.path == "src/legacy_renamed.rs" && diag.base_path.as_deref() == Some("src/legacy.rs")
    }));

    repo.write_file(
        "src/legacy_renamed.rs",
        &named_rust_lines("LEGACY", 1_601, "\n", true),
    )?;
    let renamed_grew =
        check_repository_with_baseline(repo.path(), &SizeBaseline::GitRev(base_sha.clone()))?;
    assert!(!renamed_grew.is_clean());
    let renamed_diag = renamed_grew
        .size_violations
        .first()
        .ok_or("missing renamed diag")?;
    assert_eq!(renamed_diag.path, "src/legacy_renamed.rs");
    assert_eq!(renamed_diag.threshold, 1_600);
    assert_eq!(renamed_diag.base_path.as_deref(), Some("src/legacy.rs"));

    repo.write_file(
        "src/legacy_renamed.rs",
        &named_rust_lines("LEGACY", 1_550, "\n", true),
    )?;
    let _committed_rename = repo.commit_all("commit renamed legacy file")?;
    let committed_rename_check =
        check_repository_with_baseline(repo.path(), &SizeBaseline::GitRev(base_sha))?;
    assert!(committed_rename_check.is_clean());
    assert!(committed_rename_check.size_warnings.iter().any(|diag| {
        diag.path == "src/legacy_renamed.rs" && diag.base_path.as_deref() == Some("src/legacy.rs")
    }));

    repo.write_file(
        "src/legacy_renamed.rs",
        &named_rust_lines("LEGACY", 1_490, "\n", true),
    )?;
    let compliant_sha = repo.commit_all("bring legacy file under limit")?;
    repo.write_file(
        "src/legacy_renamed.rs",
        &named_rust_lines("LEGACY", 1_501, "\n", true),
    )?;
    let regrew_after_compliance =
        check_repository_with_baseline(repo.path(), &SizeBaseline::GitRev(compliant_sha))?;
    assert!(!regrew_after_compliance.is_clean());
    let regrew_diag = regrew_after_compliance
        .size_violations
        .first()
        .ok_or("missing regrew diag")?;
    assert_eq!(regrew_diag.rule, FileSizeRule::MaxLines);
    assert_eq!(regrew_diag.threshold, 1_500);
    Ok(())
}

#[test]
fn shallow_checkout_requires_fetched_base_and_supports_non_pr_modes() -> TestResult {
    let origin = TempRepo::create("size-origin")?;
    origin.init_git("nightly")?;
    origin.write_file("src/legacy.rs", &rust_lines(1_600, "\n", true))?;
    let base_sha = origin.commit_all("base commit")?;
    origin.write_file("src/legacy.rs", &rust_lines(1_601, "\n", true))?;
    let _head_sha = origin.commit_all("illegal growth commit")?;

    let shallow = TempRepo::create("size-shallow")?;
    let origin_url = format!(
        "file:///{}",
        origin.path().to_string_lossy().replace('\\', "/")
    );
    shallow.git(&["clone", "--depth=1", &origin_url, "."])?;

    let missing =
        check_repository_with_baseline(shallow.path(), &SizeBaseline::GitRev(base_sha.clone()));
    assert!(missing.is_err());
    if let Err(error) = missing {
        let message = error.to_string();
        assert!(message.contains(&base_sha));
        assert!(message.contains("git fetch"));
    }

    let auto_shallow_single_commit = check_repository(shallow.path())?;
    assert!(auto_shallow_single_commit.is_clean());

    shallow.git(&["fetch", "--no-tags", "--depth=1", "origin", &base_sha])?;
    let compared = check_repository_with_baseline(shallow.path(), &SizeBaseline::GitRev(base_sha))?;
    assert!(!compared.is_clean());
    assert_eq!(compared.size_violations.len(), 1);
    let diag = compared
        .size_violations
        .first()
        .ok_or("missing shallow diag")?;
    assert_eq!(diag.path, "src/legacy.rs");
    assert_eq!(diag.lines, 1_601);
    assert_eq!(diag.threshold, 1_600);
    Ok(())
}

#[test]
fn auto_baseline_tracks_feature_branch_merge_base_and_parent_commit() -> TestResult {
    let repo = TempRepo::create("size-auto-branch")?;
    repo.init_git("nightly")?;
    repo.write_file("src/legacy.rs", &rust_lines(1_600, "\n", true))?;
    let base_sha = repo.commit_all("nightly base")?;

    repo.git(&["checkout", "-b", "feat/work"])?;
    repo.write_file("src/legacy.rs", &rust_lines(1_601, "\n", true))?;
    repo.commit_all("feature growth")?;

    let report = check_repository(repo.path())?;
    assert_eq!(report.size_baseline.as_deref(), Some(base_sha.as_str()));
    assert!(!report.is_clean());
    assert_eq!(report.size_violations.len(), 1);

    let no_integration = TempRepo::create("size-auto-parent")?;
    no_integration.init_git("release-candidate")?;
    no_integration.write_file("src/legacy.rs", &rust_lines(1_600, "\n", true))?;
    let parent_sha = no_integration.commit_all("parent")?;
    no_integration.write_file("src/legacy.rs", &rust_lines(1_601, "\n", true))?;
    no_integration.commit_all("child growth")?;

    let parent_report = check_repository(no_integration.path())?;
    assert_eq!(
        parent_report.size_baseline.as_deref(),
        Some(parent_sha.as_str())
    );
    assert!(!parent_report.is_clean());
    assert_eq!(parent_report.size_violations.len(), 1);
    Ok(())
}
