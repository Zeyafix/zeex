use std::fmt::Write;

use zeex_lint::size::SourceSizeSummary;

use crate::Result;

fn format_count_delta(before: usize, after: usize) -> String {
    match after.cmp(&before) {
        std::cmp::Ordering::Greater => format!("+{}", after - before),
        std::cmp::Ordering::Less => format!("-{}", before - after),
        std::cmp::Ordering::Equal => "0".to_owned(),
    }
}

fn format_float_delta(delta: f64, decimals: usize) -> String {
    let threshold = if decimals == 2 { 0.005 } else { 0.05 };
    if delta.abs() < threshold {
        format!("{:.decimals$}", 0.0)
    } else {
        format!("{delta:+.decimals$}")
    }
}

fn write_text_usize_row(
    out: &mut String,
    label: &str,
    previous: Option<usize>,
    current: usize,
) -> Result {
    match previous {
        Some(prev) => writeln!(
            out,
            "{label:<34} {prev:>10} {current:>10} {:>10}",
            format_count_delta(prev, current)
        )?,
        None => writeln!(out, "{label:<34} {:>10} {current:>10} {:>10}", "-", "-")?,
    }
    Ok(())
}

fn write_text_float_row(
    out: &mut String,
    label: &str,
    previous: Option<f64>,
    current: f64,
    decimals: usize,
) -> Result {
    match previous {
        Some(prev) => writeln!(
            out,
            "{label:<34} {prev:>10.decimals$} {current:>10.decimals$} {:>10}",
            format_float_delta(current - prev, decimals)
        )?,
        None => writeln!(
            out,
            "{label:<34} {:>10} {current:>10.decimals$} {:>10}",
            "-", "-"
        )?,
    }
    Ok(())
}

pub(crate) fn render_source_size_text(
    out: &mut String,
    before: Option<&SourceSizeSummary>,
    after: &SourceSizeSummary,
) -> Result {
    writeln!(
        out,
        "{:<34} {:>10} {:>10} {:>10}",
        "Owned Rust and Kotlin files", "Before", "After", "Delta"
    )?;
    let count_rows = [
        (
            "total_files",
            before.map(|s| s.total_files),
            after.total_files,
        ),
        ("rust_files", before.map(|s| s.rust_files), after.rust_files),
        (
            "kotlin_files",
            before.map(|s| s.kotlin_files),
            after.kotlin_files,
        ),
        (
            "total_lines",
            before.map(|s| s.total_lines),
            after.total_lines,
        ),
        ("max_lines", before.map(|s| s.max_lines), after.max_lines),
        (
            "bands.up_to_500",
            before.map(|s| s.bands.up_to_500),
            after.bands.up_to_500,
        ),
        (
            "bands.lines_501_to_1000",
            before.map(|s| s.bands.lines_501_to_1000),
            after.bands.lines_501_to_1000,
        ),
        (
            "bands.lines_1001_to_1500",
            before.map(|s| s.bands.lines_1001_to_1500),
            after.bands.lines_1001_to_1500,
        ),
        (
            "bands.over_1500",
            before.map(|s| s.bands.over_1500),
            after.bands.over_1500,
        ),
        (
            "warning_files",
            before.map(|s| s.warning_files),
            after.warning_files,
        ),
        (
            "over_limit_files",
            before.map(|s| s.over_limit_files),
            after.over_limit_files,
        ),
    ];
    for (label, previous, current) in count_rows {
        write_text_usize_row(out, label, previous, current)?;
    }
    write_text_float_row(
        out,
        "mean_lines",
        before.map(|s| s.mean_lines),
        after.mean_lines,
        2,
    )?;
    write_text_float_row(
        out,
        "median_lines",
        before.map(|s| s.median_lines),
        after.median_lines,
        1,
    )?;
    Ok(())
}

fn write_markdown_usize_row(
    out: &mut String,
    label: &str,
    previous: Option<usize>,
    current: usize,
    warn_nonzero: bool,
) -> Result {
    let suffix = if warn_nonzero && current > 0 {
        " (!)"
    } else {
        ""
    };
    match previous {
        Some(prev) => writeln!(
            out,
            "| {label} | {prev} | {current}{suffix} | {} |",
            format_count_delta(prev, current)
        )?,
        None => writeln!(out, "| {label} | - | {current}{suffix} | - |")?,
    }
    Ok(())
}

