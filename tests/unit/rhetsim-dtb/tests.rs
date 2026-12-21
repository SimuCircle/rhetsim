use rhetsim_dtb::{DtbError, DtbOverlay, DtbWriter};
use rhetsim_fdt::Fdt;
use rhetsim_fdt::{Node, Property};
use rhetsim_kit::system_desc::{CellValue, PhandleRef, PropValue, SystemDescSink};

#[test]
fn writer_builds_and_serializes_tree() {
    let mut writer = DtbWriter::new();
    writer.add_node("/soc/serial@1000").expect("node");
    writer
        .set_property(
            "/soc/serial@1000",
            "compatible",
            PropValue::string("ns16550a"),
        )
        .expect("string");
    writer
        .set_property(
            "/soc/serial@1000",
            "compatible-list",
            PropValue::strings(&["first", "second"]),
        )
        .expect("strings");
    writer
        .set_property(
            "/soc/serial@1000",
            "reg",
            PropValue::cells(&[0, 0x1000, 0, 0x100]),
        )
        .expect("cells");
    writer
        .set_property("/soc/serial@1000", "ranges", PropValue::empty())
        .expect("empty");
    writer
        .set_property("/soc/serial@1000", "raw", PropValue::bytes(vec![1, 2, 3]))
        .expect("bytes");

    let tree = writer.build_tree().expect("tree");
    let node = tree.find("/soc/serial@1000").expect("serial");
    assert_eq!(node.string("compatible"), Some("ns16550a"));
    assert_eq!(
        node.property("compatible-list")
            .and_then(|property| property.as_strings()),
        Some(vec!["first", "second"])
    );
    assert_eq!(node.cells("reg"), Some(vec![0, 0x1000, 0, 0x100]));
    assert_eq!(
        node.property("ranges").map(|property| property.value.len()),
        Some(0)
    );
    assert_eq!(
        node.property("raw").map(|property| property.value.clone()),
        Some(vec![1, 2, 3])
    );

    let bytes = writer.build().expect("bytes");
    let parsed = Fdt::parse(&bytes).expect("parse");
    let again = parsed.to_bytes().expect("serialize again");
    assert_eq!(Fdt::parse(&again).expect("parse again"), parsed);
    assert!(writer
        .build_dts()
        .expect("dts")
        .contains("compatible = \"ns16550a\""));
}

#[test]
fn symbolic_phandles_resolve_across_nodes() {
    let mut writer = DtbWriter::new();
    writer.add_node("/soc/plic").expect("plic");
    writer
        .set_property(
            "/soc/plic",
            "phandle",
            PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::unit("plic0"))]),
        )
        .expect("plic phandle");
    writer
        .add_node("/cpus/cpu@0/interrupt-controller")
        .expect("intc");
    writer
        .set_property(
            "/cpus/cpu@0/interrupt-controller",
            "phandle",
            PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::node(
                "cpu0",
                "interrupt-controller",
            ))]),
        )
        .expect("intc phandle");
    writer.add_node("/soc/uart").expect("uart");
    writer
        .set_property(
            "/soc/uart",
            "interrupt-parent",
            PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::unit("plic0"))]),
        )
        .expect("irq parent");
    writer
        .set_property(
            "/soc/plic",
            "interrupts-extended",
            PropValue::cell_refs(vec![
                CellValue::Phandle(PhandleRef::node("cpu0", "interrupt-controller")),
                CellValue::Cell(11),
            ]),
        )
        .expect("extended");

    let tree = writer.build_tree().expect("tree");
    let plic_phandle = tree
        .find("/soc/plic")
        .and_then(|node| node.cells("phandle"))
        .expect("plic phandle")[0];
    let intc_phandle = tree
        .find("/cpus/cpu@0/interrupt-controller")
        .and_then(|node| node.cells("phandle"))
        .expect("intc phandle")[0];
    assert_ne!(plic_phandle, intc_phandle);
    assert_eq!(
        tree.find("/soc/uart")
            .and_then(|node| node.cells("interrupt-parent")),
        Some(vec![plic_phandle])
    );
    assert_eq!(
        tree.find("/soc/plic")
            .and_then(|node| node.cells("interrupts-extended")),
        Some(vec![intc_phandle, 11])
    );
}

#[test]
fn unresolved_and_conflicting_phandles_are_rejected() {
    let mut writer = DtbWriter::new();
    writer.add_node("/soc/a").expect("a");
    writer
        .set_property(
            "/soc/a",
            "interrupt-parent",
            PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::unit("missing"))]),
        )
        .expect("property accepted");
    let Err(DtbError::Invalid(message)) = writer.build_tree() else {
        panic!("expected unresolved reference error");
    };
    assert!(
        message.contains("unresolved phandle reference"),
        "{message}"
    );

    let mut writer = DtbWriter::new();
    writer.add_node("/soc/a").expect("a");
    writer.add_node("/soc/b").expect("b");
    for path in ["/soc/a", "/soc/b"] {
        writer
            .set_property(
                path,
                "phandle",
                PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::unit("dup"))]),
            )
            .expect("phandle property");
    }
    let Err(DtbError::Invalid(message)) = writer.build_tree() else {
        panic!("expected duplicate reference error");
    };
    assert!(message.contains("duplicate phandle reference"), "{message}");
}

#[test]
fn sink_rejects_invalid_paths_properties_and_acpi_tables() {
    let mut writer = DtbWriter::new();
    assert!(writer.add_node("soc").is_err());
    assert!(writer
        .set_property("/missing", "name", PropValue::string("value"))
        .is_err());
    assert!(writer.add_acpi_table(*b"FACP", vec![0u8; 36]).is_err());
}

