use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use serde::Deserialize;
use serde_yaml_ng::Value;

use crate::{Result, git, revision};

pub(crate) const MARKER: &str = "<!-- zeex-pr-impact -->";
const MAX_COMMENT_BYTES: usize = 60_000;
const QUALITY_METRICS: [(&str, &str); 7] = [
    ("rust_files", "Rust files"),
    ("rust_lines_including_tests", "Rust lines (incl. tests)"),
    ("test_functions", "Test functions"),
    ("ignored_tests", "Ignored tests"),
    ("unsafe_blocks", "Unsafe blocks"),
    ("unsafe_declarations", "Unsafe declarations"),
    ("unsafe_exports", "Unsafe exports"),
];

#[derive(Default)]
struct SnapshotState {
    quality: BTreeMap<String, BTreeMap<String, i64>>,
    contracts: Option<ContractsSnapshot>,
    dependencies: Option<DependenciesSnapshot>,
    perf_counters: BTreeMap<String, String>,
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
struct ContractsSnapshot {
    version: ContractVersion,
    schemas: usize,
    #[serde(default)]
    protocol: BTreeSet<String>,
    #[serde(default)]
    websocket_events_version: Option<String>,
    schema_sha256: String,
    #[serde(default)]
    commands: BTreeSet<String>,
    #[serde(default)]
    events: BTreeSet<String>,
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
struct ContractVersion {
    major: u64,
    minor: u64,
    patch: u64,
}

impl ContractVersion {
    fn display(&self) -> String {
        format!("{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
struct DependenciesSnapshot {
    #[serde(default)]
    cargo_direct: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    platforms: PlatformDependencies,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
struct PlatformDependencies {
    #[serde(default)]
    android_library_catalog: BTreeSet<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    web_dependencies: BTreeMap<String, String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    web_dev_dependencies: BTreeMap<String, String>,
}

#[derive(Debug, PartialEq, Eq)]
struct FixtureChange {
    status: String,
    path: String,
}

pub(crate) fn run(base_ref: &str, head_ref: &str, markdown: bool) -> Result {
    let base = revision(base_ref)?;
    let head = revision(head_ref)?;
    let before = load_snapshot(&base)?;
    let after = load_snapshot(&head)?;
    let raw_diff = git(&[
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
    if markdown {
        let fixtures = fixture_changes(&base, &head)?;
        let report = render_markdown(&base, &head, &before, &after, &fixtures, &raw_diff)?;
        print!("{report}");
    } else {
        let report = render_text(&base, &head, &before, &after, &raw_diff)?;
        print!("{report}");
    }
    Ok(())
}

fn load_file(rev: &str, path: &str) -> Result<Option<String>> {
    if git(&["ls-tree", "--name-only", rev, "--", path])?.is_empty() {
        return Ok(None);
    }
    Ok(Some(git(&["show", &format!("{rev}:{path}")])?))
}

fn load_snapshot(rev: &str) -> Result<SnapshotState> {
    let quality = match load_file(rev, "impact/quality.yaml")? {
        Some(yaml) => serde_yaml_ng::from_str(&yaml)?,
        None => BTreeMap::new(),
    };
    let contracts = match load_file(rev, "impact/contracts.yaml")? {
        Some(yaml) => Some(serde_yaml_ng::from_str(&yaml)?),
        None => None,
    };
    let dependencies = match load_file(rev, "impact/dependencies.yaml")? {
        Some(yaml) => Some(serde_yaml_ng::from_str(&yaml)?),
        None => None,
    };
    let perf_counters = match load_file(rev, "impact/perf-counters.yaml")? {
        Some(yaml) => flatten_yaml_scalars(&yaml)?,
        None => BTreeMap::new(),
    };
    Ok(SnapshotState {
        quality,
        contracts,
        dependencies,
        perf_counters,
    })
}

fn fixture_changes(base: &str, head: &str) -> Result<Vec<FixtureChange>> {
    let status_output = git(&[
        "diff",
        "--no-ext-diff",
        "--no-color",
        "--name-status",
        base,
        head,
        "--",
        "tests/fixtures/",
    ])?;
    Ok(parse_fixture_changes(&status_output))
}

fn parse_fixture_changes(status_output: &str) -> Vec<FixtureChange> {
    let mut changes = Vec::new();
    for line in status_output.lines() {
        let mut parts = line.split('\t');
        let Some(code) = parts.next() else {
            continue;
        };
        let Some(first_path) = parts.next() else {
            continue;
        };
        let (status, path) = match code.chars().next() {
            Some('A') => ("added".to_owned(), first_path.to_owned()),
            Some('D') => ("deleted".to_owned(), first_path.to_owned()),
            Some('M') => ("modified".to_owned(), first_path.to_owned()),
            Some('R') => {
                let target = parts.next().unwrap_or(first_path);
                ("renamed".to_owned(), format!("{first_path} -> {target}"))
            }
            Some('C') => {
                let target = parts.next().unwrap_or(first_path);
                ("copied".to_owned(), format!("{first_path} -> {target}"))
            }
            _ => (code.to_owned(), first_path.to_owned()),
        };
        changes.push(FixtureChange { status, path });
    }
    changes
}

fn flatten_yaml_scalars(yaml: &str) -> Result<BTreeMap<String, String>> {
    let root: Value = serde_yaml_ng::from_str(yaml)?;
    let mut out = BTreeMap::new();
    flatten_value("", &root, &mut out);
    Ok(out)
}

fn flatten_value(prefix: &str, value: &Value, out: &mut BTreeMap<String, String>) {
    match value {
        Value::Mapping(map) => {
            for (key, nested) in map {
                let Some(key_str) = yaml_scalar_text(key) else {
                    continue;
                };
                let full_key = if prefix.is_empty() {
                    key_str
                } else {
                    format!("{prefix}.{key_str}")
                };
                flatten_value(&full_key, nested, out);
            }
        }
        Value::Sequence(items) => {
            let rendered: Vec<String> = items.iter().filter_map(yaml_scalar_text).collect();
            out.insert(prefix.to_owned(), format!("[{}]", rendered.join(", ")));
        }
        _ => {
            if let Some(text) = yaml_scalar_text(value) {
                out.insert(prefix.to_owned(), text);
            }
        }
    }
}

fn yaml_scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => Some("null".to_owned()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Number(num) => Some(num.to_string()),
        Value::String(text) => Some(text.clone()),
        Value::Mapping(_) | Value::Sequence(_) | Value::Tagged(_) => None,
    }
}

fn sum_quality(packages: &BTreeMap<String, BTreeMap<String, i64>>) -> BTreeMap<String, i64> {
    let mut totals = BTreeMap::new();
    for metrics in packages.values() {
        for (name, value) in metrics {
            *totals.entry(name.clone()).or_default() += *value;
        }
    }
    totals
}

fn render_text(
    base: &str,
    head: &str,
    before: &SnapshotState,
    after: &SnapshotState,
    raw_diff: &str,
) -> Result<String> {
    let mut out = String::new();
    writeln!(out, "Impact {base} -> {head}")?;
    let before_totals = sum_quality(&before.quality);
    let after_totals = sum_quality(&after.quality);
    if before_totals.is_empty() {
        writeln!(
            out,
            "No previous baseline. Added values are initial observations."
        )?;
    }
    if !after_totals.is_empty() {
        writeln!(
            out,
            "{:<34} {:>10} {:>10} {:>10}",
            "Rust src/ and tests/", "Before", "After", "Delta"
        )?;
        for (name, current) in after_totals {
            if let Some(previous) = before_totals.get(&name) {
                writeln!(
                    out,
                    "{name:<34} {previous:>10} {current:>10} {:+10}",
                    current - previous
                )?;
            } else {
                writeln!(out, "{name:<34} {:>10} {current:>10} {:>10}", "-", "-")?;
            }
        }
    }
    if raw_diff.is_empty() {
        writeln!(out, "No committed snapshot or scenario changes.")?;
    } else {
        out.push_str(raw_diff);
    }
    Ok(out)
}

fn short_rev(rev: &str) -> &str {
    rev.get(..7).unwrap_or(rev)
}

fn format_signed_delta(delta: i64) -> String {
    if delta == 0 {
        "0".to_owned()
    } else {
        format!("{delta:+}")
    }
}

fn format_count_delta(before: usize, after: usize) -> String {
    match after.cmp(&before) {
        std::cmp::Ordering::Greater => format!("+{}", after - before),
        std::cmp::Ordering::Less => format!("-{}", before - after),
        std::cmp::Ordering::Equal => "0".to_owned(),
    }
}

fn render_markdown(
    base: &str,
    head: &str,
    before: &SnapshotState,
    after: &SnapshotState,
    fixtures: &[FixtureChange],
    raw_diff: &str,
) -> Result<String> {
    let mut out = String::new();
    writeln!(out, "{MARKER}")?;
    writeln!(out, "## PR Impact")?;
    writeln!(out)?;
    writeln!(
        out,
        "Comparing `{}` -> `{}`",
        short_rev(base),
        short_rev(head)
    )?;

    let first_baseline = before.quality.is_empty()
        && before.contracts.is_none()
        && before.dependencies.is_none()
        && before.perf_counters.is_empty();

    if !first_baseline && raw_diff.is_empty() && fixtures.is_empty() {
        writeln!(out)?;
        writeln!(out, "No committed `impact/` or `tests/fixtures/` changes.")?;
        return Ok(out);
    }

    if first_baseline {
        writeln!(out)?;
        writeln!(
            out,
            "No previous baseline. Added values are initial observations."
        )?;
    }

    if before.quality != after.quality {
        render_quality_markdown(&mut out, &before.quality, &after.quality)?;
    }
    if before.contracts != after.contracts {
        render_contracts_markdown(
            &mut out,
            before.contracts.as_ref(),
            after.contracts.as_ref(),
        )?;
    }
    if before.dependencies != after.dependencies {
        render_dependencies_markdown(
            &mut out,
            before.dependencies.as_ref(),
            after.dependencies.as_ref(),
        )?;
    }
    if before.perf_counters != after.perf_counters {
        render_perf_counters_markdown(&mut out, &before.perf_counters, &after.perf_counters)?;
    }
    if !fixtures.is_empty() {
        writeln!(out)?;
        writeln!(out, "### Behavioral fixtures")?;
        writeln!(out)?;
        for change in fixtures {
            writeln!(out, "- `{}` ({})", change.path, change.status)?;
        }
    }
    if !raw_diff.is_empty() {
        append_raw_diff(&mut out, raw_diff);
    }
    Ok(out)
}

fn render_quality_markdown(
    out: &mut String,
    before: &BTreeMap<String, BTreeMap<String, i64>>,
    after: &BTreeMap<String, BTreeMap<String, i64>>,
) -> Result {
    let before_totals = sum_quality(before);
    let after_totals = sum_quality(after);
    writeln!(out)?;
    writeln!(out, "### Rust code and tests")?;
    writeln!(out)?;
    writeln!(out, "| Metric | Before | After | Delta |")?;
    writeln!(out, "| --- | ---: | ---: | ---: |")?;

    let mut rendered_keys = BTreeSet::new();
    for (key, label) in QUALITY_METRICS {
        rendered_keys.insert(key);
        let current = after_totals.get(key).copied();
        let previous = before_totals.get(key).copied();
        if current.is_none() && previous.is_none() {
            continue;
        }
        write_quality_row(out, key, label, previous, current)?;
    }
    for key in before_totals.keys().chain(after_totals.keys()) {
        if rendered_keys.contains(key.as_str()) {
            continue;
        }
        rendered_keys.insert(key.as_str());
        write_quality_row(
            out,
            key,
            key,
            before_totals.get(key).copied(),
            after_totals.get(key).copied(),
        )?;
    }

    let before_crates: BTreeSet<&str> = before.keys().map(String::as_str).collect();
    let after_crates: BTreeSet<&str> = after.keys().map(String::as_str).collect();
    let added: Vec<&str> = after_crates.difference(&before_crates).copied().collect();
    let removed: Vec<&str> = before_crates.difference(&after_crates).copied().collect();
    if !added.is_empty() {
        writeln!(out)?;
        writeln!(out, "- Added workspace crates: {}", join_code(&added))?;
    }
    if !removed.is_empty() {
        if added.is_empty() {
            writeln!(out)?;
        }
        writeln!(out, "- Removed workspace crates: {}", join_code(&removed))?;
    }
    Ok(())
}

fn write_quality_row(
    out: &mut String,
    key: &str,
    label: &str,
    previous: Option<i64>,
    current: Option<i64>,
) -> Result {
    let warn = matches!(
        key,
        "ignored_tests" | "unsafe_blocks" | "unsafe_declarations" | "unsafe_exports"
    ) && current.is_some_and(|v| v > 0);
    let suffix = if warn { " (!)" } else { "" };
    match (previous, current) {
        (Some(prev), Some(curr)) => writeln!(
            out,
            "| {label} | {prev} | {curr}{suffix} | {} |",
            format_signed_delta(curr - prev)
        )?,
        (None, Some(curr)) => writeln!(out, "| {label} | - | {curr}{suffix} | - |")?,
        (Some(prev), None) => writeln!(out, "| {label} | {prev} | - | - |")?,
        (None, None) => {}
    }
    Ok(())
}

fn render_contracts_markdown(
    out: &mut String,
    before: Option<&ContractsSnapshot>,
    after: Option<&ContractsSnapshot>,
) -> Result {
    writeln!(out)?;
    writeln!(out, "### Contracts")?;
    writeln!(out)?;
    let Some(curr) = after else {
        writeln!(out, "- Removed `impact/contracts.yaml`.")?;
        return Ok(());
    };
    let Some(prev) = before else {
        writeln!(
            out,
            "- Initial contract snapshot: version `{}`, {} schemas, {} commands, {} events.",
            curr.version.display(),
            curr.schemas,
            curr.commands.len(),
            curr.events.len()
        )?;
        return Ok(());
    };

    if prev.version != curr.version {
        writeln!(
            out,
            "- Contract version: `{}` -> `{}`",
            prev.version.display(),
            curr.version.display()
        )?;
    }
    if prev.schemas != curr.schemas {
        writeln!(
            out,
            "- Schema files: {} -> {} ({})",
            prev.schemas,
            curr.schemas,
            format_count_delta(prev.schemas, curr.schemas)
        )?;
    }
    if prev.websocket_events_version != curr.websocket_events_version {
        writeln!(
            out,
            "- WebSocket events version: `{}` -> `{}`",
            prev.websocket_events_version.as_deref().unwrap_or("none"),
            curr.websocket_events_version.as_deref().unwrap_or("none")
        )?;
    }
    write_set_diff(out, "Commands", &prev.commands, &curr.commands)?;
    write_set_diff(out, "Events", &prev.events, &curr.events)?;
    write_set_diff(out, "Protocol schemas", &prev.protocol, &curr.protocol)?;
    if prev.schema_sha256 != curr.schema_sha256 {
        writeln!(
            out,
            "- Schema SHA-256 changed (`{}` -> `{}`).",
            short_rev(&prev.schema_sha256),
            short_rev(&curr.schema_sha256)
        )?;
    }
    Ok(())
}

fn render_dependencies_markdown(
    out: &mut String,
    before: Option<&DependenciesSnapshot>,
    after: Option<&DependenciesSnapshot>,
) -> Result {
    writeln!(out)?;
    writeln!(out, "### Dependencies")?;
    writeln!(out)?;
    let Some(curr) = after else {
        writeln!(out, "- Removed `impact/dependencies.yaml`.")?;
        return Ok(());
    };
    let empty = DependenciesSnapshot::default();
    let prev = before.unwrap_or(&empty);

    let mut all_crates = BTreeSet::new();
    all_crates.extend(prev.cargo_direct.keys().map(String::as_str));
    all_crates.extend(curr.cargo_direct.keys().map(String::as_str));

    let mut any_line = false;
    for crate_name in all_crates {
        let prev_deps = prev.cargo_direct.get(crate_name);
        let curr_deps = curr.cargo_direct.get(crate_name);
        if prev_deps == curr_deps {
            continue;
        }
        any_line = true;
        match (prev_deps, curr_deps) {
            (None, Some(added)) => {
                writeln!(
                    out,
                    "- Added crate `{crate_name}` ({} direct Cargo deps).",
                    added.len()
                )?;
            }
            (Some(_), None) => {
                writeln!(out, "- Removed crate `{crate_name}`.")?;
            }
            (Some(old_set), Some(new_set)) => {
                let added: Vec<&str> = new_set.difference(old_set).map(String::as_str).collect();
                let removed: Vec<&str> = old_set.difference(new_set).map(String::as_str).collect();
                if !added.is_empty() {
                    writeln!(out, "- `{crate_name}` added: {}", join_code(&added))?;
                }
                if !removed.is_empty() {
                    writeln!(out, "- `{crate_name}` removed: {}", join_code(&removed))?;
                }
            }
            (None, None) => {}
        }
    }

    if prev.platforms.android_library_catalog != curr.platforms.android_library_catalog {
        any_line = true;
        write_set_diff(
            out,
            "Android catalog",
            &prev.platforms.android_library_catalog,
            &curr.platforms.android_library_catalog,
        )?;
    }

    let prev_web: BTreeSet<String> = prev.platforms.web_dependencies.keys().cloned().collect();
    let curr_web: BTreeSet<String> = curr.platforms.web_dependencies.keys().cloned().collect();
    if prev_web != curr_web {
        any_line = true;
        write_set_diff(out, "Web dependencies", &prev_web, &curr_web)?;
    }

    let prev_web_dev: BTreeSet<String> = prev
        .platforms
        .web_dev_dependencies
        .keys()
        .cloned()
        .collect();
    let curr_web_dev: BTreeSet<String> = curr
        .platforms
        .web_dev_dependencies
        .keys()
        .cloned()
        .collect();
    if prev_web_dev != curr_web_dev {
        any_line = true;
        write_set_diff(out, "Web dev dependencies", &prev_web_dev, &curr_web_dev)?;
    }

    if !any_line {
        writeln!(
            out,
            "- Formatting-only change in `impact/dependencies.yaml`."
        )?;
    }
    Ok(())
}

fn render_perf_counters_markdown(
    out: &mut String,
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> Result {
    writeln!(out)?;
    writeln!(out, "### Execution counters and limits")?;
    writeln!(out)?;
    writeln!(out, "| Metric | Before | After | Delta |")?;
    writeln!(out, "| --- | ---: | ---: | ---: |")?;

    let mut keys = BTreeSet::new();
    keys.extend(before.keys().map(String::as_str));
    keys.extend(after.keys().map(String::as_str));

    for key in keys {
        let prev = before.get(key);
        let curr = after.get(key);
        if prev == curr {
            continue;
        }
        let delta = match (
            prev.and_then(|value| value.parse::<i64>().ok()),
            curr.and_then(|value| value.parse::<i64>().ok()),
        ) {
            (Some(old), Some(new)) => format_signed_delta(new - old),
            _ => "-".to_owned(),
        };
        writeln!(
            out,
            "| `{key}` | {} | {} | {delta} |",
            prev.map_or("-", String::as_str),
            curr.map_or("-", String::as_str)
        )?;
    }
    Ok(())
}

fn write_set_diff(
    out: &mut String,
    label: &str,
    before: &BTreeSet<String>,
    after: &BTreeSet<String>,
) -> Result {
    let added: Vec<&str> = after.difference(before).map(String::as_str).collect();
    let removed: Vec<&str> = before.difference(after).map(String::as_str).collect();
    if !added.is_empty() {
        writeln!(
            out,
            "- {label} added ({}): {}",
            added.len(),
            join_code(&added)
        )?;
    }
    if !removed.is_empty() {
        writeln!(
            out,
            "- {label} removed ({}): {}",
            removed.len(),
            join_code(&removed)
        )?;
    }
    Ok(())
}

fn join_code(items: &[&str]) -> String {
    items
        .iter()
        .map(|item| format!("`{item}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn append_raw_diff(out: &mut String, raw_diff: &str) {
    let header = "\n<details>\n<summary>Raw YAML and fixture diff</summary>\n\n````diff\n";
    let footer = "````\n</details>\n";
    let truncation_note = "\n... (diff truncated to fit GitHub comment size limits)\n";
    let overhead = header.len() + footer.len() + truncation_note.len();
    let budget = MAX_COMMENT_BYTES.saturating_sub(out.len() + overhead);

    out.push_str(header);
    if raw_diff.len() <= budget {
        out.push_str(raw_diff);
        if !raw_diff.ends_with('\n') {
            out.push('\n');
        }
    } else {
        let mut end = budget.min(raw_diff.len());
        while end > 0 && !raw_diff.is_char_boundary(end) {
            end -= 1;
        }
        let slice = raw_diff.get(..end).unwrap_or("");
        let trimmed = slice
            .rfind('\n')
            .and_then(|pos| slice.get(..pos))
            .unwrap_or(slice);
        out.push_str(trimmed);
        out.push_str(truncation_note);
    }
    out.push_str(footer);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_quality(
        lines: i64,
        tests: i64,
        unsafe_blocks: i64,
    ) -> BTreeMap<String, BTreeMap<String, i64>> {
        BTreeMap::from([(
            "zeex-core".to_owned(),
            BTreeMap::from([
                ("rust_files".to_owned(), 48),
                ("rust_lines_including_tests".to_owned(), lines),
                ("test_functions".to_owned(), tests),
                ("ignored_tests".to_owned(), 0),
                ("unsafe_blocks".to_owned(), unsafe_blocks),
            ]),
        )])
    }

    fn sample_contracts(minor: u64, sha: &str, commands: &[&str]) -> ContractsSnapshot {
        ContractsSnapshot {
            version: ContractVersion {
                major: 0,
                minor,
                patch: 0,
            },
            schemas: 60 + commands.len(),
            protocol: BTreeSet::from(["api-envelope.schema.json".to_owned()]),
            websocket_events_version: Some("1".to_owned()),
            schema_sha256: sha.to_owned(),
            commands: commands.iter().map(|s| (*s).to_owned()).collect(),
            events: BTreeSet::from(["tab_opened".to_owned()]),
        }
    }

    #[test]
    fn markdown_reports_empty_state_when_no_impact_or_fixtures_changed() -> Result {
        let state = SnapshotState {
            quality: sample_quality(1000, 20, 0),
            contracts: Some(sample_contracts(2, "aaaaaaa000", &["open_tab"])),
            dependencies: Some(DependenciesSnapshot::default()),
            perf_counters: BTreeMap::from([(
                "stream_copy.files_copied".to_owned(),
                "1".to_owned(),
            )]),
        };
        let rendered = render_markdown("1111111aaaa", "2222222bbbb", &state, &state, &[], "")?;
        assert!(rendered.starts_with(MARKER));
        assert!(rendered.contains("Comparing `1111111` -> `2222222`"));
        assert!(rendered.contains("No committed `impact/` or `tests/fixtures/` changes."));
        assert!(!rendered.contains("<details>"));
        Ok(())
    }

    #[test]
    fn markdown_summarizes_quality_contracts_dependencies_counters_and_fixtures() -> Result {
        let before = SnapshotState {
            quality: sample_quality(1000, 20, 0),
            contracts: Some(sample_contracts(1, "1111111aaaa", &["open_tab"])),
            dependencies: Some(DependenciesSnapshot {
                cargo_direct: BTreeMap::from([(
                    "zeex-core".to_owned(),
                    BTreeSet::from(["normal/serde".to_owned()]),
                )]),
                platforms: PlatformDependencies {
                    android_library_catalog: BTreeSet::from(["androidx.core:core-ktx".to_owned()]),
                    ..PlatformDependencies::default()
                },
            }),
            perf_counters: BTreeMap::from([(
                "directory_128.entries_returned".to_owned(),
                "128".to_owned(),
            )]),
        };
        let after = SnapshotState {
            quality: sample_quality(1050, 22, 1),
            contracts: Some(sample_contracts(2, "2222222bbbb", &["open_tab", "session"])),
            dependencies: Some(DependenciesSnapshot {
                cargo_direct: BTreeMap::from([(
                    "zeex-core".to_owned(),
                    BTreeSet::from(["normal/serde".to_owned(), "normal/sha2".to_owned()]),
                )]),
                platforms: PlatformDependencies {
                    android_library_catalog: BTreeSet::from([
                        "androidx.core:core-ktx".to_owned(),
                        "androidx.compose.ui:ui".to_owned(),
                    ]),
                    ..PlatformDependencies::default()
                },
            }),
            perf_counters: BTreeMap::from([(
                "directory_128.entries_returned".to_owned(),
                "256".to_owned(),
            )]),
        };
        let fixtures = parse_fixture_changes("M\ttests/fixtures/sessions/back-and-restore.yaml\n");
        let rendered = render_markdown(
            "aaaaaaa000",
            "bbbbbbb111",
            &before,
            &after,
            &fixtures,
            "diff --git a/impact/quality.yaml b/impact/quality.yaml\n+rust_lines_including_tests: 1050\n",
        )?;
        assert!(rendered.contains("| Rust lines (incl. tests) | 1000 | 1050 | +50 |"));
        assert!(rendered.contains("| Unsafe blocks | 0 | 1 (!) | +1 |"));
        assert!(rendered.contains("Contract version: `0.1.0` -> `0.2.0`"));
        assert!(rendered.contains("Commands added (1): `session`"));
        assert!(rendered.contains("`zeex-core` added: `normal/sha2`"));
        assert!(rendered.contains("Android catalog added (1): `androidx.compose.ui:ui`"));
        assert!(rendered.contains("| `directory_128.entries_returned` | 128 | 256 | +128 |"));
        assert!(rendered.contains("- `tests/fixtures/sessions/back-and-restore.yaml` (modified)"));
        assert!(rendered.contains("<details>"));
        Ok(())
    }

    #[test]
    fn markdown_truncates_oversized_raw_diff_within_github_comment_budget() -> Result {
        let before = SnapshotState::default();
        let after = SnapshotState {
            quality: sample_quality(500, 10, 0),
            ..SnapshotState::default()
        };
        let huge_diff = "+line_of_diff_content\n".repeat(4_000);
        let rendered = render_markdown("aaaaaaa", "bbbbbbb", &before, &after, &[], &huge_diff)?;
        assert!(rendered.len() <= MAX_COMMENT_BYTES);
        assert!(rendered.contains("diff truncated to fit GitHub comment size limits"));
        assert!(rendered.ends_with("````\n</details>\n"));
        Ok(())
    }

    #[test]
    fn markdown_compares_legacy_pre_migration_workspace_snapshot() -> Result {
        let legacy_deps: DependenciesSnapshot = serde_yaml_ng::from_str(concat!(
            "cargo_direct:\n",
            "  zeex-core:\n",
            "  - normal/ts-rs\n",
            "  - normal/uniffi\n",
            "  zeex-uniffi:\n",
            "  - normal/uniffi\n",
            "platforms:\n",
            "  android_library_catalog:\n",
            "  - net.java.dev.jna:jna\n",
            "  web_dependencies: null\n",
            "  web_dev_dependencies:\n",
            "    esbuild: 0.28.2\n",
            "    typescript: 6.0.3\n",
        ))?;
        let native_deps: DependenciesSnapshot = serde_yaml_ng::from_str(concat!(
            "cargo_direct:\n",
            "  zeex-android:\n",
            "  - normal/jni\n",
            "  zeex-core:\n",
            "  - normal/serde\n",
            "platforms:\n",
            "  android_library_catalog: []\n",
        ))?;
        let before = SnapshotState {
            quality: sample_quality(1000, 20, 0),
            dependencies: Some(legacy_deps),
            ..SnapshotState::default()
        };
        let mut after_quality = sample_quality(1100, 25, 0);
        after_quality.insert(
            "zeex-android".to_owned(),
            BTreeMap::from([
                ("rust_files".to_owned(), 4),
                ("rust_lines_including_tests".to_owned(), 600),
                ("test_functions".to_owned(), 5),
                ("ignored_tests".to_owned(), 0),
                ("unsafe_blocks".to_owned(), 0),
                ("unsafe_declarations".to_owned(), 0),
                ("unsafe_exports".to_owned(), 1),
            ]),
        );
        let after = SnapshotState {
            quality: after_quality,
            dependencies: Some(native_deps),
            ..SnapshotState::default()
        };
        let rendered = render_markdown(
            "d3d857c000",
            "9acd0a5000",
            &before,
            &after,
            &[],
            "diff --git a/impact/dependencies.yaml b/impact/dependencies.yaml\n",
        )?;
        assert!(rendered.contains("Added workspace crates: `zeex-android`"));
        assert!(rendered.contains("Removed crate `zeex-uniffi`."));
        assert!(rendered.contains("Android catalog removed (1): `net.java.dev.jna:jna`"));
        assert!(rendered.contains("Web dev dependencies removed (2): `esbuild`, `typescript`"));
        assert!(rendered.contains("| Unsafe exports | - | 1 (!) | - |"));
        Ok(())
    }
}
