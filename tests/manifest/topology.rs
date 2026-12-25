//! Layered SoC / Board / Machine composition tests.

use rhetsim_fdt::{Fdt, Node, Property};
use rhetsim_manifest::manifest::{BusDesc, Manifest};
use rhetsim_manifest::{load_from_file, load_from_file_with_report};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn reference(name: &str) -> PathBuf {
    repo_root().join("platforms/cpu").join(name)
}

fn machine(name: &str) -> PathBuf {
    let path = match name {
        "riscv-virt" => "embedded/riscv-virt/machine.toml",
        "c908" => "embedded/c908/machine.toml",
        "visionfive2" => "embedded/visionfive2/machine.toml",
        "canmv-k230" => "embedded/canmv-k230/machine.toml",
        "x86-kvm" => "server/x86-kvm/machine.toml",
        other => panic!("unknown reference machine: {other}"),
    };
    reference(path)
}

fn unit_signature(unit: &rhetsim_manifest::UnitDesc) -> String {
    format!(
        "{}:{}:{:?}:{:?}:{}",
        unit.id, unit.kind, unit.backend, unit.timing, unit.config
    )
}

fn bus_signature(bus: &BusDesc) -> String {
    match bus {
        BusDesc::Mem {
            id,
            initiators,
            targets,
            ..
        } => {
            let mut initiators = initiators.clone();
            initiators.sort();
            let mut targets: Vec<String> = targets
                .iter()
                .map(|target| format!("{}@0x{:x}", target.unit, target.base))
                .collect();
            targets.sort();
            format!("mem:{id}:initiators={initiators:?}:targets={targets:?}")
        }
        other => format!("{other:?}"),
    }
}

fn unit_map(manifest: &Manifest) -> BTreeMap<String, String> {
    manifest
        .units
        .iter()
        .map(|unit| (unit.id.clone(), unit_signature(unit)))
        .collect()
}

fn bus_set(manifest: &Manifest) -> BTreeSet<String> {
    manifest.buses.iter().map(bus_signature).collect()
}

#[test]
fn all_reference_machines_still_load() {
    let mut paths = machine_files(&repo_root().join("platforms/cpu"));
    paths.extend(flat_manifest_files(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("manifest/fixtures"),
    ));
    assert!(!paths.is_empty());
    for path in paths {
        load_from_file(&path).unwrap_or_else(|error| {
            panic!("{}: {error}", path.display());
        });
    }
}

#[test]
fn device_project_board_and_soc_load() {
    for (project, soc_name, machine_name, device_kind, host_cpus) in [
        (
            "gpgpu/sagora",
            "sagora",
            "x86-kvm-gpgpu",
            "rhetsim-gpgpu-sagora",
            0,
        ),
        (
            "dpu/sapphire",
            "sapphire",
            "x86-kvm-dpu",
            "rhetsim-dpu-sapphire",
            0,
        ),
    ] {
        let root = repo_root().join("platforms/device").join(project);
        let board = std::fs::read_to_string(root.join("board.toml")).expect("board layer");
        let soc =
            std::fs::read_to_string(root.join(format!("soc/{soc_name}.toml"))).expect("SoC layer");
        let machine = format!("name = \"{machine_name}\"\nboard = \"board.toml\"\n");
        let manifest = rhetsim_manifest::load_layered_from_strs(&machine, &board, &soc, None)
            .unwrap_or_else(|error| panic!("{project}: {error}"));
        assert_eq!(manifest.name, machine_name);
        assert_eq!(
            manifest
                .units
                .iter()
                .filter(|unit| unit.kind == device_kind)
                .count(),
            1,
            "{project}"
        );
        assert_eq!(
            manifest
                .units
                .iter()
                .filter(|unit| unit.kind == "rhetsim-cpu-x86")
                .count(),
            host_cpus,
            "{project}"
        );
    }
}

#[test]
fn x86_kvm_host_units_live_on_the_cpu_board() {
    let root = repo_root().join("platforms/cpu/server/x86-kvm");
    let board: rhetsim_manifest::LayerDef =
        toml::from_str(&std::fs::read_to_string(root.join("board.toml")).expect("x86 board"))
            .expect("parse x86 board");
    let soc: rhetsim_manifest::LayerDef =
        toml::from_str(&std::fs::read_to_string(root.join("soc/x86-kvm.toml")).expect("x86 soc"))
            .expect("parse x86 soc");
    let board_ids: BTreeSet<&str> = board.units.iter().map(|unit| unit.id.as_str()).collect();
    assert!(soc.units.is_empty(), "SoC layer must not carry host units");
    for id in [
        "cpu0",
        "kvm-service0",
        "pci0",
        "pm-timer0",
        "smi0",
        "s5",
        "com1",
        "cmos0",
        "reset0",
        "fw-cfg0",
    ] {
        assert!(
            board_ids.contains(id),
            "x86 board is missing host unit {id}"
        );
    }
    let manifest = load_from_file(&machine("x86-kvm")).expect("x86-kvm machine");
    assert_eq!(
        manifest
            .units
            .iter()
            .filter(|unit| unit.kind == "rhetsim-cpu-x86")
            .count(),
        1
    );
    assert_eq!(manifest.units.len(), 10);
}

