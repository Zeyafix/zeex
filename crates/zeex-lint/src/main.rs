#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use zeex_lint::runner::run_all_checks_with_baseline;
use zeex_lint::size::{SizeBaseline, collect_source_inventory};
use zeex_lint::{check_repository_with_baseline, default_repo_root};

#[derive(Debug, Parser)]
#[command(name = "zeex-lint", version)]
struct Cli {
    #[command(subcommand)]
    command: CliCommand,
}

#[derive(Debug, Subcommand)]
enum CliCommand {
    Check {
        #[arg(long)]
        root: Option<PathBuf>,

        #[arg(long)]
        json: bool,

        #[arg(long)]
        base: Option<String>,
    },
    CheckAll {
        #[arg(long)]
        root: Option<PathBuf>,

        #[arg(long)]
        base: Option<String>,
    },
    Inventory {
        #[arg(long)]
        root: Option<PathBuf>,

        #[arg(long)]
        json: bool,
    },
}

fn baseline_from_arg(base: Option<String>) -> SizeBaseline {
    base.map_or(SizeBaseline::Auto, SizeBaseline::GitRev)
}

fn run_check(target_root: &Path, json: bool, base: Option<String>) -> ExitCode {
    let baseline = baseline_from_arg(base);
    match check_repository_with_baseline(target_root, &baseline) {
        Ok(report) => {
            if json {
                match serde_json::to_string_pretty(&report) {
                    Ok(encoded) => println!("{encoded}"),
                    Err(error) => {
                        eprintln!("{error}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                for warning in &report.size_warnings {
                    eprintln!("warning: {warning}");
                }
                if report.is_clean() {
                    println!(
                        "zeex-lint passed ({} files scanned, 0 violations, {} size warning(s))",
                        report.files_scanned,
                        report.size_warnings.len()
                    );
                } else {
                    for violation in &report.violations {
                        eprintln!("{violation}");
                    }
                    for violation in &report.size_violations {
                        eprintln!("error: {violation}");
                    }
                    eprintln!(
                        "zeex-lint failed ({} violation(s), {} size warning(s) in {} scanned files)",
                        report.total_violations(),
                        report.size_warnings.len(),
                        report.files_scanned
                    );
                }
            }
            if report.is_clean() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run_inventory(target_root: &Path, json: bool) -> ExitCode {
    match collect_source_inventory(target_root) {
        Ok(summary) => {
            if json {
                match serde_json::to_string_pretty(&summary) {
                    Ok(encoded) => println!("{encoded}"),
                    Err(error) => {
                        eprintln!("{error}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                println!(
                    "files={} (rust={}, kotlin={}) lines={} (rust={}, kotlin={}) mean={:.2} median={:.1} max={} bands=[1-500:{}, 501-1000:{}, 1001-1500:{}, >1500:{}] warnings={} over_limit={}",
                    summary.total_files,
                    summary.rust_files,
                    summary.kotlin_files,
                    summary.total_lines,
                    summary.rust_lines,
                    summary.kotlin_lines,
                    summary.mean_lines,
                    summary.median_lines,
                    summary.max_lines,
                    summary.bands.up_to_500,
                    summary.bands.lines_501_to_1000,
                    summary.bands.lines_1001_to_1500,
                    summary.bands.over_1500,
                    summary.warning_files,
                    summary.over_limit_files
                );
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        CliCommand::Check { root, json, base } => {
            let target_root = root.unwrap_or_else(default_repo_root);
            run_check(&target_root, json, base)
        }
        CliCommand::CheckAll { root, base } => {
            let target_root = root.unwrap_or_else(default_repo_root);
            let baseline = baseline_from_arg(base);
            match run_all_checks_with_baseline(&target_root, &baseline) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::FAILURE
                }
            }
        }
        CliCommand::Inventory { root, json } => {
            let target_root = root.unwrap_or_else(default_repo_root);
            run_inventory(&target_root, json)
        }
    }
}
