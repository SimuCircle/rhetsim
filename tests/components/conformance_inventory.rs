//! Built-in ComponentClass conformance coverage inventory gate (P2-3).
//!
//! Every class in `rhetsim_builtin::builtin_catalog()` must be listed in
//! `tests/conformance_coverage.toml` as either:
//! - `[[covered]]` with a `Conformance::new(...)` suite that is wired as a
//!   `[[test]]` target in `tests/Cargo.toml`, or
//! - `[[waived]]` with a non-empty waiver reason.
//!
//! This is a ratchet: adding a new built-in class without conformance coverage
//! or an explicit waiver fails CI (`cargo test --workspace`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(serde::Deserialize)]
struct Inventory {
    #[serde(default)]
    covered: Vec<CoveredEntry>,
    #[serde(default)]
    waived: Vec<WaivedEntry>,
}

#[derive(serde::Deserialize)]
struct CoveredEntry {
    kind: String,
    suite: String,
}

#[derive(serde::Deserialize)]
struct WaivedEntry {
    kind: String,
    reason: String,
}

/// x86 machine/devices classes compiled only on x86_64 with KVM support.
const X86_DEVICE_KINDS: &[&str] = &[
    "rhetsim-x86-com1",
    "rhetsim-x86-cmos",
    "rhetsim-x86-pm-timer",
    "rhetsim-x86-smi",
    "rhetsim-x86-s5",
    "rhetsim-x86-reset",
    "rhetsim-x86-fw-cfg",
    "rhetsim-x86-kvm-service",
];

fn count_component_registrations(root: &Path) -> usize {
    let mut count = 0usize;
    let mut pending: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let entries = std::fs::read_dir(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        for entry in entries {
            let entry = entry.expect("read dir entry");
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let source = std::fs::read_to_string(&path)
                    .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
                for line in source.lines() {
                    let code = line.split("//").next().unwrap_or("");
                    count += code.matches("register_component!").count();
                }
            }
        }
    }
    count
}

#[test]
fn builtin_conformance_inventory_is_complete_and_current() {
    let tests_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo_root = tests_dir.parent().expect("workspace root");
    let manifest_path = tests_dir.join("conformance_coverage.toml");
    let manifest_text = std::fs::read_to_string(&manifest_path)
        .unwrap_or_else(|error| panic!("read {}: {error}", manifest_path.display()));
    let inventory: Inventory =
        toml::from_str(&manifest_text).expect("parse conformance_coverage.toml");

    let catalog = rhetsim_builtin::builtin_catalog().expect("built-in catalog");
    let actual: BTreeSet<String> = catalog
        .known_kinds()
        .into_iter()
        .map(str::to_string)
        .collect();
    let source_registrations = count_component_registrations(&repo_root.join("components"));
    let target_gated = if cfg!(target_arch = "x86_64") {
        0
    } else {
        X86_DEVICE_KINDS.len()
    };
    assert_eq!(
        source_registrations - target_gated,
        actual.len(),
        "components/ contains {} active register_component! sites but builtin_catalog() has {} kinds; check rhetsim-builtin link anchors",
        source_registrations - target_gated,
        actual.len()
    );

    let mut covered: BTreeMap<String, String> = BTreeMap::new();
    for entry in inventory.covered {
        assert!(!entry.kind.is_empty(), "covered entry has empty kind");
        assert!(
            !entry.suite.is_empty(),
            "covered kind '{}' has an empty suite path",
            entry.kind
        );
        assert!(
            covered.insert(entry.kind.clone(), entry.suite).is_none(),
            "duplicate [[covered]] entry for kind '{}'",
            entry.kind
        );
    }
    let mut waived: BTreeMap<String, String> = BTreeMap::new();
    for entry in inventory.waived {
        assert!(!entry.kind.is_empty(), "waived entry has empty kind");
        assert!(
            !entry.reason.trim().is_empty(),
            "waived kind '{}' has an empty reason",
            entry.kind
        );
        assert!(
            waived.insert(entry.kind.clone(), entry.reason).is_none(),
            "duplicate [[waived]] entry for kind '{}'",
            entry.kind
        );
    }
    for kind in covered.keys() {
        assert!(
            !waived.contains_key(kind),
            "kind '{kind}' is listed as both covered and waived"
        );
    }

    let declared: BTreeSet<String> = covered.keys().chain(waived.keys()).cloned().collect();
    let missing: Vec<&String> = actual.difference(&declared).collect();
    assert!(
        missing.is_empty(),
        "built-in classes missing from tests/conformance_coverage.toml: {missing:?}\n\
         Add a [[covered]] suite or an explicit [[waived]] reason for each kind."
    );
    let stale: Vec<&String> = declared
        .difference(&actual)
        .filter(|kind| cfg!(target_arch = "x86_64") || !X86_DEVICE_KINDS.contains(&kind.as_str()))
        .collect();
    assert!(
        stale.is_empty(),
        "stale entries in tests/conformance_coverage.toml (kind no longer in builtin catalog): {stale:?}"
    );
    if !cfg!(target_arch = "x86_64") {
        for kind in X86_DEVICE_KINDS {
            assert!(
                declared.contains(*kind),
                "missing target-gated x86 inventory entry {kind}"
            );
        }
    }

    let cargo_toml: toml::Value =
        toml::from_str(include_str!("../Cargo.toml")).expect("parse tests/Cargo.toml");
    let target_paths: BTreeSet<String> = cargo_toml
        .get("test")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|target| {
            target
                .get("path")
                .and_then(toml::Value::as_str)
                .map(str::to_string)
        })
        .collect();

    for (kind, suite) in &covered {
        assert!(
            target_paths.contains(suite),
            "covered kind '{kind}' points at suite '{suite}', which is not a [[test]] target in tests/Cargo.toml"
        );
        let suite_path = tests_dir.join(suite);
        let source = std::fs::read_to_string(&suite_path)
            .unwrap_or_else(|error| panic!("read suite {}: {error}", suite_path.display()));
        assert!(
            source.contains("Conformance::new("),
            "covered kind '{kind}' suite '{suite}' does not construct a Conformance suite"
        );
    }
}
