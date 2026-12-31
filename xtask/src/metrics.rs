use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use syn::visit::{self, Visit};
use zeex_core::contract_export::render_json_schema_files;
use zeex_lint::size::{collect_source_inventory, count_physical_lines};

use crate::Result;

#[derive(Deserialize)]
struct Workspace {
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    manifest_path: PathBuf,
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    kind: Option<String>,
}

const UNSAFE_ADAPTER_PACKAGES: &[&str] = &["zeex-android", "zeex-windows"];
const RETIRED_EXTERNAL_CRATES: &[&str] = &["ts-rs", "uniffi"];
const FORBIDDEN_CORE_EXTERNAL_CRATES: &[&str] = &[
    "axum",
    "hyper",
    "hyper-util",
    "jni",
    "rustls",
    "tokio",
    "tokio-rustls",
    "tokio-tungstenite",
    "tower",
    "windows",
    "windows-sys",
];
const FORBIDDEN_UI_EXTERNAL_CRATES: &[&str] = &[
    "axum",
    "cap-std",
    "http",
    "http-body-util",
    "hyper",
    "hyper-util",
    "jni",
    "reqwest",
    "rustix",
    "rustls",
    "tokio",
    "tokio-rustls",
    "tokio-tungstenite",
    "tower",
    "windows",
    "windows-sys",
];

#[derive(Default, Serialize)]
struct Quality {
    rust_files: usize,
    rust_lines_including_tests: usize,
    test_functions: usize,
    ignored_tests: usize,
    unsafe_blocks: usize,
    unsafe_declarations: usize,
    unsafe_exports: usize,
}

impl Quality {
    const fn total_unsafe(&self) -> usize {
        self.unsafe_blocks + self.unsafe_declarations + self.unsafe_exports
    }
}

fn has_unsafe_attr(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| attr.path().is_ident("unsafe"))
}

impl<'ast> Visit<'ast> for Quality {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        if node
            .attrs
            .iter()
            .any(|a| a.path().segments.last().is_some_and(|s| s.ident == "test"))
        {
            self.test_functions += 1;
            if node.attrs.iter().any(|a| a.path().is_ident("ignore")) {
                self.ignored_tests += 1;
            }
        }
        if matches!(node.sig.safety, syn::Safety::Unsafe(_)) {
            self.unsafe_declarations += 1;
        }
        if has_unsafe_attr(&node.attrs) {
            self.unsafe_exports += 1;
        }
        visit::visit_item_fn(self, node);
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        if matches!(node.sig.safety, syn::Safety::Unsafe(_)) {
            self.unsafe_declarations += 1;
        }
        if has_unsafe_attr(&node.attrs) {
            self.unsafe_exports += 1;
        }
        visit::visit_impl_item_fn(self, node);
    }

    fn visit_trait_item_fn(&mut self, node: &'ast syn::TraitItemFn) {
        if matches!(node.sig.safety, syn::Safety::Unsafe(_)) {
            self.unsafe_declarations += 1;
        }
        if has_unsafe_attr(&node.attrs) {
            self.unsafe_exports += 1;
        }
        visit::visit_trait_item_fn(self, node);
    }

    fn visit_item_trait(&mut self, node: &'ast syn::ItemTrait) {
        if node.unsafety.is_some() {
            self.unsafe_declarations += 1;
        }
        visit::visit_item_trait(self, node);
    }

    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        if node.unsafety.is_some() {
            self.unsafe_declarations += 1;
        }
        if has_unsafe_attr(&node.attrs) {
            self.unsafe_exports += 1;
        }
        visit::visit_item_impl(self, node);
    }

    fn visit_item_foreign_mod(&mut self, node: &'ast syn::ItemForeignMod) {
        if node.unsafety.is_some() {
            self.unsafe_declarations += 1;
        }
        visit::visit_item_foreign_mod(self, node);
    }

    fn visit_item_static(&mut self, node: &'ast syn::ItemStatic) {
        if has_unsafe_attr(&node.attrs) {
            self.unsafe_exports += 1;
        }
        visit::visit_item_static(self, node);
    }

    fn visit_foreign_item_fn(&mut self, node: &'ast syn::ForeignItemFn) {
        if has_unsafe_attr(&node.attrs) {
            self.unsafe_exports += 1;
        }
        visit::visit_foreign_item_fn(self, node);
    }

    fn visit_foreign_item_static(&mut self, node: &'ast syn::ForeignItemStatic) {
        if has_unsafe_attr(&node.attrs) {
            self.unsafe_exports += 1;
        }
        visit::visit_foreign_item_static(self, node);
    }

    fn visit_expr_unsafe(&mut self, node: &'ast syn::ExprUnsafe) {
        self.unsafe_blocks += 1;
        visit::visit_expr_unsafe(self, node);
    }
}

