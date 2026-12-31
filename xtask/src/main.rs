#![forbid(unsafe_code)]

mod compare;
mod compare_source_size;
mod copy_bench;
mod memory;
mod metrics;
mod presentation;
mod release_notes;
mod scenarios;
mod windows_release;

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::{Parser, Subcommand};
use zeex_lint::default_repo_root;
use zeex_lint::runner::run_all_checks;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Parser)]
#[command(name = "cargo xtask")]
struct Cli {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    #[command(about = "Check deterministic YAML. Only --update writes generated baselines")]
    Impact {
        #[arg(long)]
        update: bool,
    },
    #[command(about = "Compare committed Impact and scenario fixtures between Git revisions")]
    Compare {
        base: String,
        #[arg(default_value = "HEAD")]
        head: String,
        #[arg(long)]
        markdown: bool,
    },
    #[command(about = "Run release measurements under temp/reports")]
    Bench,
    #[command(about = "Measure a full listing or its first range and JSON round trip in release")]
    BenchListing {
        #[arg(long, value_parser=clap::value_parser!(u32).range(1..=100_000))]
        entries: u32,
        #[arg(long, value_parser=clap::value_parser!(u32).range(1..=i64::from(zeex_core::MAX_DIRECTORY_ROWS)))]
        rows: Option<u32>,
        #[arg(long, default_value_t = 1, value_parser=clap::value_parser!(u32).range(1..=50))]
        samples: u32,
        #[arg(long)]
        mixed: bool,
    },
    #[command(
        about = "Measure virtualized scrolling, materialized rows, and bridge bytes in release"
    )]
    BenchVirtualization {
        #[arg(long, value_parser=clap::value_parser!(u32).range(100..=100_000))]
        entries: u32,
        #[arg(long, default_value_t = 18, value_parser=clap::value_parser!(u32).range(1..=64))]
        visible: u32,
        #[arg(long, default_value_t = 360)]
        width: u32,
    },
    #[command(about = "Verify portable Windows x64 GUI PE executable and optional SHA-256 output")]
    VerifyWindowsExe {
        path: PathBuf,
        #[arg(long)]
        write_sha256: Option<PathBuf>,
    },
    #[command(about = "Generate structured release notes (Fixed, Added, Changed, Removed)")]
    ReleaseNotes {
        #[arg(default_value = "HEAD")]
        tag: String,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    #[command(about = "Measure Empty Trash on many files and nested directories in release")]
    BenchEmptyTrash {
        #[arg(long, default_value = "run")]
        label: String,
        #[arg(long, default_value_t = 500, value_parser=clap::value_parser!(u32).range(10..=10_000))]
        files: u32,
        #[arg(long, default_value_t = 5, value_parser=clap::value_parser!(u32).range(1..=20))]
        trees: u32,
        #[arg(long, default_value_t = 5, value_parser=clap::value_parser!(u32).range(1..=15))]
        samples: u32,
    },
    #[command(
        about = "Measure cross-volume copying in release across large files, trees, and batches"
    )]
    BenchCopy {
        #[arg(long, default_value = "run")]
        label: String,
        #[arg(long)]
        source_root: Option<PathBuf>,
        #[arg(long)]
        dest_root: Option<PathBuf>,
        #[arg(long, default_value_t = 128, value_parser=clap::value_parser!(u64).range(1..=2048))]
        large_file_mib: u64,
        #[arg(long, default_value_t = 16, value_parser=clap::value_parser!(u32).range(1..=128))]
        small_dirs: u32,
        #[arg(long, default_value_t = 20, value_parser=clap::value_parser!(u32).range(1..=200))]
        small_files_per_dir: u32,
        #[arg(long, default_value_t = 50, value_parser=clap::value_parser!(u32).range(1..=500))]
        batch_files: u32,
        #[arg(long, default_value_t = 3, value_parser=clap::value_parser!(u32).range(1..=15))]
        samples: u32,
        #[arg(long)]
        report_path: Option<PathBuf>,
    },
    #[command(about = "Check Impact and run all repository checks")]
    Check,
}

