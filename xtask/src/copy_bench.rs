use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::json;
use zeex_core::{
    ClientKind, ClipboardMode, CoreCommand, CoreEvent, CoreRuntime, MountedVolumeSpec,
    SessionAction, SessionId, VolumeId,
};

use crate::Result;

#[derive(Serialize)]
struct CopyMetric {
    samples_ms: Vec<f64>,
    median_ms: f64,
    bytes: u64,
    median_mib_per_sec: f64,
}

struct BenchDirGuard(PathBuf);

impl Drop for BenchDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn create_large_file(path: &Path, total_bytes: u64) -> Result {
    let mut file = File::create(path)?;
    let chunk = vec![0xA5_u8; 1024 * 1024];
    let mut remaining = total_bytes;
    while remaining > 0 {
        let to_write = usize::try_from(remaining.min(chunk.len() as u64)).unwrap_or(chunk.len());
        if let Some(slice) = chunk.get(..to_write) {
            file.write_all(slice)?;
        }
        remaining = remaining.saturating_sub(to_write as u64);
    }
    file.sync_all()?;
    Ok(())
}

fn populate_small_tree(
    root: &Path,
    dirs: usize,
    files_per_dir: usize,
    file_bytes: usize,
) -> Result<u64> {
    fs::create_dir_all(root)?;
    let payload = vec![0x5A_u8; file_bytes];
    let mut total_bytes = 0_u64;
    for d in 0..dirs {
        let sub = root.join(format!("branch_{:02}/nested_{:02}", d / 4, d % 4));
        fs::create_dir_all(&sub)?;
        for f in 0..files_per_dir {
            fs::write(sub.join(format!("file_{f:04}.bin")), &payload)?;
            total_bytes = total_bytes.saturating_add(file_bytes as u64);
        }
    }
    Ok(total_bytes)
}

fn populate_batch_files(
    root: &Path,
    count: usize,
    file_bytes: usize,
) -> Result<(Vec<String>, u64)> {
    fs::create_dir_all(root)?;
    let payload = vec![0x3C_u8; file_bytes];
    let mut names = Vec::with_capacity(count);
    let mut total_bytes = 0_u64;
    for idx in 0..count {
        let name = format!("batch_{idx:04}.bin");
        fs::write(root.join(&name), &payload)?;
        names.push(name);
        total_bytes = total_bytes.saturating_add(file_bytes as u64);
    }
    Ok((names, total_bytes))
}

#[allow(clippy::cast_precision_loss)]
fn compute_metric(raw_micros: &[u128], bytes: u64) -> Result<CopyMetric> {
    let mut sorted = raw_micros.to_vec();
    sorted.sort_unstable();
    let center_micros = *sorted.get(sorted.len() / 2).ok_or("no timing samples")?;
    let samples_ms: Vec<f64> = raw_micros.iter().map(|&us| us as f64 / 1_000.0).collect();
    let median_ms = center_micros as f64 / 1_000.0;
    let median_secs = (center_micros as f64) / 1_000_000.0;
    let mib = (bytes as f64) / (1024.0 * 1024.0);
    let median_mib_per_sec = if median_secs > 0.0 {
        mib / median_secs
    } else {
        0.0
    };
    Ok(CopyMetric {
        samples_ms,
        median_ms,
        bytes,
        median_mib_per_sec,
    })
}

fn run_cross_volume_paste(
    source_root: &Path,
    dest_root: &Path,
    source_paths: &[String],
    dest_dir: &str,
) -> Result<u128> {
    let src_spec = MountedVolumeSpec::primary(source_root);
    let dst_spec = MountedVolumeSpec {
        volume_id: VolumeId::new("sdcard")?,
        label: String::from("SD Card"),
        root_path: dest_root.to_path_buf(),
        is_primary: false,
        removable: true,
        capacity: None,
    };
    let mut runtime = CoreRuntime::open_volumes(vec![src_spec, dst_spec])?;
    let session_id = SessionId::new("copy-bench")?;
    runtime
        .sessions_mut()
        .create_session(session_id.clone(), ClientKind::Cli)?;
    let _ = runtime.execute(CoreCommand::SetClipboard {
        session_id: session_id.clone(),
        mode: ClipboardMode::Copy,
        paths: source_paths.to_vec(),
    })?;
    let _ = runtime.execute(CoreCommand::Session {
        session_id: session_id.clone(),
        action: SessionAction::SwitchVolume {
            volume_id: VolumeId::new("sdcard")?,
        },
    })?;
    let start = Instant::now();
    let event = runtime.execute(CoreCommand::PasteClipboard {
        session_id,
        destination_dir: dest_dir.to_owned(),
        conflict_resolution: None,
    })?;
    let elapsed_us = start.elapsed().as_micros();
    match event {
        CoreEvent::TransferCompleted { .. } => Ok(elapsed_us),
        other => Err(format!("unexpected paste event during copy bench: {other:?}").into()),
    }
}

pub(crate) struct CopyBenchConfig {
    pub(crate) label: String,
    pub(crate) source_root: Option<PathBuf>,
    pub(crate) dest_root: Option<PathBuf>,
    pub(crate) large_file_mib: u64,
    pub(crate) small_dirs: usize,
    pub(crate) small_files_per_dir: usize,
    pub(crate) batch_files: usize,
    pub(crate) samples: usize,
    pub(crate) report_path: Option<PathBuf>,
}

