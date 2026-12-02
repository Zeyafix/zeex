#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use zeex_lint::runner::run_all_checks;
use zeex_lint::{check_repository, default_repo_root};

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
    },
    CheckAll {
        #[arg(long)]
        root: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        CliCommand::Check { root, json } => {
            let target_root = root.unwrap_or_else(default_repo_root);
            match check_repository(&target_root) {
                Ok(report) => {
                    if json {
                        match serde_json::to_string_pretty(&report) {
                            Ok(encoded) => println!("{encoded}"),
                            Err(error) => {
                                eprintln!("{error}");
                                return ExitCode::FAILURE;
                            }
                        }
                    } else if report.is_clean() {
                        println!(
                            "zeex-lint passed ({} files scanned, 0 violations)",
                            report.files_scanned
                        );
                    } else {
                        for violation in &report.violations {
                            eprintln!("{violation}");
                        }
                        eprintln!(
                            "zeex-lint failed ({} violation(s) in {} scanned files)",
                            report.violations.len(),
                            report.files_scanned
                        );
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
        CliCommand::CheckAll { root } => {
            let target_root = root.unwrap_or_else(default_repo_root);
            match run_all_checks(&target_root) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}
