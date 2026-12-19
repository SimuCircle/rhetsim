use rhetsim_fdt::Fdt;
use rhetsim_fdt::Node;
use rhetsim_fdt::Property;
use rhetsim_kit::error::OmniResult;
use rhetsim_kit::system_desc::{
    CellValue, PhandleRef, PropValue, SystemDescCtx, SystemDescFormats, SystemDescSink,
    SystemDescUnit, SystemDescriber,
};
use rhetsim_kit::{ComponentCatalog, ComponentCategory, ComponentClass, ComponentRole, DomainPath};
use rhetsim_manifest::manifest::{BusDesc, IrqConnectionDesc, MemTargetDesc, UnitDesc};
use rhetsim_manifest::{
    load_document_from_str, load_from_file, ExpandedManifest, ManifestDocument,
};
use rhetsim_realizer::boot_prepare::*;
use std::path::{Path, PathBuf};

fn base_dtb() -> Vec<u8> {
    let mut plic = Node::new("interrupt-controller@c000000");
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

fn expanded_with_unit(unit: &str) -> ExpandedManifest {
    let text = format!(
        "schema_version = 2\nname = \"boot-prepare\"\n\n[[domains]]\nid = \"root\"\n{unit}"
    );
    match load_document_from_str(&text)
        .expect("parse manifest")
        .document
    {
        ManifestDocument::Expanded(expanded) => expanded,
        ManifestDocument::Author(_) => panic!("expected expanded manifest"),
    }
}

struct FakeIntcDescriber {
    unit_id: String,
}

impl SystemDescriber for FakeIntcDescriber {
    fn supported_formats(&self) -> SystemDescFormats {
        SystemDescFormats::DTB
    }

    fn describe(
        &mut self,
        _ctx: &SystemDescCtx<'_>,
        out: &mut dyn SystemDescSink,
    ) -> OmniResult<()> {
        let path = "/soc/interrupt-controller@c000000";
        out.bind_unit(&self.unit_id, path);
        out.add_node(path)?;
        out.set_property(
            path,
            "phandle",
            PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::unit(
                self.unit_id.clone(),
            ))]),
        )?;
        Ok(())
    }
}

fn intc_catalog() -> ComponentCatalog {
    let mut catalog = ComponentCatalog::new();
    let class = ComponentClass::builder("test-intc", ComponentCategory::InterruptController)
        .roles(&[ComponentRole::IrqProvider])
        .system_describer(|unit: &SystemDescUnit| {
            Ok(Box::new(FakeIntcDescriber {
                unit_id: unit.id.clone(),
            }))
        })
        .unit_factory(|_| {
            Err(rhetsim_core::error::OmniError::InvalidConfig(
                "test describer only".to_string(),
            ))
        })
        .build()
        .expect("test intc class");
    catalog.insert(class).expect("insert test intc class");
    catalog
}

