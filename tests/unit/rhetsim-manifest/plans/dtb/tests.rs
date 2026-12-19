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
fn rejects_non_dtb_data() {
    let err = count_cpu_nodes_bytes(&[0x55u8; 64]).unwrap_err();
    assert!(err.contains("bad magic"), "{err}");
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