fn main() -> Result {
    if !cfg!(target_os = "android") {
        env::set_current_dir(default_repo_root())?;
    }
    match Cli::parse().action {
        Action::Impact { update } => impact(update),
        Action::Check => {
            impact(false)?;
            run_all_checks(Path::new("."))?;
            Ok(())
        }
        Action::Compare {
            base,
            head,
            markdown,
        } => compare::run(&base, &head, markdown),
        Action::Bench
        | Action::BenchListing { .. }
        | Action::BenchVirtualization { .. }
        | Action::BenchEmptyTrash { .. }
        | Action::BenchCopy { .. }
            if cfg!(debug_assertions) =>
        {
            let status = Command::new("cargo")
                .args(["run", "--locked", "--release", "-p", "xtask", "--"])
                .args(env::args_os().skip(1))
                .status()?;
            if !status.success() {
                return Err("release benchmark failed".into());
            }
            Ok(())
        }
        Action::Bench => scenarios::bench(),
        Action::BenchListing {
            entries,
            rows,
            samples,
            mixed,
        } => scenarios::bench_listing(entries as usize, rows, samples, mixed),
        Action::BenchVirtualization {
            entries,
            visible,
            width,
        } => presentation::bench_virtualization(entries as usize, visible, width),
        Action::BenchEmptyTrash {
            label,
            files,
            trees,
            samples,
        } => scenarios::bench_empty_trash(&label, files as usize, trees as usize, samples as usize),
        Action::BenchCopy {
            label,
            source_root,
            dest_root,
            large_file_mib,
            small_dirs,
            small_files_per_dir,
            batch_files,
            samples,
            report_path,
        } => copy_bench::run(&copy_bench::CopyBenchConfig {
            label,
            source_root,
            dest_root,
            large_file_mib,
            small_dirs: small_dirs as usize,
            small_files_per_dir: small_files_per_dir as usize,
            batch_files: batch_files as usize,
            samples: samples as usize,
            report_path,
        }),
        Action::VerifyWindowsExe { path, write_sha256 } => {
            windows_release::verify_windows_exe(&path, write_sha256.as_deref())
        }
        Action::ReleaseNotes { tag, since, output } => {
            release_notes::run(&tag, since.as_deref(), output.as_deref())
        }
    }
}

pub(crate) fn git(args: &[&str]) -> Result<String> {
    let output = Command::new("git").args(args).output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

pub(crate) fn revision(reference: &str) -> Result<String> {
    Ok(git(&[
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{reference}^{{commit}}"),
    ])?
    .trim()
    .to_owned())
}

fn impact(update: bool) -> Result {
    let protocol = zeex_protocol::render_protocol_schemas()?;
    snapshots(Path::new("contracts/protocol"), &protocol, update)?;
    let mut outputs = metrics::collect(&protocol)?;
    outputs.insert("perf-counters.yaml", scenarios::exercise()?);
    snapshots(Path::new("impact"), &outputs, update)?;
    println!(
        "Impact: {} snapshots, behavioral expectations verified",
        outputs.len()
    );
    Ok(())
}

fn snapshots(dir: &Path, outputs: &BTreeMap<&str, String>, update: bool) -> Result {
    if update {
        fs::create_dir_all(dir)?;
    }
    let mut drift = Vec::new();
    for (name, expected) in outputs {
        let path = dir.join(name);
        if update {
            fs::write(&path, expected)?;
        } else if !matches!(fs::read_to_string(&path), Ok(content) if content.replace("\r\n", "\n") == *expected)
        {
            drift.push(path);
        }
    }
    if dir.exists() {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if !path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| outputs.contains_key(n))
            {
                drift.push(path);
            }
        }
    }
    if !drift.is_empty() {
        return Err(format!("Impact drift: {drift:?}. Review the cause before cargo xtask impact --update. Remove obsolete files explicitly.").into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_do_not_create_or_rewrite_snapshots_and_accept_crlf() -> Result {
        let scratch = scenarios::Scratch::create()?;
        let dir = scratch.0.join("impact");
        let file = dir.join("test.yaml");
        let outputs = BTreeMap::from([("test.yaml", "files: 1\n".to_owned())]);
        assert!(snapshots(&dir, &outputs, false).is_err());
        assert!(!dir.exists());
        snapshots(&dir, &outputs, true)?;
        snapshots(&dir, &outputs, false)?;
        fs::write(&file, "files: 1\r\n")?;
        snapshots(&dir, &outputs, false)?;
        fs::write(&file, "files: 2\n")?;
        assert!(snapshots(&dir, &outputs, false).is_err());
        assert_eq!(fs::read_to_string(&file)?, "files: 2\n");
        snapshots(&dir, &outputs, true)?;
        assert_eq!(fs::read_to_string(&file)?, "files: 1\n");
        fs::write(dir.join("obsolete.yaml"), "")?;
        assert!(snapshots(&dir, &outputs, false).is_err());
        Ok(())
    }
}