#[test]
fn memory_node_is_untouched_without_an_override() {
    // The K230 board DTB deliberately declares less than the board DRAM;
    // without -m the node must stay exactly as authored.
    let data = dtb_with_memory(0x8200_0000, 0x07E0_0000);
    let expanded = expanded_with_unit("");
    let patched = patch_root_dtb(
        &data,
        &expanded,
        &DomainPath::root(),
        &ComponentCatalog::new(),
        None,
        None,
        &[],
        None,
        0x0,
        0x2000_0000,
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
    let expanded = expanded_with_unit("");
    let patched = patch_root_dtb(
        &data,
        &expanded,
        &DomainPath::root(),
        &ComponentCatalog::new(),
        None,
        None,
        &[],
        Some(0x4000_0000),
        0x8000_0000,
        0x4000_0000,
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
    let expanded = expanded_with_unit("");
    let error = patch_root_dtb(
        &data,
        &expanded,
        &DomainPath::root(),
        &ComponentCatalog::new(),
        None,
        None,
        &[],
        Some(0x2000_0000),
        0x0,
        0x2000_0000,
    )
    .expect_err("out-of-range override must fail");
    let error = error.to_string();
    assert!(error.contains("exceeds the domain DRAM range"), "{error}");
}

#[test]
fn boundary_boot_dtb_node_is_generated() {
    let expanded =
        expanded_with_unit("\n[[domains.units]]\nid = \"plic0\"\nkind = \"test-intc\"\n");
    let specs = [BoundaryDtNode {
        base: 0x3000_0000,
        size: 0x1000,
        irq: Some(5),
        irq_parent: Some("plic0"),
        boundary_id: "mbox0",
        side: "a",
    }];
    let patched = patch_root_dtb(
        &base_dtb(),
        &expanded,
        &DomainPath::root(),
        &intc_catalog(),
        None,
        None,
        &specs,
        None,
        0x8000_0000,
        0x4000_0000,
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
    let expanded = expanded_with_unit("");
    let specs = [BoundaryDtNode {
        base: 0x3000_1000,
        size: 0x1000,
        irq: None,
        irq_parent: None,
        boundary_id: "mbox1",
        side: "b",
    }];
    let patched = patch_root_dtb(
        &base_dtb(),
        &expanded,
        &DomainPath::root(),
        &ComponentCatalog::new(),
        None,
        None,
        &specs,
        None,
        0x8000_0000,
        0x4000_0000,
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

fn reference(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../platforms/reference")
        .join(path)
}

fn expanded_reference(machine: &str) -> ExpandedManifest {
    let loaded = rhetsim_manifest::load_document_from_file(&reference(machine)).expect("load");
    let catalog = rhetsim_cli::catalog().expect("catalog");
    loaded
        .document
        .to_expanded_with_catalog(&catalog)
        .expect("expand")
}

#[test]
fn overlay_keeps_k230_board_tree_and_relocates_finisher_phandle() {
    let expanded = expanded_reference("embedded/canmv-k230/machine.toml");
    let catalog = rhetsim_cli::catalog().expect("catalog");
    let data = std::fs::read(reference("embedded/canmv-k230/soc/k230.dtb")).expect("read dtb");
    let patched = patch_root_dtb(
        &data,
        &expanded,
        &DomainPath::root(),
        &catalog,
        None,
        None,
        &[],
        None,
        0,
        0x2000_0000,
    )
    .expect("patch K230 DTB");
    let fdt = Fdt::parse(&patched).expect("parse K230 DTB");
    // Existing board properties are preserved.
    assert_eq!(
        fdt.find("/cpus/cpu@0")
            .and_then(|cpu| cpu.string("riscv,isa")),
        Some("rv64imac")
    );
    assert_eq!(
        fdt.find("/memory@8200000")
            .and_then(|memory| memory.cells("reg")),
        Some(vec![0, 0x0820_0000, 0, 0x07E0_0000])
    );
    // The manifest finisher node is added/updated and poweroff/reboot point at it.
    let test = fdt.find("/test@91200000").expect("relocated finisher");
    let phandle = test.cells("phandle").expect("finisher phandle")[0];
    assert_eq!(
        fdt.find("/poweroff").and_then(|node| node.cells("regmap")),
        Some(vec![phandle])
    );
    assert_eq!(
        fdt.find("/reboot").and_then(|node| node.cells("regmap")),
        Some(vec![phandle])
    );
}

#[test]
fn overlay_resolves_boundary_irq_parent_from_component_describer() {
    let expanded = expanded_reference("embedded/riscv-virt/machine.toml");
    let catalog = rhetsim_cli::catalog().expect("catalog");
    let data = std::fs::read(reference("embedded/riscv-virt/soc/riscv-virt.dtb")).expect("dtb");
    let specs = [BoundaryDtNode {
        base: 0x3000_0000,
        size: 0x1000,
        irq: Some(5),
        irq_parent: Some("plic0"),
        boundary_id: "mbox0",
        side: "a",
    }];
    let patched = patch_root_dtb(
        &data,
        &expanded,
        &DomainPath::root(),
        &catalog,
        None,
        None,
        &specs,
        None,
        0x8000_0000,
        0x0400_0000,
    )
    .expect("patch riscv-virt DTB");
    let fdt = Fdt::parse(&patched).expect("parse");
    let plic_phandle = fdt
        .find("/soc/interrupt-controller@c000000")
        .and_then(|node| node.cells("phandle"))
        .expect("PLIC phandle")[0];
    let channel = fdt.find("/soc/channel@30000000").expect("channel node");
    assert_eq!(channel.cells("interrupt-parent"), Some(vec![plic_phandle]));
    assert_eq!(channel.cells("interrupts"), Some(vec![5]));
}

#[test]
fn overlay_adds_virtio_and_pci_nodes_from_component_describers() {
    let mut manifest =
        load_from_file(&reference("embedded/riscv-virt/machine.toml")).expect("load manifest");
    manifest.units.push(UnitDesc {
        id: "virtio-blk0".to_string(),
        kind: "rhetsim-io-virtio-blk".to_string(),
        template: None,
        backend: Default::default(),
        timing: Default::default(),
        fidelity: None,
        config: serde_json::json!({"backend": "memory", "size": 4096}),
        sub_units: Vec::new(),
        count: None,
        execution: None,
        depends_on: Vec::new(),
    });
    manifest.units.push(UnitDesc {
        id: "pci0".to_string(),
        kind: "rhetsim-bus-pci".to_string(),
        template: None,
        backend: Default::default(),
        timing: Default::default(),
        fidelity: None,
        config: serde_json::json!({}),
        sub_units: Vec::new(),
        count: None,
        execution: None,
        depends_on: Vec::new(),
    });
    for bus in &mut manifest.buses {
        match bus {
            BusDesc::Mem { targets, .. } => {
                targets.push(MemTargetDesc {
                    unit: "virtio-blk0".to_string(),
                    base: 0x1000_1000,
                    size: Some(0x1000),
                    visible_to: None,
                });
            }
            BusDesc::Irq { connections, .. } => {
                connections.push(IrqConnectionDesc {
                    from: "virtio-blk0".to_string(),
                    to: "plic0".to_string(),
                    port: Some("irq".to_string()),
                    irq: Some(1),
                });
            }
            _ => {}
        }
    }
    let catalog = rhetsim_cli::catalog().expect("catalog");
    let expanded = rhetsim_manifest::Expander::new()
        .expand_with_catalog(&manifest, &catalog)
        .expect("expand");
    let data = std::fs::read(reference("embedded/riscv-virt/soc/riscv-virt.dtb")).expect("dtb");
    let patched = patch_root_dtb(
        &data,
        &expanded,
        &DomainPath::root(),
        &catalog,
        None,
        None,
        &[],
        None,
        0x8000_0000,
        0x0400_0000,
    )
    .expect("patch riscv-virt DTB");
    let fdt = Fdt::parse(&patched).expect("parse");
    let plic_phandle = fdt
        .find("/soc/interrupt-controller@c000000")
        .and_then(|node| node.cells("phandle"))
        .expect("PLIC phandle")[0];
    let virtio = fdt.find("/soc/virtio_mmio@10001000").expect("virtio node");
    assert_eq!(
        virtio
            .property("compatible")
            .and_then(|property| property.as_strings()),
        Some(vec!["virtio,mmio"])
    );
    assert_eq!(virtio.cells("interrupt-parent"), Some(vec![plic_phandle]));
    assert_eq!(virtio.cells("interrupts"), Some(vec![1]));
    let pci = fdt.find("/pci@30000000").expect("PCI node");
    assert_eq!(
        pci.property("compatible")
            .and_then(|property| property.as_strings()),
        Some(vec!["pci-host-ecam-generic"])
    );
    let map = pci.cells("interrupt-map").expect("PCI interrupt-map");
    assert!(map.contains(&plic_phandle));
}