fn write_markdown_float_row(
    out: &mut String,
    label: &str,
    previous: Option<f64>,
    current: f64,
    decimals: usize,
) -> Result {
    match previous {
        Some(prev) => writeln!(
            out,
            "| {label} | {prev:.decimals$} | {current:.decimals$} | {} |",
            format_float_delta(current - prev, decimals)
        )?,
        None => writeln!(out, "| {label} | - | {current:.decimals$} | - |")?,
    }
    Ok(())
}

fn write_markdown_rows(out: &mut String, rows: &[(&str, Option<usize>, usize, bool)]) -> Result {
    for &(label, prev, current, warn) in rows {
        write_markdown_usize_row(out, label, prev, current, warn)?;
    }
    Ok(())
}

fn render_markdown_totals(
    out: &mut String,
    before: Option<&SourceSizeSummary>,
    curr: &SourceSizeSummary,
) -> Result {
    write_markdown_rows(
        out,
        &[
            (
                "Owned source files",
                before.map(|s| s.total_files),
                curr.total_files,
                false,
            ),
            (
                "Rust files",
                before.map(|s| s.rust_files),
                curr.rust_files,
                false,
            ),
            (
                "Kotlin files",
                before.map(|s| s.kotlin_files),
                curr.kotlin_files,
                false,
            ),
            (
                "Owned source lines (incl. tests)",
                before.map(|s| s.total_lines),
                curr.total_lines,
                false,
            ),
            (
                "Rust lines",
                before.map(|s| s.rust_lines),
                curr.rust_lines,
                false,
            ),
            (
                "Kotlin lines",
                before.map(|s| s.kotlin_lines),
                curr.kotlin_lines,
                false,
            ),
        ],
    )?;
    write_markdown_float_row(
        out,
        "Mean lines per file",
        before.map(|s| s.mean_lines),
        curr.mean_lines,
        2,
    )?;
    write_markdown_float_row(
        out,
        "Median lines per file",
        before.map(|s| s.median_lines),
        curr.median_lines,
        1,
    )
}

fn render_markdown_bands(
    out: &mut String,
    before: Option<&SourceSizeSummary>,
    curr: &SourceSizeSummary,
) -> Result {
    write_markdown_rows(
        out,
        &[
            (
                "Maximum lines per file",
                before.map(|s| s.max_lines),
                curr.max_lines,
                false,
            ),
            (
                "Files 1-500 lines (comfortable)",
                before.map(|s| s.bands.up_to_500),
                curr.bands.up_to_500,
                false,
            ),
            (
                "Files 501-1,000 lines (acceptable)",
                before.map(|s| s.bands.lines_501_to_1000),
                curr.bands.lines_501_to_1000,
                false,
            ),
            (
                "Files 1,001-1,500 lines (review warning)",
                before.map(|s| s.bands.lines_1001_to_1500),
                curr.bands.lines_1001_to_1500,
                false,
            ),
            (
                "Files above 1,500 lines (over limit)",
                before.map(|s| s.bands.over_1500),
                curr.bands.over_1500,
                true,
            ),
            (
                "Warning files",
                before.map(|s| s.warning_files),
                curr.warning_files,
                false,
            ),
            (
                "Over-limit files",
                before.map(|s| s.over_limit_files),
                curr.over_limit_files,
                true,
            ),
        ],
    )
}

pub(crate) fn render_source_size_markdown(
    out: &mut String,
    before: Option<&SourceSizeSummary>,
    after: Option<&SourceSizeSummary>,
) -> Result {
    writeln!(out)?;
    writeln!(out, "### Source file sizes (Rust and Kotlin)")?;
    writeln!(out)?;
    let Some(curr) = after else {
        writeln!(out, "- Removed `impact/source-size.yaml`.")?;
        return Ok(());
    };
    writeln!(out, "| Metric | Before | After | Delta |")?;
    writeln!(out, "| --- | ---: | ---: | ---: |")?;
    render_markdown_totals(out, before, curr)?;
    render_markdown_bands(out, before, curr)
}
