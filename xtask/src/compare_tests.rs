use zeex_lint::size::{SourceSizeBands, SourceSizeSummary};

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

fn sample_source_size(over_limit: usize, warnings: usize, max_lines: usize) -> SourceSizeSummary {
    SourceSizeSummary {
        comfortable_max_lines: 500,
        acceptable_max_lines: 1_000,
        hard_max_lines: 1_500,
        total_files: 158,
        rust_files: 143,
        kotlin_files: 15,
        total_lines: 102_101,
        rust_lines: 94_739,
        kotlin_lines: 7_362,
        mean_lines: 646.21,
        median_lines: 441.5,
        max_lines,
        bands: SourceSizeBands {
            up_to_500: 85,
            lines_501_to_1000: 42,
            lines_1001_to_1500: warnings,
            over_1500: over_limit,
        },
        warning_files: warnings,
        over_limit_files: over_limit,
    }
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
        source_size: Some(sample_source_size(16, 15, 3_556)),
        contracts: Some(sample_contracts(2, "aaaaaaa000", &["open_tab"])),
        dependencies: Some(DependenciesSnapshot::default()),
        perf_counters: BTreeMap::from([("stream_copy.files_copied".to_owned(), "1".to_owned())]),
    };
    let rendered = render_markdown("1111111aaaa", "2222222bbbb", &state, &state, &[], "")?;
    assert!(rendered.starts_with(MARKER));
    assert!(rendered.contains("Comparing `1111111` -> `2222222`"));
    assert!(rendered.contains("No committed `impact/` or `tests/fixtures/` changes."));
    assert!(!rendered.contains("<details>"));
    Ok(())
}

#[test]
fn markdown_summarizes_quality_source_sizes_contracts_dependencies_counters_and_fixtures() -> Result
{
    let before = SnapshotState {
        quality: sample_quality(1000, 20, 0),
        source_size: Some(sample_source_size(16, 15, 3_556)),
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
        source_size: Some(sample_source_size(14, 16, 2_921)),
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
    assert!(rendered.contains("### Source file sizes (Rust and Kotlin)"));
    assert!(rendered.contains("| Maximum lines per file | 3556 | 2921 | -635 |"));
    assert!(rendered.contains("| Over-limit files | 16 | 14 (!) | -2 |"));
    assert!(rendered.contains("| Warning files | 15 | 16 | +1 |"));
    assert!(rendered.contains("Contract version: `0.1.0` -> `0.2.0`"));
    assert!(rendered.contains("Commands added (1): `session`"));
    assert!(rendered.contains("`zeex-core` added: `normal/sha2`"));
    assert!(rendered.contains("Android catalog added (1): `androidx.compose.ui:ui`"));
    assert!(rendered.contains("| `directory_128.entries_returned` | 128 | 256 | +128 |"));
    assert!(rendered.contains("- `tests/fixtures/sessions/back-and-restore.yaml` (modified)"));
    assert!(rendered.contains("<details>"));

    let text = render_text("aaaaaaa000", "bbbbbbb111", &before, &after, "")?;
    assert!(text.contains("Owned Rust and Kotlin files"));
    assert!(text.contains("over_limit_files"));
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
        source_size: Some(sample_source_size(16, 15, 3_556)),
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
    assert!(rendered.contains("| Owned source files | - | 158 | - |"));
    Ok(())
}
