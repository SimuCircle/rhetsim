use rhetsim_fdt::Fdt;
use rhetsim_fdt::Node;
use rhetsim_fdt::Property;
use rhetsim_realizer::boot_prepare::*;

fn base_dtb() -> Vec<u8> {
    let mut plic = Node::new("plic@c000000");
    plic.set_property(Property::strings("compatible", &["riscv,plic0"]));
    plic.set_property(Property::cells("phandle", &[7]));
    let mut soc = Node::new("soc");
    soc.add_child(plic);
    let mut root = Node::new("");
    root.add_child(soc);
    Fdt { root }.to_bytes().expect("build base DTB")
}

fn dtb_with_memory(base: u64, size: u64) -> Vec<u8> {
    let mut memory = Node::new(format!("memory@{base:x}"));
    memory.set_property(Property::strings("device_type", &["memory"]));
    memory.set_property(Property::cells("reg", &address_size_cells(base, size)));
    let mut root = Node::new("");
    root.add_child(memory);
    Fdt { root }.to_bytes().expect("build memory DTB")
}

fn dtb_memory_reg(data: &[u8]) -> Option<(u64, u64)> {
    let fdt = Fdt::parse(data).expect("parse");
    let node = fdt
        .root
        .children
        .iter()
        .find(|child| child.name.starts_with("memory@"))?;
    let cells = node.cells("reg")?;
    match cells.as_slice() {
        [high, low, high2, low2] => Some((
            (u64::from(*high) << 32) | u64::from(*low),
            (u64::from(*high2) << 32) | u64::from(*low2),
        )),
        _ => None,
    }
}

#[test]
fn memory_node_is_untouched_without_an_override() {
    // The K230 board DTB deliberately declares less than the board DRAM;
    // without -m the node must stay exactly as authored.
    let data = dtb_with_memory(0x8200_0000, 0x07E0_0000);
    let patched = patch_boot_dtb(
        &data,
        &DtbPatchSpec {
            bootargs: None,
            initrd: None,
            memory_size: None,
            dram_base: 0x0,
            dram_size: 0x2000_0000,
            virtio_nodes: &[],
            boundary_nodes: &[],
            pci: None,
            reset_mmio: None,
        },
    )
    .expect("patch");
    assert_eq!(
        dtb_memory_reg(&patched),
        Some((0x8200_0000, 0x07E0_0000)),
        "memory node must be untouched without an override"
    );
}

#[test]
fn memory_override_within_dram_range_patches_the_node() {
    let data = dtb_with_memory(0x8000_0000, 0x2000_0000);
    let patched = patch_boot_dtb(
        &data,
        &DtbPatchSpec {
            bootargs: None,
            initrd: None,
            memory_size: Some(0x4000_0000),
            dram_base: 0x8000_0000,
            dram_size: 0x4000_0000,
            virtio_nodes: &[],
            boundary_nodes: &[],
            pci: None,
            reset_mmio: None,
        },
    )
    .expect("patch");
    assert_eq!(
        dtb_memory_reg(&patched),
        Some((0x8000_0000, 0x4000_0000)),
        "override must resize the node in place"
    );
}

#[test]
fn memory_override_beyond_dram_range_is_rejected() {
    let data = dtb_with_memory(0x8200_0000, 0x07E0_0000);
    // 0x8200_0000 + 0x2000_0000 = 0xA200_0000 lies beyond the 512MiB
    // DRAM at 0x0..0x2000_0000.
    let error = patch_boot_dtb(
        &data,
        &DtbPatchSpec {
            bootargs: None,
            initrd: None,
            memory_size: Some(0x2000_0000),
            dram_base: 0x0,
            dram_size: 0x2000_0000,
            virtio_nodes: &[],
            boundary_nodes: &[],
            pci: None,
            reset_mmio: None,
        },
    )
    .expect_err("out-of-range override must fail");
    assert!(error.contains("exceeds the domain DRAM range"), "{error}");
}

#[test]
fn boundary_boot_dtb_node_is_generated() {
    let base = Fdt::parse(&base_dtb()).expect("parse base");
    assert!(plic_phandle(&base.root).is_some());
    let specs = [BoundaryDtNode {
        base: 0x3000_0000,
        size: 0x1000,
        irq: Some(5),
        boundary_id: "mbox0",
        side: "a",
    }];
    let patched = patch_boot_dtb(
        &base_dtb(),
        &DtbPatchSpec {
            bootargs: None,
            initrd: None,
            memory_size: None,
            dram_base: 0x8000_0000,
            dram_size: 0x4000_0000,
            virtio_nodes: &[],
            boundary_nodes: &specs,
            pci: None,
            reset_mmio: None,
        },
    )
    .expect("patch DTB");
    let fdt = Fdt::parse(&patched).expect("parse patched DTB");
    let node = fdt.find("/soc/channel@30000000").expect("channel node");
    assert_eq!(
        node.property("compatible")
            .and_then(|property| property.as_strings()),
        Some(vec!["rhetsim,boundary-channel"])
    );
    assert_eq!(node.cells("reg"), Some(vec![0, 0x3000_0000, 0, 0x1000]));
    assert_eq!(node.cells("interrupt-parent"), Some(vec![7]));
    assert_eq!(node.cells("interrupts"), Some(vec![5]));
    assert_eq!(node.string("rhetsim,boundary-id"), Some("mbox0"));
    assert_eq!(node.string("rhetsim,side"), Some("a"));
    assert_eq!(node.string("status"), Some("okay"));
}

#[test]
fn boundary_dtb_without_irq_omits_interrupts() {
    let specs = [BoundaryDtNode {
        base: 0x3000_1000,
        size: 0x1000,
        irq: None,
        boundary_id: "mbox1",
        side: "b",
    }];
    let patched = patch_boot_dtb(
        &base_dtb(),
        &DtbPatchSpec {
            bootargs: None,
            initrd: None,
            memory_size: None,
            dram_base: 0x8000_0000,
            dram_size: 0x4000_0000,
            virtio_nodes: &[],
            boundary_nodes: &specs,
            pci: None,
            reset_mmio: None,
        },
    )
    .expect("patch DTB");
    let fdt = Fdt::parse(&patched).expect("parse patched DTB");
    let node = fdt.find("/soc/channel@30001000").expect("channel node");
    assert_eq!(
        node.property("compatible")
            .and_then(|property| property.as_strings()),
        Some(vec!["rhetsim,boundary-channel"])
    );
    assert!(node.property("interrupt-parent").is_none());
    assert!(node.property("interrupts").is_none());
    assert_eq!(node.string("rhetsim,side"), Some("b"));
}
