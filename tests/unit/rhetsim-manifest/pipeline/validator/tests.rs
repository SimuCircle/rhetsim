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
            Err(rhetsim_core::error::OmniError::InvalidConfig(
                "probe".into(),
            ))
        })
        .build()
        .expect("dram class");
    catalog.insert(dram).expect("insert dram");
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
        kind = "mock-cpu"
        [[units]]
        id = "cpu0"
        kind = "mock-cpu"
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
        kind = "mock-cpu"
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
        kind = "mock-cpu"
        [[units]]
        id = "gpgpu0"
        kind = "rhetsim-accel-gpgpu"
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
        kind = "mock-cpu"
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
        kind = "mock-cpu"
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
        kind = "mock-cpu"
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
fn rejects_legacy_x86_boot_fields_in_unit_config() {
    let report = validate(
        r#"
        name = "legacy-x86"
        [[units]]
        id = "cpu0"
        kind = "rhetsim-cpu-x86"
        [units.config]
        harts = 1
        memory_size = 16777216
        payload = "hello.bin"
        console = true
        "#,
    );
    assert!(
        report
            .errors
            .iter()
            .any(|error| error.contains("config.memory_size")),
        "{:?}",
        report.errors
    );
    assert!(
        report
            .errors
            .iter()
            .any(|error| error.contains("config.payload")),
        "{:?}",
        report.errors
    );
    assert!(
        report
            .errors
            .iter()
            .any(|error| error.contains("config.console")),
        "{:?}",
        report.errors
    );
}

#[test]
fn rejects_legacy_x86_device_fields_in_unit_config() {
    let report = validate(
        r#"
        name = "legacy-x86-devices"
        [[units]]
        id = "cpu0"
        kind = "rhetsim-cpu-x86"
        [units.config]
        harts = 1
        virtio_blk = ["disk.img"]
        virtio_console = true
        virtio_net = true
        net_backend = "user"
        virtio_iommu = true
        riscv_soc = true
        "#,
    );
    for key in [
        "virtio_blk",
        "virtio_console",
        "virtio_net",
        "net_backend",
        "virtio_iommu",
        "riscv_soc",
    ] {
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.contains(&format!("config.{key}"))),
            "missing config.{key}: {:?}",
            report.errors
        );
    }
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
fn normalizes_g_and_b_aliases() {
    let g = normalize_isa("rv64gc");
    for extension in ["i", "m", "a", "f", "d", "c", "zicsr", "zifencei"] {
        assert!(g.contains(extension), "{extension}");
    }
    let b = normalize_isa("rv64imacb");
    for extension in ["zba", "zbb", "zbs"] {
        assert!(b.contains(extension), "{extension}");
    }
}

#[test]
fn normalizes_vector_and_versioned_tokens() {
    let v = normalize_isa("rv64gcv");
    assert!(v.contains("v"), "{v:?}");
    assert!(v.contains("i"), "{v:?}");

    // A multi-letter tail without an underscore stays one token.
    let vendor = normalize_isa("rv64imafdcvxthead");
    assert!(vendor.contains("v"), "{vendor:?}");
    assert!(vendor.contains("xthead"), "{vendor:?}");

    // Trailing NpM version suffixes are stripped.
    let versioned = normalize_isa("RV64IMAFDC_ZICSR2P0_ZIFENCEI");
    assert!(versioned.contains("zicsr"), "{versioned:?}");
    assert!(!versioned.contains("zicsr2p0"), "{versioned:?}");
    assert!(versioned.contains("zifencei"), "{versioned:?}");
}

#[test]
fn dts_isa_reader_skips_extensions_property() {
    let dir = std::env::temp_dir().join(format!("rhetsim-dts-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("board.dts");
    std::fs::write(
        &path,
        r#"
        cpu@0 {
            riscv,isa = "rv64imac";
            riscv,isa-extensions = "i", "m", "a", "c";
        };
        "#,
    )
    .expect("write dts");
    let values = read_dts_isa(&path).expect("parse dts");
    assert_eq!(values, vec!["rv64imac".to_string()]);
    std::fs::remove_dir_all(&dir).ok();
}
