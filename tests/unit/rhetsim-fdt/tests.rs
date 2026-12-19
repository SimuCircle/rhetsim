use rhetsim_fdt::*;

#[test]
fn cells_roundtrip() {
    let property = Property::cells("reg", &[0x8000_0000, 0x400_0000]);
    assert_eq!(property.as_cells(), Some(vec![0x8000_0000, 0x400_0000]));
}

#[test]
fn strings_roundtrip() {
    let property = Property::strings("compatible", &["riscv", "riscv-virtio"]);
    assert_eq!(property.as_strings(), Some(vec!["riscv", "riscv-virtio"]));
    assert_eq!(property.as_str(), None);
}

#[test]
fn patches_address_cells_one() {
    let mut fdt = Fdt {
        root: Node::new(""),
    };
    fdt.root
        .set_property(Property::cells("#address-cells", &[1]));
    fdt.root.set_property(Property::cells("#size-cells", &[1]));
    fdt.patch_chosen(&ChosenPatch {
        bootargs: Some("console=ttyS0".into()),
        initrd: Some((0x8100_0000, 0x8100_1000)),
    })
    .expect("patch");
    let chosen = fdt.find("/chosen").expect("chosen");
    assert_eq!(chosen.string("bootargs"), Some("console=ttyS0"));
    assert_eq!(chosen.cells("linux,initrd-start"), Some(vec![0x8100_0000]));
}
