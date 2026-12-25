use rhetsim_kit::catalog::ComponentCatalog;
use rhetsim_manifest::loader::from_toml;
use rhetsim_manifest::pipeline::validator::*;

fn validate(toml: &str) -> ValidationReport {
    Validator::new()
        .validate(&from_toml(toml).expect("parse manifest"))
        .expect("validate")
}

fn catalog_with_dram() -> ComponentCatalog {
    use rhetsim_kit::behavior::{ComponentBehavior, MemoryBehavior};
    use rhetsim_kit::class::{ComponentCategory, ComponentClass};
    let mut catalog = ComponentCatalog::default();
    let dram = ComponentClass::builder("rhetsim-mem-dram", ComponentCategory::Memory)
        .behavior(ComponentBehavior::new().with_memory(MemoryBehavior {}))
        .memory_factory(|_| {
            Err(rhetsim_core::error::RhetError::InvalidConfig(
                "probe".into(),
            ))
        })
        .build()
        .expect("dram class");
    catalog.insert(dram).expect("insert dram");
    catalog
        .insert(rhetsim_cpu_mock::mock_cpu_class().expect("mock CPU class"))
        .expect("insert mock CPU");
    catalog
}

fn validate_with_catalog(toml: &str) -> ValidationReport {
    let catalog = catalog_with_dram();
    Validator::new()
        .validate_with_catalog(&from_toml(toml).expect("parse manifest"), &catalog)
        .expect("validate")
}

#[test]
fn rejects_duplicate_units_and_buses() {
    let report = validate(
        r#"
        name = "dupes"
        [[units]]
        id = "cpu0"
        kind = "rhetsim-cpu-mock"
        [[units]]
        id = "cpu0"
        kind = "rhetsim-cpu-mock"
        [[buses]]
        kind = "data"
        id = "data0"
        producers = []
        consumers = []
        [[buses]]
        kind = "data"
        id = "data0"
        producers = []
        consumers = []
        "#,
    );
    assert!(report
        .errors
        .iter()
        .any(|e| e.contains("duplicate unit id")));
    assert!(report.errors.iter().any(|e| e.contains("duplicate bus id")));
}

#[test]
fn rejects_dangling_bus_references() {
    let report = validate(
        r#"
        name = "dangling"
        [[units]]
        id = "cpu0"
        kind = "rhetsim-cpu-mock"
        [[buses]]
        kind = "mem"
        id = "sys-bus"
        initiators = ["cpu0", "cpu9"]
        [[buses.targets]]
        unit = "dram9"
        base = 0x80000000
        "#,
    );
    assert!(report
        .errors
        .iter()
        .any(|e| e.contains("unknown initiator 'cpu9'")));
    assert!(report
        .errors
        .iter()
        .any(|e| e.contains("unknown target unit 'dram9'")));
}

#[test]
fn accepts_signal_suffix_references() {
    let report = validate(
        r#"
        name = "signals"
        [[units]]
        id = "soc"
        kind = "rhetsim-cpu-mock"
        [[units]]
        id = "gpgpu0"
        kind = "rhetsim-gpgpu-sagora"
        [[buses]]
        kind = "reset"
        id = "reset0"
        [[buses.connections]]
        from = "soc.reset_ctrl.perst#"
        to = "gpgpu0.reset_in"
        "#,
    );
    assert!(report.is_ok(), "{:?}", report.errors);
}

#[test]
fn rejects_overlapping_memory_targets() {
    let report = validate_with_catalog(
        r#"
        name = "overlap"
        [[units]]
        id = "cpu0"
        kind = "rhetsim-cpu-mock"
        [[units]]
        id = "dram0"
        kind = "rhetsim-mem-dram"
        [units.config]
        size_mb = 64
        [[units]]
        id = "dram1"
        kind = "rhetsim-mem-dram"
        [units.config]
        size_mb = 64
        [[buses]]
        kind = "mem"
        id = "sys-bus"
        initiators = ["cpu0"]
        [[buses.targets]]
        unit = "dram0"
        base = 0x80000000
        [[buses.targets]]
        unit = "dram1"
        base = 0x80001000
        "#,
    );
    assert!(report.errors.iter().any(|e| e.contains("overlap")));
}

