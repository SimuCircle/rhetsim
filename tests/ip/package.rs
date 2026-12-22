//! A7.2 — IP package format, local library store, conformance gate and
//! session load/unload semantics.

#[path = "../support/mod.rs"]
mod support;
use rhetsim_ip::{IpLibrary, IpSession};
use rhetsim_kit::ComponentCatalog;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn temp_dir(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rhetsim-ip-package-{label}-{}-{id}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn host_platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn write_package(root: &Path, timer_config: Option<(&str, &str)>) -> PathBuf {
    let library = support::build_workspace_cdylib(
        "rhetsim-plugin-timer-fixture",
        "rhetsim_plugin_timer_fixture",
    );
    let package = root.join("fixture-ip");
    std::fs::create_dir_all(package.join("lib")).expect("create lib dir");
    std::fs::copy(
        &library,
        package.join("lib/librhetsim_plugin_timer_fixture.so"),
    )
    .expect("copy fixture library");
    let mut manifest = r#"schema_version = 1
name = "fixture-plugin-timer"
version = "0.1.0"
abi = "1.0"
license = "MIT"
source = "unit-test"

[[class]]
kind = "fixture-plugin-timer"
"#
    .to_string();
    if let Some((relative, contents)) = timer_config {
        let config_path = package.join(relative);
        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent).expect("create config dir");
        }
        std::fs::write(&config_path, contents).expect("write config");
        manifest.push_str(&format!("config = \"{relative}\"\n"));
    }
    manifest.push_str(
        r#"
[[class]]
kind = "fixture-plugin-dma"

[[library]]
platform = ""
path = "lib/librhetsim_plugin_timer_fixture.so"
"#,
    );
    manifest = manifest.replace(
        "platform = \"\"",
        &format!("platform = \"{}\"", host_platform()),
    );
    std::fs::write(package.join("ip.toml"), manifest).expect("write ip.toml");
    package
}

fn library_root(root: &Path) -> PathBuf {
    root.join("ip-library")
}