#[test]
fn overlay_preserves_existing_phandle_properties() {
    let mut plic = Node::new("interrupt-controller@c000000");
    plic.set_property(Property::cells("phandle", &[7]));
    plic.set_property(Property::cells("interrupts-extended", &[7, 9]));
    let mut soc = Node::new("soc");
    soc.add_child(plic);
    let mut root = Node::new("");
    root.add_child(soc);
    let data = Fdt::new(root).to_bytes().expect("base dtb");

    let mut overlay = DtbOverlay::from_bytes(&data).expect("overlay");
    overlay.bind_unit("cpu0", "/soc/interrupt-controller@c000000");
    overlay
        .add_node("/soc/interrupt-controller@c000000")
        .expect("existing node");
    overlay
        .set_property(
            "/soc/interrupt-controller@c000000",
            "interrupts-extended",
            PropValue::cell_refs(vec![
                CellValue::Phandle(PhandleRef::unit("cpu0")),
                CellValue::Cell(11),
            ]),
        )
        .expect("existing refs property is skipped");
    overlay
        .set_property(
            "/soc/interrupt-controller@c000000",
            "new-prop",
            PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::unit("cpu0"))]),
        )
        .expect("new refs property");
    let tree = overlay.finish().expect("finish");
    let plic = tree
        .find("/soc/interrupt-controller@c000000")
        .expect("plic");
    assert_eq!(plic.cells("interrupts-extended"), Some(vec![7, 9]));
    assert_eq!(plic.cells("new-prop"), Some(vec![7]));
}

#[test]
fn writer_respects_numeric_phandles_and_unit_bindings() {
    let mut writer = DtbWriter::new();
    writer.add_node("/soc/intc").expect("intc");
    writer
        .set_property("/soc/intc", "phandle", PropValue::cells(&[7]))
        .expect("numeric phandle");
    writer.bind_unit("intc0", "/soc/intc");

    writer.add_node("/soc/auto").expect("auto");
    writer.bind_unit("auto0", "/soc/auto");

    writer.add_node("/soc/uart").expect("uart");
    writer
        .set_property(
            "/soc/uart",
            "interrupts-extended",
            PropValue::cell_refs(vec![
                CellValue::Phandle(PhandleRef::unit("intc0")),
                CellValue::Cell(5),
                CellValue::Phandle(PhandleRef::unit("auto0")),
                CellValue::Cell(6),
            ]),
        )
        .expect("extended refs");
    writer
        .set_property(
            "/soc/auto",
            "phandle",
            PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::unit("auto0"))]),
        )
        .expect("symbolic phandle");

    let tree = writer.build_tree().expect("tree");
    let intc_phandle = tree.find("/soc/intc").unwrap().cells("phandle").unwrap()[0];
    let auto_phandle = tree.find("/soc/auto").unwrap().cells("phandle").unwrap()[0];
    assert_eq!(intc_phandle, 7, "numeric phandle preserved");
    assert_ne!(
        auto_phandle, intc_phandle,
        "allocated phandle avoids collision"
    );
    assert_eq!(
        tree.find("/soc/uart").unwrap().cells("interrupts-extended"),
        Some(vec![7, 5, auto_phandle, 6])
    );
}

#[test]
fn writer_allocates_phandle_for_bound_node_without_declaration() {
    let mut writer = DtbWriter::new();
    writer.add_node("/soc/intc").expect("intc");
    writer.bind_unit("intc0", "/soc/intc");
    writer.add_node("/soc/uart").expect("uart");
    writer
        .set_property(
            "/soc/uart",
            "interrupt-parent",
            PropValue::cell_refs(vec![CellValue::Phandle(PhandleRef::unit("intc0"))]),
        )
        .expect("ref");

    let tree = writer.build_tree().expect("tree");
    let phandle = tree
        .find("/soc/intc")
        .unwrap()
        .cells("phandle")
        .expect("allocated phandle")[0];
    assert_ne!(phandle, 0);
    assert_eq!(
        tree.find("/soc/uart").unwrap().cells("interrupt-parent"),
        Some(vec![phandle])
    );
}

#[test]
fn overlay_preserves_mem_reserve_and_boot_cpuid_phys() {
    let mut root = Node::new("");
    let mut soc = Node::new("soc");
    soc.add_child(Node::new("intc"));
    root.add_child(soc);
    let mut base = Fdt::new(root);
    base.mem_reserve = vec![(0x8000_0000, 0x2000)];
    base.boot_cpuid_phys = 3;
    let data = base.to_bytes().expect("base dtb");

    let mut overlay = DtbOverlay::from_bytes(&data).expect("overlay");
    overlay.add_node("/soc/new").expect("node");
    overlay
        .set_property("/soc/new", "status", PropValue::string("okay"))
        .expect("property");
    let tree = overlay.finish().expect("finish");
    assert_eq!(tree.mem_reserve, vec![(0x8000_0000, 0x2000)]);
    assert_eq!(tree.boot_cpuid_phys, 3);
    let bytes = tree.to_bytes().expect("serialize");
    assert_eq!(u32::from_be_bytes(bytes[28..32].try_into().unwrap()), 3);
    let parsed = Fdt::parse(&bytes).expect("parse");
    assert_eq!(parsed.mem_reserve, vec![(0x8000_0000, 0x2000)]);
}
