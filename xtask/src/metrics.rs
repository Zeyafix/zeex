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

#[derive(Default, Serialize)]
struct Quality {
    rust_files: usize,
    rust_lines_including_tests: usize,
    test_functions: usize,
    ignored_tests: usize,
    unsafe_blocks: usize,
    unsafe_exports: usize,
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
        if node.attrs.iter().any(|attr| attr.path().is_ident("unsafe")) {
            self.unsafe_exports += 1;
        }
        visit::visit_item_fn(self, node);
    }

    fn visit_expr_unsafe(&mut self, node: &'ast syn::ExprUnsafe) {
        self.unsafe_blocks += 1;
        visit::visit_expr_unsafe(self, node);
    }
}

impl Quality {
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
                let source = fs::read_to_string(&path)?;
                self.rust_files += 1;
                self.rust_lines_including_tests += source.lines().count();
                self.visit_file(
                    &syn::parse_file(&source).map_err(|e| format!("{}: {e}", path.display()))?,
                );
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
        "zeex-cli" | "zeex-client" if dependency == "zeex-server" => kind == "dev",
        "zeex-client" => matches!(dependency, "zeex-core" | "zeex-protocol"),
        "zeex-cli" => matches!(dependency, "zeex-core" | "zeex-client" | "zeex-protocol"),
        "zeex-android" if dependency == "zeex-client" => kind == "dev",
        "zeex-android" => matches!(dependency, "zeex-core" | "zeex-server" | "zeex-ui"),
        "xtask" => matches!(dependency, "zeex-core" | "zeex-lint" | "zeex-protocol"),
        _ => false,
    };
    if !allowed {
        return Err(
            format!("Unexpected {kind} workspace dependency: {package} -> {dependency}").into(),
        );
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

pub(crate) fn collect(protocol: &BTreeMap<&str, String>) -> Result<BTreeMap<&'static str, String>> {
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
        quality.insert(&package.name, counts);
        let mut direct = BTreeSet::new();
        for dep in &package.dependencies {
            let kind = dep.kind.as_deref().unwrap_or("normal");
            if names.contains(&dep.name) {
                check_layer(&package.name, &dep.name, kind)?;
            }
            direct.insert(format!("{kind}/{}", dep.name));
        }
        dependencies.insert(&package.name, direct);
    }
    Ok(BTreeMap::from([
        ("quality.yaml", serde_yaml_ng::to_string(&quality)?),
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
}
