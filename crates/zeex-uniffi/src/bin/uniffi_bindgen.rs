#![forbid(unsafe_code)]

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use zeex_uniffi::bindgen::{
    check_kotlin_bindings, default_repo_root, discover_library_path, write_kotlin_bindings,
};
use zeex_uniffi::contract_version;

struct ParsedArgs {
    mode: String,
    repo_root: PathBuf,
    library: Option<PathBuf>,
}

fn parse_args() -> Result<ParsedArgs, String> {
    let mut args = env::args().skip(1);
    let Some(mode) = args.next() else {
        return Err(String::from(
            "usage: uniffi-bindgen <generate|check> [--library <path>] [--root <path>]",
        ));
    };

    let mut repo_root = default_repo_root();
    let mut library = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--library" => {
                let Some(path) = args.next() else {
                    return Err(String::from("--library requires a path argument"));
                };
                library = Some(PathBuf::from(path));
            }
            "--root" => {
                let Some(path) = args.next() else {
                    return Err(String::from("--root requires a path argument"));
                };
                repo_root = PathBuf::from(path);
            }
            other => {
                return Err(format!("unexpected argument: {other}"));
            }
        }
    }

    Ok(ParsedArgs {
        mode,
        repo_root,
        library,
    })
}

fn main() -> ExitCode {
    let _ = contract_version();

    let parsed = match parse_args() {
        Ok(value) => value,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    };

    let library_path = match parsed.library {
        Some(path) => path,
        None => match discover_library_path(&parsed.repo_root) {
            Ok(path) => path,
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
        },
    };

    match parsed.mode.as_str() {
        "generate" => match write_kotlin_bindings(&parsed.repo_root, &library_path) {
            Ok(output_paths) => {
                for output_path in output_paths {
                    println!("generated Kotlin bindings at {}", output_path.display());
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        },
        "check" => match check_kotlin_bindings(&parsed.repo_root, &library_path) {
            Ok(()) => {
                println!("Kotlin UniFFI bindings are up to date");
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