#[test]
fn machine_dtbs_exist_under_their_soc_directory() {
    for name in ["riscv-virt", "c908", "canmv-k230", "visionfive2"] {
        let path = machine(name);
        let manifest =
            load_from_file(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let Some(dtb) = manifest.boot.dtb else {
            continue;
        };
        let dtb = path.parent().expect("machine dir").join(&dtb);
        assert!(
            dtb.is_file(),
            "{}: missing DTB {}",
            path.display(),
            dtb.display()
        );
        assert!(
            dtb.starts_with(reference(name_dir(name)).join("soc")),
            "{name}: DTB should live under soc/, got {}",
            dtb.display()
        );
    }
}

fn name_dir(name: &str) -> &'static str {
    match name {
        "riscv-virt" => "embedded/riscv-virt",
        "c908" => "embedded/c908",
        "canmv-k230" => "embedded/canmv-k230",
        "visionfive2" => "embedded/visionfive2",
        other => panic!("unknown reference machine: {other}"),
    }
}

fn machine_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display())) {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            files.extend(machine_files(&path));
        } else if path.file_name().and_then(|name| name.to_str()) == Some("machine.toml") {
            files.push(path);
        }
    }
    files
}

fn flat_manifest_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display())) {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            files.extend(flat_manifest_files(&path));
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("toml") {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if name != "board.toml" && name != "soc.toml" {
                files.push(path);
            }
        }
    }
    files
}