impl Quality {
    fn scan_file(&mut self, path: &Path) -> Result {
        if !path.try_exists()? {
            return Ok(());
        }
        let source = fs::read_to_string(path)?;
        self.rust_files += 1;
        self.rust_lines_including_tests += count_physical_lines(&source);
        self.visit_file(&syn::parse_file(&source).map_err(|e| format!("{}: {e}", path.display()))?);
        Ok(())
    }

    fn scan(&mut self, directory: &Path) -> Result {
        if !directory.try_exists()? {
            return Ok(());
        }
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                self.scan(&path)?;
            } else if kind.is_file() && path.extension().is_some_and(|e| e == "rs") {
                self.scan_file(&path)?;
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Catalog {
    libraries: BTreeMap<String, Library>,
}

#[derive(Deserialize)]
struct Library {
    group: String,
    name: String,
}

fn platform_declarations() -> Result<Value> {
    let catalog: Catalog =
        toml::from_str(&fs::read_to_string("android/gradle/libs.versions.toml")?)?;
    let android: BTreeSet<_> = catalog
        .libraries
        .values()
        .map(|lib| format!("{}:{}", lib.group, lib.name))
        .collect();
    Ok(json!({
        "android_library_catalog": android,
    }))
}

fn check_layer(package: &str, dependency: &str, kind: &str) -> Result {
    let allowed = match package {
        "zeex-protocol" | "zeex-ui" => dependency == "zeex-core",
        "zeex-server" => matches!(dependency, "zeex-core" | "zeex-protocol"),
        "zeex-windows" | "zeex-cli" | "zeex-client" if dependency == "zeex-server" => kind == "dev",
        "zeex-windows" => matches!(dependency, "zeex-core" | "zeex-client" | "zeex-ui"),
        "zeex-client" => matches!(dependency, "zeex-core" | "zeex-protocol"),
        "zeex-cli" => matches!(dependency, "zeex-core" | "zeex-client" | "zeex-protocol"),
        "zeex-android" if dependency == "zeex-client" => kind == "dev",
        "zeex-android" => matches!(dependency, "zeex-core" | "zeex-server" | "zeex-ui"),
        "xtask" => matches!(
            dependency,
            "zeex-core" | "zeex-lint" | "zeex-protocol" | "zeex-ui"
        ),
        _ => false,
    };
    if !allowed {
        return Err(
            format!("Unexpected {kind} workspace dependency: {package} -> {dependency}").into(),
        );
    }
    Ok(())
}

fn check_external_dependency(package: &str, dependency: &str, kind: &str) -> Result {
    if RETIRED_EXTERNAL_CRATES.contains(&dependency) {
        return Err(
            format!("Retired external dependency: {package} ({kind}) -> {dependency}").into(),
        );
    }
    let forbidden = match package {
        "zeex-core" => FORBIDDEN_CORE_EXTERNAL_CRATES.contains(&dependency),
        "zeex-ui" => FORBIDDEN_UI_EXTERNAL_CRATES.contains(&dependency),
        _ => false,
    };
    if forbidden {
        return Err(
            format!("Forbidden {kind} external dependency: {package} -> {dependency}").into(),
        );
    }
    Ok(())
}

fn unsafe_code_level(lints: &toml::Value) -> Option<&str> {
    let value = lints.get("rust")?.get("unsafe_code")?;
    value
        .as_str()
        .or_else(|| value.get("level").and_then(toml::Value::as_str))
}

fn check_workspace_unsafe_lint(manifest_content: &str) -> Result {
    let manifest: toml::Value = toml::from_str(manifest_content)?;
    let level = manifest
        .get("workspace")
        .and_then(|workspace| workspace.get("lints"))
        .and_then(unsafe_code_level);
    if level != Some("forbid") {
        return Err(
            "Workspace Cargo.toml must set [workspace.lints.rust] unsafe_code = \"forbid\"".into(),
        );
    }
    Ok(())
}

fn check_unsafe_policy(package: &str, manifest_content: &str, quality: &Quality) -> Result {
    let manifest: toml::Value = toml::from_str(manifest_content)?;
    let lints = manifest
        .get("lints")
        .ok_or_else(|| format!("Package {package} is missing [lints] unsafe_code configuration"))?;
    let inherits_workspace = lints
        .get("workspace")
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    let level = unsafe_code_level(lints);
    if UNSAFE_ADAPTER_PACKAGES.contains(&package) {
        if !inherits_workspace && !matches!(level, Some("forbid" | "deny")) {
            return Err(format!(
                "Adapter package {package} must set unsafe_code to \"deny\" or \"forbid\""
            )
            .into());
        }
        return Ok(());
    }
    if !inherits_workspace && level != Some("forbid") {
        return Err(format!(
            "Package {package} must inherit workspace lints or set unsafe_code = \"forbid\""
        )
        .into());
    }
    if quality.total_unsafe() > 0 {
        return Err(format!(
            "Package {package} forbids unsafe code but contains {} unsafe construct(s)",
            quality.total_unsafe()
        )
        .into());
    }
    Ok(())
}

fn workspace() -> Result<Workspace> {
    let output = Command::new("cargo")
        .args(["metadata", "--locked", "--no-deps", "--format-version", "1"])
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn contracts(protocol: &BTreeMap<&str, String>) -> Result<String> {
    let schemas = render_json_schema_files()?;
    let variants = |file: &str| -> Result<Vec<String>> {
        let schema: Value = serde_json::from_str(schemas.get(file).ok_or("missing contract")?)?;
        let mut names = Vec::new();
        for variant in schema
            .get("oneOf")
            .and_then(Value::as_array)
            .ok_or("missing variants")?
        {
            names.push(
                variant
                    .pointer("/properties/type/const")
                    .and_then(Value::as_str)
                    .ok_or("missing variant discriminator")?
                    .to_owned(),
            );
        }
        names.sort();
        Ok(names)
    };
    let mut hash = Sha256::new();
    for (name, content) in &schemas {
        hash.update(name);
        hash.update(content);
    }
    for (name, content) in protocol {
        hash.update(name);
        hash.update(content);
    }
    let mut fingerprint = String::new();
    for byte in hash.finalize() {
        write!(fingerprint, "{byte:02x}")?;
    }
    Ok(serde_yaml_ng::to_string(&json!({
        "version": zeex_core::CURRENT_CONTRACT_VERSION,
        "schemas": schemas.len() + protocol.len(),
        "protocol": protocol.keys().collect::<Vec<_>>(),
        "websocket_events_version": zeex_protocol::WS_EVENTS_VERSION,
        "schema_sha256": fingerprint,
        "commands": variants("core-command.schema.json")?,
        "events": variants("core-event.schema.json")?,
    }))?)
}

fn compact_icon_strokes(strokes: zeex_ui::MultiStroke) -> Vec<String> {
    strokes
        .iter()
        .map(|stroke| {
            stroke
                .iter()
                .map(|&(x, y)| format!("{x},{y}"))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

fn build_sample_toolbar(
    selected: Vec<String>,
    readonly: bool,
    clipboard_count: usize,
    folder_actions: Vec<zeex_core::FolderContextAction>,
    selection_actions: Vec<zeex_core::SelectionContextAction>,
    total_entries: u32,
) -> Result<zeex_ui::FolderToolbar> {
    use zeex_core::{
        BreadcrumbSegment, ClientKind, ClipboardMode, PathProtection, SelectionState,
        SessionClipboard, SessionContextActions, SessionId, SessionSnapshot, TabId, TabSnapshot,
        VolumeId, default_primary_volume_label,
    };
    let tab_id = TabId::new("tab-1")?;
    let clipboard = (clipboard_count > 0).then(|| SessionClipboard {
        mode: ClipboardMode::Copy,
        volume_id: None,
        entries: (0..clipboard_count)
            .map(|i| format!("item-{i}.txt"))
            .collect(),
    });
    let snapshot = SessionSnapshot {
        session_id: SessionId::new("presentation-fixture")?,
        client_kind: ClientKind::Android,
        active_tab_id: tab_id.clone(),
        tabs: vec![TabSnapshot {
            tab_id,
            volume_id: VolumeId::primary(),
            volume_label: default_primary_volume_label(),
            current_path: "Documents".into(),
            breadcrumbs: vec![BreadcrumbSegment {
                name: "Documents".into(),
                relative_path: "Documents".into(),
            }],
            selection: SelectionState {
                selected_paths: selected,
            },
            readonly,
            protection: PathProtection::None,
            active_view: zeex_core::TabActiveView::Folder,
        }],
        closed_tabs: Vec::new(),
        clipboard,
        context_actions: SessionContextActions {
            folder_actions,
            selection_actions,
        },
        pending_events_count: 0,
    };
    zeex_ui::FolderToolbar::from_session(&snapshot, total_entries)
        .ok_or_else(|| "missing toolbar snapshot".into())
}

fn sample_toolbar_snapshots() -> Result<BTreeMap<&'static str, zeex_ui::FolderToolbar>> {
    use zeex_core::{FolderContextAction, SelectionContextAction};
    Ok(BTreeMap::from([
        (
            "folder_normal",
            build_sample_toolbar(
                Vec::new(),
                false,
                0,
                vec![
                    FolderContextAction::CreateFile,
                    FolderContextAction::CreateDirectory,
                ],
                Vec::new(),
                5,
            )?,
        ),
        (
            "folder_clipboard",
            build_sample_toolbar(
                Vec::new(),
                false,
                1,
                vec![
                    FolderContextAction::CreateFile,
                    FolderContextAction::CreateDirectory,
                    FolderContextAction::Paste,
                    FolderContextAction::CancelClipboard,
                ],
                Vec::new(),
                5,
            )?,
        ),
        (
            "selection_single",
            build_sample_toolbar(
                vec!["Documents/notes.txt".into()],
                false,
                0,
                vec![
                    FolderContextAction::CreateFile,
                    FolderContextAction::CreateDirectory,
                ],
                vec![
                    SelectionContextAction::EditText,
                    SelectionContextAction::Copy,
                    SelectionContextAction::Cut,
                    SelectionContextAction::Rename,
                    SelectionContextAction::Delete,
                ],
                5,
            )?,
        ),
    ]))
}

fn presentation_sample_rows() -> (Vec<zeex_ui::Row>, Vec<Value>) {
    use zeex_ui::Row;

    let entries: Vec<Row> = [("Documents", true, false), ("Заявка.txt", false, true)]
        .into_iter()
        .map(|(name, folder, selected)| Row {
            path: name.into(),
            name: name.into(),
            folder,
            selected,
            readonly: false,
            protected: false,
            hidden: false,
            size_bytes: if folder { 0 } else { 1024 },
            modified_unix_secs: None,
            image_width: None,
            image_height: None,
            video_width: None,
            video_height: None,
            video_duration_ms: None,
            audio_bitrate_kbps: None,
            size_meta: (!folder).then(|| String::from("1.0 KB")),
            modified_meta: None,
            trailing_top_meta: None,
            trailing_bottom_meta: None,
            folder_count: folder.then_some(2),
            file_count: folder.then_some(5),
            subtitle: folder.then(|| zeex_ui::format_folder_counts_subtitle(2, 5)),
            clipboard_state: None,
        })
        .collect();
    let mut rows: Vec<Value> = entries
        .iter()
        .map(|entry| json!({"entry": entry, "actions": entry.semantics()}))
        .collect();
    let mut video_sample = Row {
        path: "clip.mp4".into(),
        name: "clip.mp4".into(),
        folder: false,
        selected: false,
        readonly: false,
        protected: false,
        hidden: false,
        size_bytes: 2_097_152,
        modified_unix_secs: None,
        image_width: None,
        image_height: None,
        video_width: None,
        video_height: None,
        video_duration_ms: None,
        audio_bitrate_kbps: None,
        size_meta: Some(String::from("2.0 MB")),
        modified_meta: None,
        trailing_top_meta: None,
        trailing_bottom_meta: None,
        folder_count: None,
        file_count: None,
        subtitle: None,
        clipboard_state: None,
    };
    let _ = video_sample.apply_video_details(Some((1920, 1080)), Some(85_000));
    rows.push(json!({"entry": video_sample, "actions": video_sample.semantics()}));
    let mut audio_sample = Row {
        path: "track.mp3".into(),
        name: "track.mp3".into(),
        folder: false,
        selected: false,
        readonly: false,
        protected: false,
        hidden: false,
        size_bytes: 4_194_304,
        modified_unix_secs: None,
        image_width: None,
        image_height: None,
        video_width: None,
        video_height: None,
        video_duration_ms: None,
        audio_bitrate_kbps: None,
        size_meta: Some(String::from("4.0 MB")),
        modified_meta: None,
        trailing_top_meta: None,
        trailing_bottom_meta: None,
        folder_count: None,
        file_count: None,
        subtitle: None,
        clipboard_state: None,
    };
    let _ = audio_sample.apply_audio_details(Some(320));
    rows.push(json!({"entry": audio_sample, "actions": audio_sample.semantics()}));
    (entries, rows)
}

fn presentation() -> Result<String> {
    use zeex_core::SessionContextActions;
    use zeex_ui::{
        ActionIcon, FocusTarget, FolderSemantics, FolderWindow, LayoutConfig, ROW_STYLE,
        RowFocusPart, SelectionTransition, Viewport,
    };
    let (entries, rows) = presentation_sample_rows();
    let sample_window = FolderWindow {
        path: String::new(),
        selected: 1,
        readonly: false,
        actions: SessionContextActions {
            folder_actions: Vec::new(),
            selection_actions: Vec::new(),
        },
        revision: "fixture".into(),
        offset: 0,
        total: 2,
        rows: entries,
    };
    let focus = FocusTarget {
        path: "Заявка.txt".into(),
        fallback_index: 1,
        part: RowFocusPart::Toggle,
    };
    let phone_100 = LayoutConfig::new(360, 640, 100, false);
    let phone_200 = LayoutConfig::new(360, 640, 200, true);
    let desktop_100 = LayoutConfig::new(840, 650, 100, false);
    let desktop_150 = LayoutConfig::new(840, 650, 150, true);
    let layouts = [
        ("phone_360_100", phone_100),
        ("phone_360_200_reduced", phone_200),
        ("desktop_840_100", desktop_100),
        ("desktop_840_150_reduced", desktop_150),
    ]
    .into_iter()
    .map(|(label, config)| {
        let geometry = config.row_geometry(0);
        let semantics = FolderSemantics::from_window(&sample_window, config, 0, Some(&focus));
        (
            label,
            json!({
                "metrics": config.metrics(),
                "geometry": geometry,
                "immediate_selected_progress": SelectionTransition::progress_permille(true, 0, config.reduced_motion),
                "semantics": semantics,
            }),
        )
    })
    .collect::<BTreeMap<_, _>>();
    let action_icons: BTreeMap<String, Vec<String>> = ActionIcon::ALL
        .iter()
        .map(|&icon| {
            let key = serde_json::to_value(icon)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            (key, compact_icon_strokes(icon.strokes()))
        })
        .collect();
    let toolbars = sample_toolbar_snapshots()?;
    Ok(serde_yaml_ng::to_string(&json!({
        "style": ROW_STYLE,
        "editor_search_style": zeex_ui::EDITOR_SEARCH_STYLE,
        "action_icons": action_icons,
        "toolbars": toolbars,
        "rows": rows,
        "ranges": [Viewport::new(0, 16), Viewport::new(50_000, 32), Viewport::new(99_999, 128)],
        "layouts": layouts,
    }))?)
}

pub(crate) fn collect(protocol: &BTreeMap<&str, String>) -> Result<BTreeMap<&'static str, String>> {
    check_workspace_unsafe_lint(&fs::read_to_string("Cargo.toml")?)?;
    let workspace = workspace()?;
    let names: BTreeSet<_> = workspace.packages.iter().map(|p| &p.name).collect();
    let mut quality = BTreeMap::new();
    let mut dependencies = BTreeMap::new();
    for package in &workspace.packages {
        let root = package
            .manifest_path
            .parent()
            .ok_or("missing crate directory")?;
        let mut counts = Quality::default();
        counts.scan(&root.join("src"))?;
        counts.scan(&root.join("tests"))?;
        counts.scan_file(&root.join("build.rs"))?;
        let manifest_content = fs::read_to_string(&package.manifest_path)?;
        check_unsafe_policy(&package.name, &manifest_content, &counts)?;
        quality.insert(&package.name, counts);
        let mut direct = BTreeSet::new();
        for dep in &package.dependencies {
            let kind = dep.kind.as_deref().unwrap_or("normal");
            if names.contains(&dep.name) {
                check_layer(&package.name, &dep.name, kind)?;
            } else {
                check_external_dependency(&package.name, &dep.name, kind)?;
            }
            direct.insert(format!("{kind}/{}", dep.name));
        }
        dependencies.insert(&package.name, direct);
    }
    let source_size = collect_source_inventory(Path::new("."))?;
    let quality_rust_files: usize = quality.values().map(|counts| counts.rust_files).sum();
    let quality_rust_lines: usize = quality
        .values()
        .map(|counts| counts.rust_lines_including_tests)
        .sum();
    if quality_rust_files != source_size.rust_files || quality_rust_lines != source_size.rust_lines
    {
        return Err(format!(
            "Rust source inventory mismatch: quality.yaml has {quality_rust_files} files / {quality_rust_lines} lines, source-size.yaml has {} files / {} lines",
            source_size.rust_files, source_size.rust_lines
        )
        .into());
    }
    Ok(BTreeMap::from([
        ("quality.yaml", serde_yaml_ng::to_string(&quality)?),
        ("source-size.yaml", serde_yaml_ng::to_string(&source_size)?),
        ("presentation.yaml", presentation()?),
        (
            "dependencies.yaml",
            serde_yaml_ng::to_string(&json!({
                "cargo_direct": dependencies,
                "platforms": platform_declarations()?,
            }))?,
        ),
        ("contracts.yaml", contracts(protocol)?),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_cannot_depend_on_transport_or_clients() {
        for name in [
            "zeex-protocol",
            "zeex-ui",
            "zeex-client",
            "zeex-server",
            "zeex-cli",
            "zeex-android",
            "xtask",
        ] {
            assert!(check_layer("zeex-core", name, "normal").is_err());
        }
        assert!(check_layer("zeex-server", "zeex-core", "normal").is_ok());
        assert!(check_layer("zeex-server", "zeex-cli", "normal").is_err());
    }

    #[test]
    fn presentation_only_uses_core_contracts_from_the_workspace() {
        assert!(check_layer("zeex-ui", "zeex-core", "normal").is_ok());
        for dependency in [
            "zeex-protocol",
            "zeex-client",
            "zeex-server",
            "zeex-cli",
            "zeex-android",
        ] {
            assert!(check_layer("zeex-ui", dependency, "normal").is_err());
        }
    }

    #[test]
    fn android_owns_the_server_and_only_uses_remote_clients_in_tests() {
        for dependency in ["zeex-ui", "zeex-server", "zeex-core"] {
            assert!(check_layer("zeex-android", dependency, "normal").is_ok());
        }
        assert!(check_layer("zeex-android", "zeex-client", "normal").is_err());
        assert!(check_layer("zeex-android", "zeex-client", "dev").is_ok());
        assert!(check_layer("zeex-android", "zeex-cli", "normal").is_err());
    }

    #[test]
    fn windows_can_only_use_the_server_as_a_test_fixture() {
        for dep in ["zeex-client", "zeex-ui", "zeex-core"] {
            assert!(check_layer("zeex-windows", dep, "normal").is_ok());
        }
        for dep in ["zeex-server", "zeex-android", "zeex-protocol"] {
            assert!(check_layer("zeex-windows", dep, "normal").is_err());
        }
        assert!(check_layer("zeex-windows", "zeex-server", "build").is_err());
        assert!(check_layer("zeex-windows", "zeex-server", "dev").is_ok());
        assert!(check_layer("zeex-ui", "zeex-windows", "normal").is_err());
    }

    #[test]
    fn client_and_cli_can_only_use_the_server_as_a_test_fixture() {
        for package in ["zeex-client", "zeex-cli"] {
            for kind in ["normal", "build"] {
                assert!(check_layer(package, "zeex-server", kind).is_err());
            }
            assert!(check_layer(package, "zeex-server", "dev").is_ok());
            assert!(check_layer(package, "zeex-protocol", "normal").is_ok());
        }
        for package in ["zeex-client", "zeex-cli", "zeex-server", "zeex-android"] {
            assert!(check_layer("zeex-protocol", package, "normal").is_err());
        }
        assert!(check_layer("zeex-server", "zeex-client", "normal").is_err());
        assert!(check_layer("zeex-cli", "zeex-client", "normal").is_ok());
    }

    #[test]
    fn lint_and_xtask_respect_workspace_boundaries_and_external_capabilities() {
        for dependency in [
            "zeex-core",
            "zeex-protocol",
            "zeex-client",
            "zeex-server",
            "zeex-cli",
            "zeex-ui",
            "zeex-android",
        ] {
            assert!(check_layer("zeex-lint", dependency, "normal").is_err());
        }
        assert!(check_layer("xtask", "zeex-core", "normal").is_ok());
        assert!(check_layer("xtask", "zeex-lint", "normal").is_ok());
        assert!(check_layer("xtask", "zeex-protocol", "normal").is_ok());
        assert!(check_layer("xtask", "zeex-ui", "normal").is_ok());
        for dependency in [
            "zeex-server",
            "zeex-client",
            "zeex-cli",
            "zeex-windows",
            "zeex-android",
        ] {
            assert!(check_layer("xtask", dependency, "normal").is_err());
        }
        for retired in RETIRED_EXTERNAL_CRATES {
            assert!(check_external_dependency("zeex-core", retired, "normal").is_err());
            assert!(check_external_dependency("zeex-android", retired, "dev").is_err());
        }
        for crate_name in ["tokio", "axum", "hyper", "rustls", "jni", "windows"] {
            assert!(check_external_dependency("zeex-core", crate_name, "normal").is_err());
            assert!(check_external_dependency("zeex-ui", crate_name, "normal").is_err());
        }
        for crate_name in ["cap-std", "rustix", "http", "reqwest"] {
            assert!(check_external_dependency("zeex-ui", crate_name, "normal").is_err());
        }
        assert!(check_external_dependency("zeex-core", "cap-std", "normal").is_ok());
        assert!(check_external_dependency("zeex-android", "jni", "normal").is_ok());
    }

    #[test]
    fn quality_visitor_counts_blocks_declarations_and_unsafe_attributes() -> Result {
        let source = concat!(
            "unsafe trait Marker { unsafe fn raw(&self); }\n",
            "struct Adapter;\n",
            "unsafe impl Marker for Adapter {\n",
            "    unsafe fn raw(&self) { unsafe { let _ = 1; } }\n",
            "}\n",
            "unsafe extern \"C\" {\n",
            "    #[unsafe(link_name = \"sym\")]\n",
            "    fn ext();\n",
            "}\n",
            "#[unsafe(no_mangle)]\n",
            "pub extern \"C\" fn entry() {}\n",
            "#[unsafe(no_mangle)]\n",
            "pub static EXPORT: u8 = 0;\n",
            "unsafe fn helper() {}\n",
        );
        let mut counts = Quality::default();
        counts.visit_file(&syn::parse_file(source)?);
        assert_eq!(counts.unsafe_blocks, 1);
        assert_eq!(counts.unsafe_declarations, 6);
        assert_eq!(counts.unsafe_exports, 3);
        Ok(())
    }

    #[test]
    fn unsafe_policy_forbids_non_adapters_and_confines_adapter_exceptions() {
        assert!(
            check_workspace_unsafe_lint("[workspace.lints.rust]\nunsafe_code = \"forbid\"\n")
                .is_ok()
        );
        assert!(
            check_workspace_unsafe_lint("[workspace.lints.rust]\nunsafe_code = \"deny\"\n")
                .is_err()
        );

        let clean = Quality::default();
        let with_export = Quality {
            unsafe_exports: 1,
            ..Quality::default()
        };
        let with_decl = Quality {
            unsafe_declarations: 1,
            ..Quality::default()
        };

        let inherited = "[lints]\nworkspace = true\n";
        let deny = "[lints.rust]\nunsafe_code = \"deny\"\n";
        let allow = "[lints.rust]\nunsafe_code = \"allow\"\n";

        assert!(check_unsafe_policy("zeex-core", inherited, &clean).is_ok());
        assert!(check_unsafe_policy("zeex-core", inherited, &with_decl).is_err());
        assert!(check_unsafe_policy("zeex-core", deny, &clean).is_err());
        assert!(check_unsafe_policy("zeex-ui", inherited, &with_export).is_err());
        assert!(check_unsafe_policy("zeex-android", deny, &with_export).is_ok());
        assert!(check_unsafe_policy("zeex-android", allow, &with_export).is_err());
    }
}