#[test]
fn installs_lists_loads_removes_with_audit_and_conformance_reports() {
    let dir = temp_dir("lifecycle");
    let package = write_package(&dir, None);
    let library = IpLibrary::new(library_root(&dir));

    let first = library.install(&package).expect("install package");
    assert!(!first.already_installed);
    assert_eq!(first.package.name, "fixture-plugin-timer");
    assert_eq!(first.package.version, "0.1.0");
    assert_eq!(first.package.license, "MIT");
    assert_eq!(first.package.source, "unit-test");
    assert!(first.package.digest.starts_with("sha256:"));
    assert_eq!(first.package.classes.len(), 2);
    let installed_dir = library
        .root()
        .join(&first.package.name)
        .join(&first.package.version);
    for class in &first.package.classes {
        let report = installed_dir.join(&class.conformance_json);
        let text = std::fs::read_to_string(&report).expect("read conformance report");
        let value: serde_json::Value = serde_json::from_str(&text).expect("parse report");
        assert_eq!(value["passed"], true);
        assert_eq!(value["kind"], class.kind);
        assert!(installed_dir.join(&class.conformance_markdown).is_file());
    }
    let audit_path = library.root().join("audit.jsonl");
    let lines = std::fs::read_to_string(&audit_path).expect("read audit");
    assert_eq!(lines.lines().count(), 1);
    assert!(lines.contains("\"action\":\"install\""));

    let repeated = library.install(&package).expect("idempotent install");
    assert!(repeated.already_installed);
    assert_eq!(repeated.package.digest, first.package.digest);
    let lines = std::fs::read_to_string(&audit_path).expect("read audit");
    assert_eq!(lines.lines().count(), 1);

    let listed = library.list().expect("list packages");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].digest, first.package.digest);

    let loaded = library.load("fixture-plugin-timer").expect("load package");
    assert_eq!(loaded.record.digest, first.package.digest);
    assert_eq!(loaded.plugin.classes.len(), 2);
    let timer = loaded
        .plugin
        .class("fixture-plugin-timer")
        .expect("timer class from IP package");
    assert!(timer
        .roles
        .contains(&rhetsim_kit::ComponentRole::MmioDevice));
    assert!(timer.roles.contains(&rhetsim_kit::ComponentRole::IrqSource));
    assert_eq!(timer.profiles.len(), 1);
    assert_eq!(timer.profiles[0].name, "timer-v1");
    assert!(timer.behavior.boot.is_none());

    let removed = library
        .remove("fixture-plugin-timer@0.1.0")
        .expect("remove package");
    assert_eq!(removed.digest, first.package.digest);
    assert!(library.list().expect("list").is_empty());
    assert!(!installed_dir.exists());
    let lines = std::fs::read_to_string(&audit_path).expect("read audit");
    assert_eq!(lines.lines().count(), 2);
    assert!(lines.contains("\"action\":\"remove\""));

    let error = library.remove("fixture-plugin-timer").unwrap_err();
    assert!(error.to_string().contains("not installed"), "{error}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn install_rejects_non_functional_plugin_without_model_evidence() {
    let dir = temp_dir("evidence");
    let library = support::build_workspace_cdylib(
        "rhetsim-plugin-high-fidelity-fixture",
        "rhetsim_plugin_high_fidelity_fixture",
    );
    let package = dir.join("high-fidelity-ip");
    std::fs::create_dir_all(package.join("lib")).expect("create lib dir");
    std::fs::copy(
        &library,
        package.join("lib/librhetsim_plugin_high_fidelity_fixture.so"),
    )
    .expect("copy fixture library");
    let manifest = format!(
        r#"schema_version = 1
name = "fixture-plugin-high-fidelity"
version = "0.1.0"
abi = "1.0"
license = "MIT"
source = "unit-test"

[[class]]
kind = "fixture-plugin-high-fidelity"

[[library]]
platform = "{}"
path = "lib/librhetsim_plugin_high_fidelity_fixture.so"
"#,
        host_platform()
    );
    std::fs::write(package.join("ip.toml"), manifest).expect("write ip.toml");

    let library = IpLibrary::new(library_root(&dir));
    let error = library.install(&package).unwrap_err();
    let message = error.to_string();
    // The class-construction gate rejects the plugin at load time, before
    // conformance ever runs; IP install must not write anything.
    assert!(message.contains("invalid plugin"), "{message}");
    assert!(
        message.contains("ABI v1 supports only functional fidelity (declared 'analytical'); non-functional models require ABI v2"),
        "{message}"
    );
    assert!(library.list().expect("list").is_empty());
    assert!(!library.root().join("audit.jsonl").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn install_rejects_conformance_failure() {
    let dir = temp_dir("conformance");
    let package = write_package(&dir, Some(("conformance/bad.json", "{\"unknown\":1}")));
    let library = IpLibrary::new(library_root(&dir));

    let error = library.install(&package).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("conformance failed"), "{message}");
    assert!(message.contains("unknown field"), "{message}");
    assert!(library.list().expect("list").is_empty());
    assert!(!library.root().join("audit.jsonl").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn load_rejects_tampered_package_or_conformance_report() {
    let dir = temp_dir("tamper");
    let package = write_package(&dir, None);
    let library = IpLibrary::new(library_root(&dir));
    let installed = library.install(&package).expect("install");
    let installed_dir = library
        .root()
        .join(&installed.package.name)
        .join(&installed.package.version);

    let report_path = installed_dir.join(&installed.package.classes[0].conformance_json);
    let original = std::fs::read_to_string(&report_path).expect("read report");
    std::fs::write(&report_path, format!("{original} ")).expect("tamper report");
    let error = library.load("fixture-plugin-timer").unwrap_err();
    let message = error.to_string();
    assert!(message.contains("conformance report"), "{message}");
    assert!(message.contains("digest mismatch"), "{message}");
    std::fs::write(&report_path, &original).expect("restore report");

    let library_file = installed_dir.join(&installed.package.library);
    let mut bytes = std::fs::read(&library_file).expect("read library");
    bytes.push(0);
    std::fs::write(&library_file, bytes).expect("tamper library");
    let error = library.load("fixture-plugin-timer").unwrap_err();
    assert!(
        error.to_string().contains("package digest mismatch"),
        "{error}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_unsafe_paths_and_class_mismatch() {
    let dir = temp_dir("invalid");
    let package = write_package(&dir, None);
    let manifest_path = package.join("ip.toml");
    let manifest = std::fs::read_to_string(&manifest_path).expect("read manifest");
    std::fs::write(
        &manifest_path,
        manifest.replace(
            "path = \"lib/librhetsim_plugin_timer_fixture.so\"",
            "path = \"../escape.so\"",
        ),
    )
    .expect("write bad path manifest");
    let library = IpLibrary::new(library_root(&dir));
    let error = library.install(&package).unwrap_err();
    assert!(error.to_string().contains("relative path"), "{error}");

    std::fs::write(
        &manifest_path,
        manifest.replace(
            "kind = \"fixture-plugin-dma\"",
            "kind = \"missing-plugin-class\"",
        ),
    )
    .expect("write mismatched class manifest");
    let error = library.install(&package).unwrap_err();
    assert!(error.to_string().contains("declared classes"), "{error}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn session_load_unload_tracks_live_instances_and_evidence_audit() {
    let dir = temp_dir("session");
    let package = write_package(&dir, None);
    let path = package.to_str().unwrap();
    let library = IpLibrary::new(library_root(&dir));
    let reserved = BTreeSet::new();

    let mut session = IpSession::new(library.clone(), Vec::new(), reserved.clone());
    let mut catalog = ComponentCatalog::new();
    let outcome = session.install(Path::new(path)).expect("session install");
    assert!(!outcome.already_installed);
    let evidence = session.evidence().expect("audit evidence");
    assert_eq!(evidence["audit"][0]["action"], "install");
    assert!(evidence["loaded"].as_array().unwrap().is_empty());

    let loaded = session
        .load("fixture-plugin-timer", &mut catalog)
        .expect("session load");
    assert_eq!(loaded.name, "fixture-plugin-timer");
    assert!(catalog.get("fixture-plugin-timer").is_some());
    assert!(catalog.get("fixture-plugin-dma").is_some());
    let error = session
        .load("fixture-plugin-timer", &mut catalog)
        .unwrap_err();
    assert!(error.to_string().contains("already loaded"), "{error}");
    let evidence = session.evidence().expect("loaded evidence");
    assert_eq!(evidence["loaded"].as_array().unwrap().len(), 1);
    assert_eq!(evidence["packages"].as_array().unwrap().len(), 1);
    assert_eq!(
        evidence["loaded"][0]["classes"].as_array().unwrap().len(),
        2
    );
    assert!(evidence["loaded"][0]["classes"][0]["conformance_digest"]
        .as_str()
        .unwrap()
        .starts_with("sha256:"));
    assert_eq!(evidence["loaded"][0]["license"], "MIT");

    let no_live = BTreeMap::new();
    let unloaded = session
        .unload("fixture-plugin-timer", &no_live, &mut catalog)
        .expect("unload");
    assert_eq!(unloaded.name, "fixture-plugin-timer");
    assert!(session.loaded_records().is_empty());
    assert!(catalog.get("fixture-plugin-timer").is_none());
    assert!(catalog.get("fixture-plugin-dma").is_none());
    assert_eq!(
        session.evidence().unwrap()["packages"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let removed = session
        .remove("fixture-plugin-timer")
        .expect("session remove");
    assert_eq!(removed.name, "fixture-plugin-timer");
    let evidence = session.evidence().expect("final evidence");
    let actions: Vec<&str> = evidence["audit"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["action"].as_str().unwrap())
        .collect();
    assert_eq!(actions, vec!["install", "remove"]);

    let mut busy_live = BTreeMap::new();
    busy_live.insert("fixture-plugin-timer".to_string(), 1);
    let mut busy = IpSession::new(library.clone(), Vec::new(), reserved.clone());
    let mut busy_catalog = ComponentCatalog::new();
    let _ = busy.install(Path::new(path)).expect("install for busy");
    busy.load("fixture-plugin-timer", &mut busy_catalog)
        .expect("load for busy");
    let error = busy
        .unload("fixture-plugin-timer", &busy_live, &mut busy_catalog)
        .unwrap_err();
    let message = error.to_string();
    assert!(message.contains("live instance"), "{message}");
    assert!(
        message.contains("fixture-plugin-timer (1 live)"),
        "{message}"
    );
    assert!(busy_catalog.get("fixture-plugin-timer").is_some());
    assert!(busy_catalog.get("fixture-plugin-dma").is_some());

    let mut reserved_kinds = BTreeSet::new();
    reserved_kinds.insert("fixture-plugin-dma".to_string());
    let mut conflict = IpSession::new(library, Vec::new(), reserved_kinds);
    let mut conflict_catalog = ComponentCatalog::new();
    conflict
        .install(Path::new(path))
        .expect("install for conflict");
    let error = conflict
        .load("fixture-plugin-timer", &mut conflict_catalog)
        .unwrap_err();
    assert!(error.to_string().contains("conflicts"), "{error}");
    assert!(conflict_catalog.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_unknown_ip_manifest_fields() {
    let dir = temp_dir("unknown-field");
    let package = write_package(&dir, None);
    let manifest_path = package.join("ip.toml");
    let manifest = std::fs::read_to_string(&manifest_path).expect("read manifest");
    let tampered = manifest.replace("license = \"MIT\"", "license = \"MIT\"\nunexpected = true");
    std::fs::write(&manifest_path, tampered).expect("write bad manifest");
    let library = IpLibrary::new(library_root(&dir));
    let error = library.install(&package).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("unknown field `unexpected`"), "{message}");
    assert!(library.list().expect("list").is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