#[test]
fn flattened_manifests_reload() {
    for name in ["riscv-virt", "c908", "canmv-k230", "visionfive2", "x86-kvm"] {
        let manifest = load_from_file(&machine(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        let text = rhetsim_manifest::loader::to_toml(&manifest)
            .unwrap_or_else(|e| panic!("{name}: flatten: {e}"));
        let reloaded = rhetsim_manifest::loader::from_toml(&text)
            .unwrap_or_else(|e| panic!("{name}: reload: {e}"));
        assert_eq!(manifest.name, reloaded.name, "{name}");
        assert_eq!(unit_map(&manifest), unit_map(&reloaded), "{name}");
        assert_eq!(bus_set(&manifest), bus_set(&reloaded), "{name}");
    }
}

#[test]
fn named_soc_compositions_load() {
    for (name, profiles, initiators) in [
        ("riscv-virt", ["virt", "virt"], 3),
        ("c908", ["c908", "c908"], 2),
        ("canmv-k230", ["c908", "c908v"], 6),
        ("visionfive2", ["u74", "u74"], 2),
    ] {
        let (manifest, report) =
            load_from_file_with_report(&machine(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(report.is_ok(), "{name}: {:?}", report.errors);

        let cpu_types: Vec<&str> = manifest
            .units
            .iter()
            .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
            .filter_map(|unit| unit.config.get("cpu_type").and_then(|value| value.as_str()))
            .collect();
        assert_eq!(cpu_types, profiles, "{name}");

        let mem = manifest
            .buses
            .iter()
            .find_map(|bus| match bus {
                BusDesc::Mem {
                    initiators,
                    targets,
                    ..
                } => Some((initiators, targets)),
                _ => None,
            })
            .expect("mem bus");
        assert_eq!(mem.0.len(), initiators, "{name}");
        let target_units: BTreeSet<&str> =
            mem.1.iter().map(|target| target.unit.as_str()).collect();
        assert!(target_units.contains("dram0"), "{name}");
        assert!(target_units.contains("uart0"), "{name}");
    }
}

#[test]
fn layered_manifest_accepts_per_cpu_profiles() {
    let dir = temp_dir("hetero-profiles");
    let dtb = write_mixed_dtb(&dir, "hetero.dtb", &["rv64imac", "rv64imafdcv"]);
    write_hetero_layer_fixture(&dir, "rv64imac", "c908", &["c908", "c908v"], &dtb);

    let (manifest, report) = load_from_file_with_report(&dir.join("machine.toml"))
        .unwrap_or_else(|error| panic!("heterogeneous profiles: {error}"));
    assert!(report.is_ok(), "{:?}", report.errors);
    let cpu_types: Vec<&str> = manifest
        .units
        .iter()
        .filter(|unit| unit.kind == "rhetsim-cpu-riscv")
        .filter_map(|unit| unit.config.get("cpu_type").and_then(|value| value.as_str()))
        .collect();
    assert_eq!(cpu_types, vec!["c908", "c908v"]);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn layered_manifest_defers_unknown_cpu_profile_to_component() {
    let dir = temp_dir("unknown-profile");
    let dtb = write_mixed_dtb(&dir, "unknown.dtb", &["rv64imac"]);
    write_hetero_layer_fixture(&dir, "rv64imac", "virt", &["not-a-cpu"], &dtb);

    // Layered manifest loading is architecture-agnostic: profile validation
    // belongs to the CPU component class.
    let manifest = load_from_file(&dir.join("machine.toml")).expect("manifest load");
    let cpu = manifest
        .units
        .iter()
        .find(|unit| unit.id == "cpu0")
        .expect("cpu0");
    let class = rhetsim_cpu_riscv::riscv_cpu_class().expect("riscv class");
    let error = class
        .validate_config_value(&cpu.config)
        .expect_err("unknown profile");
    assert!(error.contains("unknown RISC-V CPU type"), "{error}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn layered_manifest_merges_units_by_id_with_board_override() {
    let dir = temp_dir("duplicate-unit");
    std::fs::create_dir_all(&dir).expect("temp dir");
    std::fs::write(
        dir.join("soc.toml"),
        r#"
        name = "dup-soc"
        [[units]]
        id = "dram0"
        kind = "rhetsim-io-uart"
        [units.config]
        tag = "soc"
        "#,
    )
    .expect("soc");
    std::fs::write(
        dir.join("board.toml"),
        r#"
        name = "dup-board"
        [[units]]
        id = "dram0"
        kind = "rhetsim-io-uart"
        [units.config]
        tag = "board"
        "#,
    )
    .expect("board");
    std::fs::write(
        dir.join("machine.toml"),
        r#"
        name = "dup"
        soc = "soc.toml"
        board = "board.toml"
        "#,
    )
    .expect("machine");

    let manifest = load_from_file(&dir.join("machine.toml")).expect("merge by id");
    assert_eq!(manifest.units.len(), 1);
    assert_eq!(manifest.units[0].id, "dram0");
    assert_eq!(manifest.units[0].config["tag"], "board");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn machine_logical_board_and_device_references_load() {
    let dir = temp_dir("logical-refs");
    std::fs::write(
        dir.join("machine.toml"),
        r#"
name = "x86-kvm-dpu"
arch = "x86_64"
board = "x86-kvm"
devices = ["sapphire"]

[boot]
route = "platform"
memory = { size = 67108864 }
console = true
acpi = true
"#,
    )
    .expect("machine");

    let manifest = load_from_file(&dir.join("machine.toml")).expect("logical machine");
    assert_eq!(manifest.name, "x86-kvm-dpu");
    assert_eq!(manifest.units.len(), 11);
    assert_eq!(
        manifest
            .units
            .iter()
            .filter(|unit| unit.kind == "rhetsim-cpu-x86")
            .count(),
        1
    );
    let dpu = manifest
        .units
        .iter()
        .find(|unit| unit.id == "dpu")
        .expect("embedded sapphire device unit");
    assert_eq!(dpu.kind, "rhetsim-dpu-sapphire");
    assert_eq!(dpu.config["host"], "cpu0");
    assert_eq!(
        manifest.boot.memory.map(|memory| memory.size),
        Some(67108864)
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn machine_logical_gpgpu_device_reference_loads() {
    let dir = temp_dir("logical-gpgpu");
    std::fs::write(
        dir.join("machine.toml"),
        r#"
name = "x86-kvm-gpgpu"
arch = "x86_64"
board = "x86-kvm"
devices = ["sagora"]

[boot]
route = "platform"
"#,
    )
    .expect("machine");

    let manifest = load_from_file(&dir.join("machine.toml")).expect("logical gpgpu machine");
    assert_eq!(manifest.name, "x86-kvm-gpgpu");
    assert_eq!(manifest.units.len(), 11);
    let gpgpu = manifest
        .units
        .iter()
        .find(|unit| unit.id == "gpgpu0")
        .expect("embedded sagora gpgpu unit");
    assert_eq!(gpgpu.kind, "rhetsim-gpgpu-sagora");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn board_layer_may_reference_embedded_device() {
    let dir = temp_dir("board-device-ref");
    std::fs::write(
        dir.join("machine.toml"),
        r#"
name = "x86-kvm-dpu"
arch = "x86_64"

[boot]
route = "platform"

[board]
name = "x86-host-board"
devices = ["sapphire"]
"#,
    )
    .expect("machine");

    let manifest = load_from_file(&dir.join("machine.toml")).expect("board device ref");
    assert_eq!(manifest.units.len(), 11);
    assert!(manifest
        .units
        .iter()
        .any(|unit| unit.kind == "rhetsim-dpu-sapphire"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn inline_board_and_soc_are_authoritative_when_complete() {
    let dir = temp_dir("inline-board");
    std::fs::write(
        dir.join("machine.toml"),
        r#"
name = "inline-machine"
arch = "x86_64"

[boot]
route = "platform"

[board]
name = "inline-board"

[board.soc]
name = "inline-soc"

[[board.units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"

[board.units.config]
harts = 2

[[board.units]]
id = "custom0"
kind = "rhetsim-io-uart"
"#,
    )
    .expect("machine");

    let manifest = load_from_file(&dir.join("machine.toml")).expect("inline layers");
    assert_eq!(manifest.name, "inline-machine");
    let ids: Vec<&str> = manifest.units.iter().map(|unit| unit.id.as_str()).collect();
    assert_eq!(ids, vec!["cpu0", "custom0"]);
    let cpu = manifest
        .units
        .iter()
        .find(|unit| unit.id == "cpu0")
        .expect("cpu0");
    assert_eq!(cpu.config["harts"], 2);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn aarch64_is_canonical_and_quick_platforms_are_table_driven() {
    assert_eq!(rhetsim_manifest::normalize_arch("aarch64"), Some("aarch64"));
    assert_eq!(rhetsim_manifest::normalize_arch("arm64"), Some("aarch64"));
    assert_eq!(
        rhetsim_manifest::normalize_arch("arm64-v8a"),
        Some("aarch64")
    );
    assert!(rhetsim_manifest::supported_arches().contains(&"aarch64"));
    let quick: Vec<&str> = rhetsim_manifest::quick_platforms()
        .iter()
        .map(|quick| quick.platform)
        .collect();
    assert_eq!(quick, vec!["riscv-virt", "canmv-k230", "visionfive2"]);
    assert_eq!(
        rhetsim_manifest::find_quick_platform("virt").map(|quick| quick.platform),
        Some("riscv-virt")
    );
    for quick in rhetsim_manifest::quick_platforms() {
        assert!(
            rhetsim_manifest::find_platform(quick.platform).is_some(),
            "quick platform '{}' has no embedded platform entry",
            quick.platform
        );
    }
}

#[test]
fn quick_presets_are_declarative_data() {
    let presets = rhetsim_manifest::quick_presets::quick_presets();
    assert_eq!(presets.roles.riscv_cpu, "rhetsim-cpu-riscv");
    assert_eq!(presets.roles.x86_cpu, "rhetsim-cpu-x86");
    assert_eq!(presets.flat_boot.mode, "real16");
    for key in [
        "virtio-blk",
        "virtio-iommu",
        "virtio-console",
        "virtio-rng",
        "virtio-net",
        "dpu",
    ] {
        assert!(presets.device(key).is_some(), "missing device {key}");
    }
    let error = presets
        .require_device("missing-device")
        .expect_err("unknown template must fail");
    assert!(matches!(
        error,
        rhetsim_core::error::RhetError::InvalidConfig(_)
    ));
    assert!(error.to_string().contains("missing-device"), "{error}");
    let blk = presets.device("virtio-blk").expect("virtio-blk template");
    assert!(blk.pci && blk.repeatable);
    assert_eq!(blk.config.get("backend").map(String::as_str), Some("file"));
}

#[test]
fn arch_only_machine_selects_embedded_default_platform() {
    for (arch, expected_cpu_kind, expected_cpus) in [
        ("riscv64", "rhetsim-cpu-riscv", 2),
        ("x86_64", "rhetsim-cpu-x86", 1),
    ] {
        let dir = temp_dir(&format!("arch-default-{arch}"));
        std::fs::write(
            dir.join("machine.toml"),
            format!(
                r#"
name = "arch-default-{arch}"
arch = "{arch}"

[boot]
route = "platform"
"#
            ),
        )
        .expect("machine");
        let manifest = load_from_file(&dir.join("machine.toml")).expect("default platform");
        assert_eq!(manifest.name, format!("arch-default-{arch}"));
        assert_eq!(
            manifest
                .units
                .iter()
                .filter(|unit| unit.kind == expected_cpu_kind)
                .count(),
            expected_cpus
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[test]
fn partial_inline_board_overlays_embedded_default_by_id() {
    let dir = temp_dir("partial-board");
    std::fs::write(
        dir.join("machine.toml"),
        r#"
name = "x86-kvm-partial"
arch = "x86_64"

[boot]
route = "platform"

[board]
name = "partial-x86-board"

[[board.units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"

[board.units.config]
harts = 4
"#,
    )
    .expect("machine");

    let manifest = load_from_file(&dir.join("machine.toml")).expect("partial overlay");
    assert_eq!(
        manifest.units.len(),
        10,
        "same-id override must not duplicate"
    );
    let cpu = manifest
        .units
        .iter()
        .find(|unit| unit.id == "cpu0")
        .expect("cpu0");
    assert_eq!(cpu.config["harts"], 4);
    assert!(manifest.units.iter().any(|unit| unit.id == "pci0"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn inline_device_layer_is_supported() {
    let dir = temp_dir("inline-device");
    std::fs::write(
        dir.join("machine.toml"),
        r#"
name = "inline-device-machine"
arch = "x86_64"
board = "x86-kvm"
devices = [{ name = "demo-device", units = [{ id = "demo0", kind = "rhetsim-io-uart" }] }]

[boot]
route = "platform"
"#,
    )
    .expect("machine");

    let manifest = load_from_file(&dir.join("machine.toml")).expect("inline device");
    assert!(manifest.units.iter().any(|unit| unit.id == "demo0"));
    assert!(manifest.units.iter().any(|unit| unit.id == "cpu0"));
    assert_eq!(manifest.units.len(), 11);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn machine_requires_board_or_arch_and_rejects_bad_arch() {
    let dir = temp_dir("missing-board-arch");
    std::fs::write(
        dir.join("machine.toml"),
        r#"
name = "no-board"
devices = []

[boot]
route = "platform"
"#,
    )
    .expect("machine");
    let error = load_from_file(&dir.join("machine.toml")).expect_err("missing board/arch");
    assert!(
        format!("{error}").contains("board or arch is required"),
        "{error}"
    );

    std::fs::write(
        dir.join("machine.toml"),
        r#"
name = "bad-arch"
arch = "mips64"
board = "x86-kvm"
"#,
    )
    .expect("machine");
    let error = load_from_file(&dir.join("machine.toml")).expect_err("bad arch");
    assert!(
        format!("{error}").contains("unsupported architecture 'mips64'"),
        "{error}"
    );

    std::fs::write(
        dir.join("machine.toml"),
        r#"
name = "arch-mismatch"
arch = "riscv64"
board = "x86-kvm"
"#,
    )
    .expect("machine");
    let error = load_from_file(&dir.join("machine.toml")).expect_err("arch mismatch");
    assert!(
        format!("{error}").contains("does not match platform 'x86-kvm'"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn layered_composition_order_and_merge_rules_are_frozen() {
    let dir = temp_dir("merge-order");
    std::fs::write(
        dir.join("soc.toml"),
        r#"
name = "soc-name"

[[units]]
id = "soc-uart"
kind = "rhetsim-io-uart"

[[units]]
id = "board-uart"
kind = "rhetsim-io-uart"

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = ["soc-uart"]
targets = [{ unit = "soc-uart", base = 0x1000, size = 0x100 }]

[[buses]]
kind = "sync"
id = "sync-bus"
participants = ["soc-uart"]
time_quantum_ns = 10

[[buses]]
kind = "interconnect"
id = "noc"
addr_mode = "flat"
nodes = ["soc-uart"]

[[templates]]
id = "tpl-soc"
kind = "rhetsim-io-uart"

[[templates]]
id = "tpl-shared"
kind = "rhetsim-io-uart"
"#,
    )
    .expect("soc");
    std::fs::write(
        dir.join("board.toml"),
        r#"
name = "board-name"

[[units]]
id = "board-only-uart"
kind = "rhetsim-io-uart"

[[buses]]
kind = "mem"
id = "sys-bus"
overlap = true
initiators = ["board-only-uart"]
targets = [{ unit = "board-only-uart", base = 0x2000, size = 0x100 }]

[[buses]]
kind = "sync"
id = "sync-bus"
participants = ["board-only-uart"]
time_quantum_ns = 25

[[buses]]
kind = "interconnect"
id = "noc"
addr_mode = "flat"
nodes = ["board-only-uart"]

[[templates]]
id = "tpl-board"
kind = "rhetsim-io-uart"

[[templates]]
id = "tpl-shared"
kind = "rhetsim-io-custom"
"#,
    )
    .expect("board");
    std::fs::write(
        dir.join("machine.toml"),
        r#"
name = "machine-name"
board = "board.toml"
soc = "soc.toml"

[boot]
kernel = "machine-kernel"
append = "console=ttyS0"

[[slots]]
id = "slot-soc"
template = "tpl-soc"
[slots.bdf]
bus = 1
device = 0
function = 0
[slots.window]
base = 0x10000000
size = 0x1000

[[slots]]
id = "slot-board"
template = "tpl-board"
[slots.bdf]
bus = 2
device = 0
function = 0
[slots.window]
base = 0x10010000
size = 0x1000

[[slots]]
id = "slot-shared"
template = "tpl-shared"
[slots.bdf]
bus = 3
device = 0
function = 0
[slots.window]
base = 0x10020000
size = 0x1000
"#,
    )
    .expect("machine");

    let manifest = load_from_file(&dir.join("machine.toml")).expect("load layered machine");
    assert_eq!(manifest.name, "machine-name");
    assert_eq!(manifest.boot.kernel.as_deref(), Some("machine-kernel"));
    assert_eq!(manifest.boot.append.as_deref(), Some("console=ttyS0"));

    let unit_ids: Vec<&str> = manifest.units.iter().map(|unit| unit.id.as_str()).collect();
    assert_eq!(unit_ids, vec!["soc-uart", "board-uart", "board-only-uart"]);

    // Templates follow the same remove-then-push rule as units: a later
    // layer's override moves the id to the end of that layer's order.
    let template_ids: Vec<&str> = manifest
        .templates
        .iter()
        .map(|template| template.id.as_str())
        .collect();
    assert_eq!(template_ids, vec!["tpl-soc", "tpl-board", "tpl-shared"]);
    assert_eq!(manifest.templates[2].kind, "rhetsim-io-custom");

    let mem = manifest
        .buses
        .iter()
        .find_map(|bus| match bus {
            BusDesc::Mem {
                initiators,
                overlap,
                targets,
                ..
            } if bus.id() == "sys-bus" => Some((initiators, *overlap, targets)),
            _ => None,
        })
        .expect("merged mem bus");
    assert_eq!(
        mem.0,
        &vec!["soc-uart".to_string(), "board-only-uart".to_string()]
    );
    assert!(mem.1, "overlap is OR-combined");
    let target_units: Vec<&str> = mem.2.iter().map(|target| target.unit.as_str()).collect();
    assert_eq!(target_units, vec!["soc-uart", "board-only-uart"]);

    let sync = manifest
        .buses
        .iter()
        .find_map(|bus| match bus {
            BusDesc::Sync {
                participants,
                time_quantum_ns,
                ..
            } if bus.id() == "sync-bus" => Some((participants, *time_quantum_ns)),
            _ => None,
        })
        .expect("merged sync bus");
    assert_eq!(
        sync.0,
        &vec!["soc-uart".to_string(), "board-only-uart".to_string()]
    );
    assert_eq!(sync.1, 25, "sync quantum takes max");

    let interconnect_nodes = manifest
        .buses
        .iter()
        .find_map(|bus| match bus {
            BusDesc::Interconnect { nodes, .. } if bus.id() == "noc" => Some(nodes),
            _ => None,
        })
        .expect("merged interconnect bus");
    assert_eq!(
        interconnect_nodes,
        &vec!["soc-uart".to_string(), "board-only-uart".to_string()]
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn layered_composition_conflicts_are_rejected() {
    let dir = temp_dir("merge-conflicts");
    std::fs::write(
        dir.join("soc.toml"),
        r#"
name = "soc"
cpu_profile = "virt"
[[units]]
id = "soc-uart"
kind = "rhetsim-io-uart"
"#,
    )
    .expect("soc");
    std::fs::write(
        dir.join("board.toml"),
        r#"
name = "board"
cpu_profile = "u74"
[[units]]
id = "board-uart"
kind = "rhetsim-io-uart"
"#,
    )
    .expect("board");
    std::fs::write(
        dir.join("machine.toml"),
        r#"
name = "machine"
soc = "soc.toml"
board = "board.toml"
"#,
    )
    .expect("machine");
    let error = load_from_file(&dir.join("machine.toml")).expect_err("cpu_profile conflict");
    assert!(
        format!("{error}").contains("SoC and board layers disagree on 'cpu_profile'"),
        "{error}"
    );

    std::fs::write(
        dir.join("board.toml"),
        r#"
name = "board"
[[buses]]
kind = "irq"
id = "sys-bus"
connections = []
"#,
    )
    .expect("board");
    std::fs::write(
        dir.join("soc.toml"),
        r#"
name = "soc"
[[buses]]
kind = "mem"
id = "sys-bus"
initiators = []
targets = []
"#,
    )
    .expect("soc");
    let error = load_from_file(&dir.join("machine.toml")).expect_err("bus kind conflict");
    assert!(
        format!("{error}").contains("declared as both 'mem' and 'irq'"),
        "{error}"
    );

    std::fs::write(
        dir.join("soc.toml"),
        r#"
name = "soc"
[[buses]]
kind = "interconnect"
id = "noc"
addr_mode = "flat"
nodes = []
"#,
    )
    .expect("soc");
    std::fs::write(
        dir.join("board.toml"),
        r#"
name = "board"
[[buses]]
kind = "interconnect"
id = "noc"
addr_mode = "routed"
nodes = []
"#,
    )
    .expect("board");
    let error = load_from_file(&dir.join("machine.toml")).expect_err("interconnect conflict");
    assert!(
        format!("{error}").contains("conflicting interconnect address modes"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn machine_extends_overlays_base_boot_and_appends_inline_device() {
    let dir = temp_dir("extends");
    std::fs::write(
        dir.join("base.toml"),
        r#"
name = "base"
arch = "x86_64"
board = "x86-kvm"
devices = ["sapphire"]

[boot]
route = "platform"
memory = { size = 67108864 }
console = true
acpi = true
"#,
    )
    .expect("base");
    std::fs::write(
        dir.join("overlay.toml"),
        r#"
extends = "base.toml"
name = "overlay"

[boot]
memory = { size = 134217728 }
kernel = "overlay-kernel"

[[devices]]
name = "overlay-devices"

[[devices.units]]
id = "demo0"
kind = "rhetsim-io-uart"

[[devices.units]]
id = "dpu"
kind = "rhetsim-dpu-sapphire"

[devices.units.config]
host = "cpu0"
virtio_blk = true
"#,
    )
    .expect("overlay");

    let manifest = load_from_file(&dir.join("overlay.toml")).expect("extended machine");
    assert_eq!(manifest.name, "overlay");
    assert_eq!(
        manifest.boot.memory.map(|memory| memory.size),
        Some(134217728)
    );
    assert_eq!(manifest.boot.kernel.as_deref(), Some("overlay-kernel"));
    assert_eq!(
        manifest.boot.route,
        Some(rhetsim_manifest::manifest::BootRoute::Platform)
    );
    assert_eq!(manifest.boot.console, Some(true));
    assert_eq!(manifest.boot.acpi, Some(true));
    let ids: Vec<&str> = manifest.units.iter().map(|unit| unit.id.as_str()).collect();
    assert_eq!(
        &ids[ids.len() - 2..],
        &["demo0", "dpu"],
        "overlay device units must follow the inherited host units"
    );
    let dpu = manifest
        .units
        .iter()
        .find(|unit| unit.id == "dpu")
        .expect("overridden dpu unit");
    assert_eq!(dpu.kind, "rhetsim-dpu-sapphire");
    assert_eq!(dpu.config["virtio_blk"], true);
    assert_eq!(
        manifest
            .units
            .iter()
            .filter(|unit| unit.id == "dpu")
            .count(),
        1
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn machine_extends_cycle_is_rejected() {
    let dir = temp_dir("extends-cycle");
    std::fs::write(
        dir.join("a.toml"),
        "extends = \"b.toml\"\nname = \"a\"\narch = \"x86_64\"\n",
    )
    .expect("a");
    std::fs::write(
        dir.join("b.toml"),
        "extends = \"a.toml\"\nname = \"b\"\narch = \"x86_64\"\n",
    )
    .expect("b");
    let error = load_from_file(&dir.join("a.toml")).expect_err("cycle");
    assert!(format!("{error}").contains("extends cycle"), "{error}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn flat_manifest_rejects_unknown_fields() {
    let dir = temp_dir("unknown-flat-field");
    let manifest = dir.join("manifest.toml");
    std::fs::write(
        &manifest,
        r#"
name = "bad-flat"
bogus = 1

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
"#,
    )
    .expect("write manifest");
    let error = load_from_file(&manifest).expect_err("unknown top-level field");
    let message = error.to_string();
    assert!(
        message.contains("unknown field") || message.contains("bogus"),
        "{message}"
    );
    assert!(
        message.contains(&format!("{}:3:", manifest.display())),
        "{message}"
    );

    std::fs::write(
        &manifest,
        r#"
name = "bad-bus"
[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
[[buses]]
kind = "irq"
id = "irq0"
[[buses.connections]]
from = "uart0"
to = "uart0"
irq = 1
bogus = 2
"#,
    )
    .expect("write bus manifest");
    let error = load_from_file(&manifest).expect_err("unknown bus field");
    let message = error.to_string();
    assert!(
        message.contains("unknown field") || message.contains("bogus"),
        "{message}"
    );

    std::fs::write(
        &manifest,
        r#"
name = "bad-bus-field"
[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
[[buses]]
kind = "irq"
id = "irq0"
connections = []
bogus = 1
"#,
    )
    .expect("write bus-field manifest");
    let error = load_from_file(&manifest).expect_err("unknown bus variant field");
    let message = error.to_string();
    assert!(
        message.contains("unknown field") || message.contains("bogus"),
        "{message}"
    );

    std::fs::write(
        &manifest,
        r#"
name = "bad-count"
[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
count = { from = 1, to = 2, bogus = 3 }
"#,
    )
    .expect("write count manifest");
    let error = load_from_file(&manifest).expect_err("unknown count field");
    let message = error.to_string();
    assert!(
        message.contains("unknown field") || message.contains("bogus") || message.contains("count"),
        "{message}"
    );

    std::fs::write(
        &manifest,
        r#"
name = "bad-target"
[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
[[buses]]
kind = "mem"
id = "sys-bus"
initiators = []
[[buses.targets]]
unit = "uart0"
base = 0x1000
bogus = 1
"#,
    )
    .expect("write target manifest");
    let error = load_from_file(&manifest).expect_err("unknown target field");
    let message = error.to_string();
    assert!(
        message.contains("unknown field") || message.contains("bogus"),
        "{message}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn semantic_errors_include_file_and_line() {
    let dir = temp_dir("semantic-line");
    let manifest = dir.join("manifest.toml");
    std::fs::write(
        &manifest,
        r#"
name = "dupe"

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"
"#,
    )
    .expect("write duplicate manifest");
    let error = load_from_file(&manifest).expect_err("duplicate unit id");
    let message = error.to_string();
    assert!(
        message.contains(&format!("{}:9:", manifest.display()))
            && message.contains("duplicate unit id 'uart0'"),
        "{message}"
    );

    std::fs::write(
        &manifest,
        r#"
name = "dangling"

[[units]]
id = "uart0"
kind = "rhetsim-io-uart"

[[buses]]
kind = "irq"
id = "irq0"
[[buses.connections]]
from = "uart0"
to = "missing0"
irq = 10
"#,
    )
    .expect("write dangling manifest");
    let error = load_from_file(&manifest).expect_err("dangling reference");
    let message = error.to_string();
    assert!(
        message.contains(&format!("{}:13:", manifest.display()))
            && message.contains("unknown unit 'missing0'"),
        "{message}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn layered_duplicate_slot_points_at_later_declaring_layer() {
    let dir = temp_dir("layered-duplicate-slot");
    std::fs::create_dir_all(&dir).expect("temp dir");
    let layer = |tag: &str| {
        format!(
            r#"
name = "{tag}"
[[templates]]
id = "endpoint"
kind = "rhetsim-misc-hotplug-endpoint"
[[slots]]
id = "slot0"
template = "endpoint"
intx = 7
[slots.bdf]
bus = 1
device = 0
function = 0
[slots.window]
base = 0x10000000
size = 0x1000
"#
        )
    };
    std::fs::write(dir.join("soc.toml"), layer("dup-soc")).expect("soc");
    std::fs::write(dir.join("board.toml"), layer("dup-board")).expect("board");
    std::fs::write(
        dir.join("machine.toml"),
        "name = \"dup-machine\"\nsoc = \"soc.toml\"\nboard = \"board.toml\"\n",
    )
    .expect("machine");
    let error = load_from_file(&dir.join("machine.toml")).expect_err("duplicate slot");
    let message = error.to_string();
    assert!(
        message.contains("board.toml:7:") && message.contains("duplicate slot id 'slot0'"),
        "{message}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn layered_semantic_errors_include_source_file_and_line() {
    let dir = temp_dir("layered-semantic-line");
    std::fs::write(
        dir.join("board.toml"),
        "name = \"board\"\nsoc = \"soc.toml\"\ncpu_profile = \"u74\"\n",
    )
    .expect("board");
    std::fs::write(
        dir.join("soc.toml"),
        "name = \"soc\"\ncpu_profile = \"virt\"\n",
    )
    .expect("soc");
    std::fs::write(
        dir.join("machine.toml"),
        "name = \"machine\"\nboard = \"board.toml\"\n",
    )
    .expect("machine");
    let error = load_from_file(&dir.join("machine.toml")).expect_err("cpu_profile conflict");
    let message = error.to_string();
    assert!(
        message.contains("board.toml:3:") && message.contains("cpu_profile"),
        "{message}"
    );

    std::fs::write(dir.join("soc.toml"), "name = \"soc\"\nbogus = 1\n").expect("bad soc");
    let error = load_from_file(&dir.join("machine.toml")).expect_err("unknown layer field");
    let message = error.to_string();
    assert!(
        message.contains("soc.toml:2:")
            && (message.contains("unknown field") || message.contains("bogus")),
        "{message}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rhetsim-topology-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn write_hetero_layer_fixture(
    dir: &Path,
    isa: &str,
    cpu_profile: &str,
    cpu_types: &[&str],
    dtb: &Path,
) {
    let mut units = String::new();
    for (index, cpu_type) in cpu_types.iter().enumerate() {
        units.push_str(&format!(
            r#"
[[units]]
id = "cpu{index}"
kind = "rhetsim-cpu-riscv"
[units.config]
cpu_type = "{cpu_type}"
"#
        ));
    }
    std::fs::write(
        dir.join("soc.toml"),
        format!(
            r#"
name = "test-soc"
isa = "{isa}"
cpu_profile = "{cpu_profile}"
{units}"#
        ),
    )
    .expect("soc");
    std::fs::write(dir.join("board.toml"), "name = \"test-board\"\n").expect("board");
    std::fs::write(
        dir.join("machine.toml"),
        format!(
            r#"
name = "test-machine"
soc = "soc.toml"
board = "board.toml"

[boot]
dtb = "{}"
"#,
            dtb.display()
        ),
    )
    .expect("machine");
}

fn write_mixed_dtb(dir: &Path, name: &str, isas: &[&str]) -> PathBuf {
    let mut root = Node::new("");
    let mut cpus = Node::new("cpus");
    for (index, isa) in isas.iter().enumerate() {
        let mut cpu = Node::new(format!("cpu@{index}"));
        cpu.set_property(Property::string("device_type", "cpu"));
        cpu.set_property(Property::cells("reg", &[index as u32]));
        cpu.set_property(Property::string("riscv,isa", isa));
        cpus.add_child(cpu);
    }
    root.add_child(cpus);
    let bytes = Fdt::new(root).to_bytes().expect("serialize dtb");
    let path = dir.join(name);
    std::fs::write(&path, bytes).expect("write dtb");
    path
}