#[test]
fn allows_adjacent_memory_targets() {
    let report = validate_with_catalog(
        r#"
        name = "adjacent"
        [[units]]
        id = "cpu0"
        kind = "rhetsim-cpu-mock"
        [[units]]
        id = "dram0"
        kind = "rhetsim-mem-dram"
        [units.config]
        size_mb = 64
        [[units]]
        id = "dram1"
        kind = "rhetsim-mem-dram"
        [units.config]
        size_mb = 64
        [[buses]]
        kind = "mem"
        id = "sys-bus"
        initiators = ["cpu0"]
        [[buses.targets]]
        unit = "dram0"
        base = 0x80000000
        [[buses.targets]]
        unit = "dram1"
        base = 0x84000000
        "#,
    );
    assert!(report.is_ok(), "{:?}", report.errors);
}

#[test]
fn overlap_bus_allows_aliases() {
    let report = validate(
        r#"
        name = "aliases"
        [[units]]
        id = "cpu0"
        kind = "rhetsim-cpu-mock"
        [[units]]
        id = "dram0"
        kind = "rhetsim-mem-dram"
        [units.config]
        size_mb = 64
        [[units]]
        id = "dram1"
        kind = "rhetsim-mem-dram"
        [units.config]
        size_mb = 64
        [[buses]]
        kind = "mem"
        id = "sys-bus"
        overlap = true
        initiators = ["cpu0"]
        [[buses.targets]]
        unit = "dram0"
        base = 0x80000000
        [[buses.targets]]
        unit = "dram1"
        base = 0x80000000
        "#,
    );
    assert!(report.is_ok(), "{:?}", report.errors);
}

#[test]
fn rejects_unknown_unit_kind_with_catalog() {
    let report = validate_with_catalog(
        r#"
        name = "unknown-kind"
        [[units]]
        id = "mystery0"
        kind = "missing-kind"
        "#,
    );
    assert!(
        report
            .errors
            .iter()
            .any(|e| e.contains("unknown unit kind 'missing-kind'") && e.contains("mystery0")),
        "{:?}",
        report.errors
    );
}

#[test]
fn rejects_irq_connection_without_line() {
    let report = validate(
        r#"
        name = "missing-irq"
        [[units]]
        id = "uart0"
        kind = "rhetsim-io-uart"
        [[units]]
        id = "plic0"
        kind = "rhetsim-intc-plic"
        [[buses]]
        kind = "irq"
        id = "plic-irq"
        [[buses.connections]]
        from = "uart0"
        to = "plic0"
        "#,
    );
    assert!(
        report
            .errors
            .iter()
            .any(|e| e.contains("bus 'plic-irq'") && e.contains("has no `irq` line")),
        "{:?}",
        report.errors
    );
}

#[test]
fn rejects_zero_boot_memory() {
    let loaded = rhetsim_manifest::loader::load_document_from_str(
        r#"
schema_version = 2
name = "zero-memory"
[[domains]]
id = "root"

[domains.boot]
firmware = "OVMF.fd"
memory = { size = 0 }
"#,
    );
    let error = loaded.expect_err("zero memory");
    assert!(error.to_string().contains("memory.size"), "{error}");
}

#[test]
fn rejects_memory_units_and_targets_above_64_gib() {
    use rhetsim_kit::behavior::MAX_MEMORY_SIZE_BYTES;
    let too_big = MAX_MEMORY_SIZE_BYTES + 1;
    let report = validate_with_catalog(&format!(
        r#"
        name = "oversized-memory"
        [[units]]
        id = "cpu0"
        kind = "rhetsim-cpu-mock"
        [[units]]
        id = "dram0"
        kind = "rhetsim-mem-dram"
        [units.config]
        size = {too_big}
        "#
    ));
    assert!(
        report
            .errors
            .iter()
            .any(|error| error.contains("exceeds the maximum")),
        "{:?}",
        report.errors
    );

    let report = validate(&format!(
        r#"
        name = "oversized-target"
        [[units]]
        id = "cpu0"
        kind = "rhetsim-cpu-mock"
        [[buses]]
        kind = "mem"
        id = "sys"
        initiators = ["cpu0"]
        [[buses.targets]]
        unit = "cpu0"
        base = 0x80000000
        size = {too_big}
        "#
    ));
    assert!(
        report
            .errors
            .iter()
            .any(|error| error.contains("exceeds the maximum")),
        "{:?}",
        report.errors
    );
}
