#![forbid(unsafe_code)]

use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use zeex_core::contract_export::{check_contracts, write_contracts};

fn default_repo_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .map_or_else(|| manifest_dir.clone(), Path::to_path_buf)
}

fn parse_args() -> Result<(String, PathBuf), String> {
    let mut args = env::args().skip(1);
    let Some(mode) = args.next() else {
        return Err(String::from(
            "usage: zeex-contracts <generate|check> [--root <path>]",
        ));
    };

    let mut repo_root = default_repo_root();
    while let Some(arg) = args.next() {
        if arg == "--root" {
            let Some(path) = args.next() else {
                return Err(String::from("--root requires a path argument"));
            };
            repo_root = PathBuf::from(path);
        } else {
            return Err(format!("unexpected argument: {arg}"));
        }
    }

    Ok((mode, repo_root))
}

fn main() -> ExitCode {
    let (mode, repo_root) = match parse_args() {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    };

    match mode.as_str() {
        "generate" => match write_contracts(&repo_root) {
            Ok(files) => {
                println!(
                    "generated {} contract files under {}",
                    files.len(),
                    repo_root.display()
                );
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        },
        "check" => match check_contracts(&repo_root) {
            Ok(()) => {
                println!("contracts are up to date");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        },
        other => {
            eprintln!("unsupported command: {other}");
            ExitCode::FAILURE
        }
    }
}
