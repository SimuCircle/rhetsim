use rhetsim_fdt::Fdt;
use rhetsim_fdt::Node;
use rhetsim_fdt::Property;
use rhetsim_manifest::plans::dtb::*;
use std::path::Path;
use std::path::PathBuf;

fn reference_dtb(machine: &str, name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../platforms/reference")
        .join(machine)
        .join("soc")
        .join(name)
}

#[test]
fn reads_isa_from_reference_dtbs() {
    for (machine, name, prefix) in [
        ("embedded/riscv-virt", "riscv-virt.dtb", "rv64imac"),
        ("embedded/visionfive2", "u74.dtb", "rv64imafdc_"),
        ("embedded/c908-full", "c908-full.dtb", "rv64imafdc_"),
        (
            "server/riscv-virt-advanced",
            "riscv-virt-advanced.dtb",
            "rv64imafdc_",
        ),
    ] {
        let isa = read_cpu_isa_file(&reference_dtb(machine, name)).expect(name);
        assert_eq!(isa.len(), 2, "{name} should describe two CPUs");
        assert!(isa[0].starts_with(prefix), "{name}: {}", isa[0]);
        assert_eq!(isa[0], isa[1], "{name} harts should agree");
    }
}

#[test]
fn reads_per_hart_isa_from_canmv_k230() {
    let path = reference_dtb("embedded/canmv-k230", "k230.dtb");
    let data = std::fs::read(&path).expect("read k230.dtb");
    let entries = read_cpu_isa_entries(&data).expect("entries");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].reg, Some(0));
    assert_eq!(entries[0].isa.as_deref(), Some("rv64imac"));
    assert_eq!(entries[1].reg, Some(1));
    assert_eq!(entries[1].isa.as_deref(), Some("rv64imafdcv"));
}

#[test]
fn entries_tolerate_missing_reg_and_isa() {
    let mut root = Node::new("");
    let mut cpus = Node::new("cpus");
    let mut first = Node::new("cpu@0");
    first.set_property(Property::string("device_type", "cpu"));
    first.set_property(Property::string("riscv,isa", "rv64imac"));
    cpus.add_child(first);
    let mut second = Node::new("cpu@1");
    second.set_property(Property::string("device_type", "cpu"));
    cpus.add_child(second);
    root.add_child(cpus);

    let bytes = Fdt { root }.to_bytes().expect("serialize");
    let entries = read_cpu_isa_entries(&bytes).expect("entries");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].reg, None);
    assert_eq!(entries[0].isa.as_deref(), Some("rv64imac"));
    assert_eq!(entries[1].reg, None);
    assert_eq!(entries[1].isa, None);
}

#[test]
fn rejects_non_dtb_data() {
    let err = read_cpu_isa(&[0x55u8; 64]).unwrap_err();
    assert!(err.contains("bad magic"), "{err}");
}

#[test]
fn counts_reference_dtb_cpus() {
    for (machine, name) in [
        ("embedded/riscv-virt", "riscv-virt.dtb"),
        ("embedded/visionfive2", "u74.dtb"),
        ("embedded/c908-full", "c908-full.dtb"),
        ("embedded/canmv-k230", "k230.dtb"),
        ("server/riscv-virt-advanced", "riscv-virt-advanced.dtb"),
    ] {
        let count = count_cpu_nodes_bytes(
            &std::fs::read(reference_dtb(machine, name)).expect("read reference DTB"),
        )
        .expect(name);
        assert_eq!(count, 2, "{name} should describe two CPUs");
    }
}

#[test]
fn counts_device_type_cpus_and_ignores_cpu_map() {
    let mut root = Node::new("");
    let mut cpus = Node::new("cpus");
    for index in 0..4 {
        let mut cpu = Node::new(format!("cpu@{index}"));
        cpu.set_property(Property::string("device_type", "cpu"));
        cpus.add_child(cpu);
    }
    cpus.add_child(Node::new("cpu-map"));
    root.add_child(cpus);
    let fdt = Fdt { root };
    assert_eq!(count_cpu_nodes(&fdt), 4);
}

#[test]
fn falls_back_to_cpu_node_names() {
    let mut root = Node::new("");
    let mut cpus = Node::new("cpus");
    cpus.add_child(Node::new("cpu@0"));
    cpus.add_child(Node::new("cpu@1"));
    cpus.add_child(Node::new("cpu-map"));
    root.add_child(cpus);
    let fdt = Fdt { root };
    assert_eq!(count_cpu_nodes(&fdt), 2);
}

#[test]
fn missing_cpus_counts_zero() {
    let fdt = Fdt {
        root: Node::new(""),
    };
    assert_eq!(count_cpu_nodes(&fdt), 0);
}
