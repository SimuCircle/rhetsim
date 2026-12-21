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
    let mut fdt = Fdt::new(Node::new(""));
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

#[test]
fn mem_reserve_and_boot_cpuid_phys_round_trip() {
    let mut fdt = Fdt::new(Node::new(""));
    fdt.root.set_property(Property::cells("phandle", &[1]));
    fdt.mem_reserve = vec![(0x8000_0000, 0x1000), (0x9000_0000, 0x2000)];
    fdt.boot_cpuid_phys = 2;

    let bytes = fdt.to_bytes().expect("serialize");
    assert_eq!(
        u32::from_be_bytes(bytes[28..32].try_into().unwrap()),
        2,
        "boot_cpuid_phys header field"
    );
    let parsed = Fdt::parse(&bytes).expect("parse");
    assert_eq!(parsed.mem_reserve, fdt.mem_reserve);
    assert_eq!(parsed.boot_cpuid_phys, 2);
    assert_eq!(parsed.to_bytes().expect("reserialize"), bytes);

    // Patching /chosen keeps the reserve map and boot CPU header intact.
    let patched = patch_chosen_bytes(
        &bytes,
        &ChosenPatch {
            bootargs: Some("console=ttyS0".into()),
            initrd: None,
        },
    )
    .expect("patch chosen");
    let parsed = Fdt::parse(&patched).expect("parse patched");
    assert_eq!(parsed.mem_reserve, fdt.mem_reserve);
    assert_eq!(parsed.boot_cpuid_phys, 2);
    assert_eq!(
        parsed.find("/chosen").and_then(|n| n.string("bootargs")),
        Some("console=ttyS0")
    );
}

#[test]
fn parser_advances_by_raw_node_name_length_for_invalid_utf8() {
    // Build a minimal v17 DTB with a child node whose name has invalid UTF-8
    // bytes and a following property; lossy replacement length must not be
    // used to advance the parser cursor.
    let mut structure = Vec::new();
    structure.extend_from_slice(&1u32.to_be_bytes()); // BEGIN root
    structure.extend_from_slice(&[0u8; 4]); // empty name, padded
    structure.extend_from_slice(&1u32.to_be_bytes()); // BEGIN child
    structure.extend_from_slice(&[0xff, 0xfe, 0x00, 0x00]); // invalid UTF-8 name
    structure.extend_from_slice(&3u32.to_be_bytes()); // PROP
    structure.extend_from_slice(&4u32.to_be_bytes()); // len
    structure.extend_from_slice(&0u32.to_be_bytes()); // nameoff
    structure.extend_from_slice(&0x1234_5678u32.to_be_bytes());
    structure.extend_from_slice(&2u32.to_be_bytes()); // END_NODE child
    structure.extend_from_slice(&2u32.to_be_bytes()); // END_NODE root
    structure.extend_from_slice(&9u32.to_be_bytes()); // END

    let strings = b"reg\0";
    let off_mem_rsvmap = 40u32;
    let off_struct = off_mem_rsvmap + 16;
    let off_strings = off_struct + structure.len() as u32;
    let totalsize = (off_strings as usize + strings.len()).div_ceil(4) * 4;
    let mut dtb = Vec::new();
    dtb.extend_from_slice(&0xd00d_feedu32.to_be_bytes());
    dtb.extend_from_slice(&(totalsize as u32).to_be_bytes());
    dtb.extend_from_slice(&off_struct.to_be_bytes());
    dtb.extend_from_slice(&off_strings.to_be_bytes());
    dtb.extend_from_slice(&off_mem_rsvmap.to_be_bytes());
    dtb.extend_from_slice(&17u32.to_be_bytes());
    dtb.extend_from_slice(&16u32.to_be_bytes());
    dtb.extend_from_slice(&0u32.to_be_bytes());
    dtb.extend_from_slice(&(strings.len() as u32).to_be_bytes());
    dtb.extend_from_slice(&(structure.len() as u32).to_be_bytes());
    dtb.extend_from_slice(&[0u8; 16]);
    dtb.extend_from_slice(&structure);
    dtb.extend_from_slice(strings);
    while dtb.len() < totalsize {
        dtb.push(0);
    }

    let fdt = Fdt::parse(&dtb).expect("parse DTB with invalid UTF-8 node name");
    assert_eq!(fdt.root.children.len(), 1);
    let child = &fdt.root.children[0];
    assert_eq!(child.cells("reg"), Some(vec![0x1234_5678]));
}
