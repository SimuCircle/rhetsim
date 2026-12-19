use rhetsim_core::checker::CheckerMode;
use std::path::Path;

#[test]
fn production_catalog_excludes_test_fixtures() {
    let catalog = rhetsim_cli::catalog().expect("production catalog");
    assert!(catalog.get("rhetsim-cpu-mock").is_none());
    assert!(catalog.get("rhetsim-misc-hotplug-virtio-pci").is_none());
    assert!(catalog.get("rhetsim-cpu-riscv").is_some());
}

#[test]
fn groups_executable_units_by_scope() {
    let text = r#"
schema_version = 2
name = "two-scope"

[[domains]]
id = "root"

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-riscv"

[[domains]]
id = "dpu0"
parent = "root"
execution = { local = "deterministic" }

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-riscv"
"#;
    let loaded = rhetsim_manifest::load_document_from_str(text).expect("parse manifest");
    let catalog = rhetsim_cli::catalog().expect("catalog");
    let built = rhetsim_control::execute::build_platform(
        &loaded.document,
        Path::new(""),
        CheckerMode::Off,
        None,
        catalog,
        None,
        None,
    )
    .expect("build platform");

    assert_eq!(built.scopes.len(), 2);
    assert_eq!(built.scopes[0].id, 0);
    assert_eq!(built.scopes[0].exec_units, 1);
    assert_eq!(built.scopes[1].id, 1);
    assert_eq!(built.scopes[1].exec_units, 1);
    assert_eq!(built.platform.scopes().len(), 2);
    assert_eq!(built.exec_units.len(), 2);
}