fn run_copy_samples(
    src_parent: &Path,
    dst_parent: &Path,
    run_id: &str,
    samples: usize,
    large_rel: &str,
    small_tree_rel: &str,
    batch_rels: &[String],
) -> Result<(Vec<u128>, Vec<u128>, Vec<u128>)> {
    let mut large_samples = Vec::with_capacity(samples);
    let mut small_samples = Vec::with_capacity(samples);
    let mut batch_samples = Vec::with_capacity(samples);

    for sample in 0..samples {
        let dest_sub = format!("{run_id}/run_{sample}");
        fs::create_dir_all(dst_parent.join(&dest_sub))?;

        let large_us = run_cross_volume_paste(
            src_parent,
            dst_parent,
            std::slice::from_ref(&large_rel.to_owned()),
            &dest_sub,
        )?;
        large_samples.push(large_us);
        let _ = fs::remove_file(dst_parent.join(&dest_sub).join("large_video.bin"));

        let small_us = run_cross_volume_paste(
            src_parent,
            dst_parent,
            std::slice::from_ref(&small_tree_rel.to_owned()),
            &dest_sub,
        )?;
        small_samples.push(small_us);
        let _ = fs::remove_dir_all(dst_parent.join(&dest_sub).join("small_tree"));

        let batch_us = run_cross_volume_paste(src_parent, dst_parent, batch_rels, &dest_sub)?;
        batch_samples.push(batch_us);
        let _ = fs::remove_dir_all(dst_parent.join(&dest_sub));
    }
    Ok((large_samples, small_samples, batch_samples))
}

pub(crate) fn run(config: &CopyBenchConfig) -> Result {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let run_id = format!("zeex-copy-bench-{}-{stamp}", process::id());

    let default_base = PathBuf::from("temp").join(&run_id);
    let src_parent = config
        .source_root
        .clone()
        .unwrap_or_else(|| default_base.join("src"));
    let dst_parent = config
        .dest_root
        .clone()
        .unwrap_or_else(|| default_base.join("dst"));

    let src_bench_dir = src_parent.join(&run_id);
    let dst_bench_dir = dst_parent.join(&run_id);
    fs::create_dir_all(&src_bench_dir)?;
    fs::create_dir_all(&dst_bench_dir)?;
    let _src_guard = BenchDirGuard(src_bench_dir.clone());
    let _dst_guard = BenchDirGuard(dst_bench_dir.clone());
    let _default_guard = config
        .source_root
        .is_none()
        .then(|| BenchDirGuard(default_base));

    let large_bytes = config.large_file_mib.saturating_mul(1024 * 1024);
    let large_rel = format!("{run_id}/large_video.bin");
    create_large_file(&src_bench_dir.join("large_video.bin"), large_bytes)?;

    let small_tree_rel = format!("{run_id}/small_tree");
    let small_bytes = populate_small_tree(
        &src_bench_dir.join("small_tree"),
        config.small_dirs,
        config.small_files_per_dir,
        4096,
    )?;

    let batch_dir_name = "batch_files";
    let (batch_names, batch_bytes) = populate_batch_files(
        &src_bench_dir.join(batch_dir_name),
        config.batch_files,
        65_536,
    )?;
    let batch_rels: Vec<String> = batch_names
        .iter()
        .map(|name| format!("{run_id}/{batch_dir_name}/{name}"))
        .collect();

    let (large_samples, small_samples, batch_samples) = run_copy_samples(
        &src_parent,
        &dst_parent,
        &run_id,
        config.samples,
        &large_rel,
        &small_tree_rel,
        &batch_rels,
    )?;

    let report = json!({
        "label": config.label,
        "head": crate::revision("HEAD").ok(),
        "dirty": crate::git(&["status", "--porcelain"]).ok().map(|s| !s.is_empty()),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "samples": config.samples,
        "source_root": src_parent.display().to_string(),
        "dest_root": dst_parent.display().to_string(),
        "configured_stream_buffer_bytes": zeex_core::STREAM_COPY_BUFFER_BYTES,
        "configured_transfer_buffer_bytes": zeex_core::TRANSFER_COPY_BUFFER_BYTES,
        "large_file": compute_metric(&large_samples, large_bytes)?,
        "small_tree": {
            "dirs": config.small_dirs,
            "files_per_dir": config.small_files_per_dir,
            "total_files": config.small_dirs * config.small_files_per_dir,
            "metric": compute_metric(&small_samples, small_bytes)?,
        },
        "batch_files": {
            "count": config.batch_files,
            "file_bytes": 65_536,
            "metric": compute_metric(&batch_samples, batch_bytes)?,
        },
    });

    let output_path = config
        .report_path
        .clone()
        .unwrap_or_else(|| PathBuf::from(format!("temp/reports/copy-bench-{}.json", config.label)));
    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let content = serde_json::to_string_pretty(&report)?;
    fs::write(&output_path, &content)?;
    println!("{}\n{content}", output_path.display());
    Ok(())
}
