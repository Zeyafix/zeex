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
    SourceFileRecord, classify_line_count, collect_source_inventory, count_physical_lines,
    is_ignored_relative_path, summarize_source_sizes,
};
use crate::{check_repository, default_repo_root};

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

fn rust_lines(count: usize, line_ending: &str, trailing_newline: bool) -> String {
    let mut out = String::new();
    for idx in 0..count {
        let _ = write!(out, "pub const C_{idx}: usize = {idx};");
        if idx + 1 < count || trailing_newline {
            out.push_str(line_ending);
        }
    }
    out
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
fn non_git_checkout_enforces_boundaries_across_rust_kotlin_tests_and_generated_exclusions()
-> TestResult {
    let temp = TempRepo::create("size-strict-non-git")?;
    temp.write_file("src/ok_500.rs", &rust_lines(500, "\n", true))?;
    temp.write_file("src/ok_1000.rs", &rust_lines(1_000, "\n", false))?;
    temp.write_file("android/Ok1000.kt", &kotlin_lines(1_000))?;
    temp.write_file("tests/ok_test_1000.rs", &rust_lines(1_000, "\r\n", true))?;
    temp.write_file("src/warn_1001.rs", &rust_lines(1_001, "\n", true))?;
    temp.write_file("android/Warn1500.kt", &kotlin_lines(1_500))?;
    temp.write_file("tests/warn_test_1500.rs", &rust_lines(1_500, "\n", true))?;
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
    assert_eq!(report.size_violations.len(), 0);
    let warning_paths: Vec<(&str, usize, usize, FileSizeRule)> = report
        .size_warnings
        .iter()
        .map(|diag| (diag.path.as_str(), diag.lines, diag.threshold, diag.rule))
        .collect();
    assert_eq!(
        warning_paths,
        vec![
            (
                "android/Warn1500.kt",
                1_500,
                1_000,
                FileSizeRule::ReviewThreshold
            ),
            (
                "src/warn_1001.rs",
                1_001,
                1_000,
                FileSizeRule::ReviewThreshold
            ),
            (
                "tests/warn_test_1500.rs",
                1_500,
                1_000,
                FileSizeRule::ReviewThreshold
            ),
        ]
    );

    let inventory = collect_source_inventory(temp.path())?;
    assert_eq!(inventory.total_files, 7);
    assert_eq!(inventory.warning_files, 3);
    assert_eq!(inventory.over_limit_files, 0);

    temp.write_file("src/fail_1501.rs", &rust_lines(1_501, "\r\n", false))?;
    temp.write_file("android/Fail1501.kt", &kotlin_lines(1_501))?;
    temp.write_file("tests/fail_test_1501.rs", &rust_lines(1_501, "\n", true))?;
    temp.write_file("src/comment.rs", "pub fn x() {\n    // bad\n}\n")?;

    let failed = check_repository(temp.path())?;
    assert!(!failed.is_clean());
    assert_eq!(failed.violations.len(), 1);
    let violation_paths: Vec<(&str, usize, usize, FileSizeRule)> = failed
        .size_violations
        .iter()
        .map(|diag| (diag.path.as_str(), diag.lines, diag.threshold, diag.rule))
        .collect();
    assert_eq!(
        violation_paths,
        vec![
            ("android/Fail1501.kt", 1_501, 1_500, FileSizeRule::MaxLines),
            ("src/fail_1501.rs", 1_501, 1_500, FileSizeRule::MaxLines),
            (
                "tests/fail_test_1501.rs",
                1_501,
                1_500,
                FileSizeRule::MaxLines
            ),
        ]
    );
    assert_eq!(failed.total_violations(), 4);
    Ok(())
}

#[test]
fn committed_files_above_1500_fail_strictly_without_git_baseline_or_exemptions() -> TestResult {
    let repo = TempRepo::create("size-strict-committed")?;
    repo.init_git("nightly")?;
    repo.write_file("src/existing_ok_1000.rs", &rust_lines(1_000, "\n", true))?;
    repo.write_file("src/existing_warn_1001.rs", &rust_lines(1_001, "\n", true))?;
    repo.write_file("android/ExistingWarn1500.kt", &kotlin_lines(1_500))?;
    repo.write_file("src/existing_over_1501.rs", &rust_lines(1_501, "\n", true))?;
    repo.write_file("android/ExistingOver1501.kt", &kotlin_lines(1_501))?;
    repo.write_file(
        "tests/existing_test_over_1501.rs",
        &rust_lines(1_501, "\n", true),
    )?;
    repo.write_file("target/generated_2500.rs", &rust_lines(2_500, "\n", true))?;
    let _sha = repo.commit_all("commit existing oversized files")?;

    let report = check_repository(repo.path())?;
    assert!(!report.is_clean());
    assert_eq!(report.size_warnings.len(), 2);
    let violation_paths: Vec<&str> = report
        .size_violations
        .iter()
        .map(|diag| diag.path.as_str())
        .collect();
    assert_eq!(
        violation_paths,
        vec![
            "android/ExistingOver1501.kt",
            "src/existing_over_1501.rs",
            "tests/existing_test_over_1501.rs",
        ]
    );
    for diag in &report.size_violations {
        assert_eq!(diag.lines, 1_501);
        assert_eq!(diag.threshold, 1_500);
        assert_eq!(diag.rule, FileSizeRule::MaxLines);
        assert!(
            diag.to_string()
                .contains("1501 lines exceeds 1500-line limit")
        );
    }
    Ok(())
}
