#![forbid(unsafe_code)]

mod metrics;
mod scenarios;

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;

use clap::{Parser, Subcommand};
use zeex_lint::{default_repo_root, runner::run_all_checks};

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
    },
    #[command(about = "Run release measurements under temp/reports")]
    Bench,
    #[command(about = "Measure a full listing and its JSON round trip in a release build")]
    BenchListing {
        #[arg(long, value_parser=clap::value_parser!(u32).range(1..=100_000))]
        entries: u32,
    },
    #[command(about = "Check Impact and run all repository checks")]
    Check,
}

fn main() -> Result {
    env::set_current_dir(default_repo_root())?;
    match Cli::parse().action {
        Action::Impact { update } => impact(update),
        Action::Check => {
            impact(false)?;
            run_all_checks(Path::new("."))?;
            Ok(())
        }
        Action::Compare { base, head } => compare(&base, &head),
        Action::Bench | Action::BenchListing { .. } if cfg!(debug_assertions) => {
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
        Action::BenchListing { entries } => scenarios::bench_listing(entries as usize),
    }
}

fn git(args: &[&str]) -> Result<String> {
    let output = Command::new("git").args(args).output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn revision(reference: &str) -> Result<String> {
    Ok(git(&[
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{reference}^{{commit}}"),
    ])?
    .trim()
    .to_owned())
}

fn compare(base: &str, head: &str) -> Result {
    let base = revision(base)?;
    let head = revision(head)?;
    println!("Impact {base} -> {head}");
    let before = quality_totals(&base)?;
    let after = quality_totals(&head)?;
    if before.is_empty() {
        println!("No previous baseline. Added values are initial observations.");
    }
    if !after.is_empty() {
        println!(
            "{:<34} {:>10} {:>10} {:>10}",
            "Rust src/ and tests/", "Before", "After", "Delta"
        );
        for (name, current) in after {
            if let Some(previous) = before.get(&name) {
                println!(
                    "{name:<34} {previous:>10} {current:>10} {:+10}",
                    current - previous
                );
            } else {
                println!("{name:<34} {:>10} {current:>10} {:>10}", "-", "-");
            }
        }
    }
    let diff = git(&[
        "diff",
        "--no-ext-diff",
        "--no-color",
        "--unified=1",
        &base,
        &head,
        "--",
        "impact/",
        "tests/fixtures/",
    ])?;
    if diff.is_empty() {
        println!("No committed snapshot or scenario changes.");
    } else {
        print!("{diff}");
    }
    Ok(())
}

fn quality_totals(rev: &str) -> Result<BTreeMap<String, i64>> {
    let file = "impact/quality.yaml";
    let mut totals = BTreeMap::new();
    if !git(&["ls-tree", "--name-only", rev, "--", file])?.is_empty() {
        let yaml = git(&["show", &format!("{rev}:{file}")])?;
        let packages: BTreeMap<String, BTreeMap<String, i64>> = serde_yaml_ng::from_str(&yaml)?;
        for metrics in packages.into_values() {
            for (name, value) in metrics {
                *totals.entry(name).or_default() += value;
            }
        }
    }
    Ok(totals)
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
