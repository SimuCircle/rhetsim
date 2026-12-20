use rhetsim_acpi::*;
use rhetsim_kit::system_desc::SystemDescSink;

fn table(signature: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut table = table_header(signature, 1, HEADER_LEN + payload.len());
    table.truncate(HEADER_LEN);
    table.extend_from_slice(payload);
    finish_table(&mut table);
    table
}

#[test]
fn table_set_rejects_malformed_tables() {
    let mut set = AcpiTableSet::new();
    assert!(set.add_acpi_table(*b"FACP", vec![0u8; HEADER_LEN]).is_err());
    let mut malformed = table_header(b"FACP", 1, HEADER_LEN + 4);
    malformed.push(0);
    assert!(set.add_acpi_table(*b"FACP", malformed).is_err());
    let table = table(b"FACP", &[]);
    set.add_acpi_table(*b"FACP", table.clone()).expect("table");
    assert!(set.add_acpi_table(*b"FACP", table).is_err());
}

#[test]
fn memory_layout_builds_rsdp_rsdt_xsdt_and_patches_fadt() {
    let mut set = AcpiTableSet::new();
    let mut fadt = table_header(&FADT_SIGNATURE, 5, 268);
    finish_table(&mut fadt);
    let dsdt = table(&DSDT_SIGNATURE, b"DSDT");
    let mut facs = vec![0u8; 64];
    facs[0..4].copy_from_slice(b"FACS");
    facs[4..8].copy_from_slice(&64u32.to_le_bytes());
    set.add_acpi_table(*b"FACP", fadt).expect("fadt");
    set.add_acpi_table(*b"DSDT", dsdt).expect("dsdt");
    set.add_acpi_table(*b"FACS", facs).expect("facs");

    let layout = set.memory_layout(DEFAULT_MEMORY_BASE).expect("layout");
    assert_eq!(layout.rsdp_addr, DEFAULT_MEMORY_BASE);
    let region = |addr: u64| {
        layout
            .regions
            .iter()
            .find(|(a, _)| *a == addr)
            .map(|(_, bytes)| bytes.clone())
    };
    let rsdp = region(0x000e_0000).expect("rsdp");
    assert_eq!(&rsdp[0..8], b"RSD PTR ");
    assert_eq!(rsdp.iter().fold(0u8, |a, b| a.wrapping_add(*b)), 0);
    let rsdt_addr = u32::from_le_bytes(rsdp[16..20].try_into().unwrap()) as u64;
    let xsdt_addr = u64::from_le_bytes(rsdp[24..32].try_into().unwrap());
    let xsdt = region(xsdt_addr).expect("xsdt");
    assert_eq!(&xsdt[0..4], b"XSDT");
    assert_eq!(xsdt.iter().fold(0u8, |a, b| a.wrapping_add(*b)), 0);
    let entry_count = (u32::from_le_bytes(xsdt[4..8].try_into().unwrap()) as usize - 36) / 8;
    assert_eq!(entry_count, 2);
    let fadt_addr = u64::from_le_bytes(xsdt[36..44].try_into().unwrap());
    let dsdt_addr_entry = u64::from_le_bytes(xsdt[44..52].try_into().unwrap());
    let fadt = region(fadt_addr).expect("fadt");
    assert_eq!(
        u64::from_le_bytes(fadt[0x8c..0x94].try_into().unwrap()),
        dsdt_addr_entry
    );
    let facs_addr = layout
        .regions
        .iter()
        .find(|(_, bytes)| bytes.len() == 64 && &bytes[0..4] == b"FACS")
        .map(|(addr, _)| *addr)
        .expect("facs region");
    assert_eq!(
        u64::from_le_bytes(fadt[0x84..0x8c].try_into().unwrap()),
        facs_addr
    );
    assert_eq!(
        u32::from_le_bytes(fadt[0x24..0x28].try_into().unwrap()) as u64,
        facs_addr
    );
    assert_eq!(
        u32::from_le_bytes(fadt[0x28..0x2c].try_into().unwrap()) as u64,
        dsdt_addr_entry
    );
    assert_eq!(fadt.iter().fold(0u8, |a, b| a.wrapping_add(*b)), 0);
    assert!(region(rsdt_addr).is_some());
}

fn loader_commands(loader: &[u8]) -> Vec<&[u8]> {
    loader
        .as_chunks::<LOADER_ENTRY_SIZE>()
        .0
        .iter()
        .map(|chunk| chunk.as_slice())
        .collect()
}

fn loader_command(entry: &[u8]) -> u32 {
    u32::from_le_bytes(entry[0..4].try_into().unwrap())
}

fn loader_u32(entry: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(entry[offset..offset + 4].try_into().unwrap())
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

#[test]
fn firmware_layout_contains_xsdt_and_loader() {
    let mut set = AcpiTableSet::new();
    let mut fadt = table_header(&FADT_SIGNATURE, 5, 268);
    finish_table(&mut fadt);
    set.add_acpi_table(*b"FACP", fadt).expect("fadt");
    set.add_acpi_table(*b"DSDT", table(&DSDT_SIGNATURE, b"dsdt"))
        .expect("dsdt");
    let firmware = set.firmware_layout().expect("firmware");
    assert_eq!(&firmware.tables[0..4], b"XSDT");
    let len = read_u32(&firmware.tables, 4) as usize;
    assert_eq!(len, 36 + 8 * 2);

    let commands = loader_commands(&firmware.loader);
    // 1 allocate + 2 XSDT pointers + 1 X_DSDT pointer + 1 XSDT checksum +
    // 2 table checksums.
    assert_eq!(commands.len(), 7);
    let pointers: Vec<_> = commands
        .iter()
        .filter(|entry| loader_command(entry) == LOADER_ADD_POINTER)
        .collect();
    assert_eq!(pointers.len(), 3);
    assert!(pointers
        .iter()
        .any(|entry| { loader_u32(entry, 116) == 36 + 8 && entry[120] == 8 }));
    let checksums: Vec<_> = commands
        .iter()
        .filter(|entry| loader_command(entry) == LOADER_ADD_CHECKSUM)
        .collect();
    assert_eq!(checksums.len(), 3);
    assert!(checksums.iter().any(|entry| {
        loader_u32(entry, 60) == 9
            && loader_u32(entry, 64) == 0
            && loader_u32(entry, 68) == len as u32
    }));
}

#[test]
fn firmware_layout_includes_facs_and_patches_fadt_pointers() {
    let mut set = AcpiTableSet::new();
    let mut fadt = table_header(&FADT_SIGNATURE, 5, 268);
    finish_table(&mut fadt);
    let dsdt = table(&DSDT_SIGNATURE, b"dsdt");
    let mut facs = vec![0u8; 64];
    facs[0..4].copy_from_slice(b"FACS");
    facs[4..8].copy_from_slice(&64u32.to_le_bytes());
    facs[9] = 0x5a; // hardware_signature byte, not a table checksum
    facs[40] = 0xab;
    set.add_acpi_table(*b"FACP", fadt).expect("fadt");
    set.add_acpi_table(*b"DSDT", dsdt).expect("dsdt");
    set.add_acpi_table(*b"FACS", facs).expect("facs");

    let firmware = set.firmware_layout().expect("firmware");
    let xsdt_len = read_u32(&firmware.tables, 4) as usize;
    assert_eq!(xsdt_len, 36 + 8 * 2, "FACS is not an XSDT entry");
    let fadt_offset = read_u64(&firmware.tables, 36) as usize;
    let dsdt_offset = read_u64(&firmware.tables, 44) as usize;
    assert_eq!(&firmware.tables[fadt_offset..fadt_offset + 4], b"FACP");
    let facs_offset = firmware
        .tables
        .windows(4)
        .position(|window| window == b"FACS")
        .expect("FACS bytes in blob");
    assert_eq!(firmware.tables[facs_offset + 9], 0x5a);
    assert_eq!(firmware.tables[facs_offset + 40], 0xab);
    assert_eq!(
        read_u64(&firmware.tables, fadt_offset + 0x84) as usize,
        facs_offset
    );
    assert_eq!(
        read_u64(&firmware.tables, fadt_offset + 0x8c) as usize,
        dsdt_offset
    );
    assert_eq!(read_u32(&firmware.tables, fadt_offset + 0x24), 0);
    assert_eq!(read_u32(&firmware.tables, fadt_offset + 0x28), 0);

    let commands = loader_commands(&firmware.loader);
    // 1 allocate + 2 XSDT + FADT X_FIRMWARE_CTRL/X_DSDT + XSDT checksum +
    // FADT/DSDT checksums.
    assert_eq!(commands.len(), 8);
    let pointers: Vec<_> = commands
        .iter()
        .filter(|entry| loader_command(entry) == LOADER_ADD_POINTER)
        .collect();
    assert_eq!(pointers.len(), 4);
    assert!(pointers
        .iter()
        .any(|entry| loader_u32(entry, 116) as usize == fadt_offset + 0x84));
    assert!(pointers
        .iter()
        .any(|entry| loader_u32(entry, 116) as usize == fadt_offset + 0x8c));
    let checksums: Vec<_> = commands
        .iter()
        .filter(|entry| loader_command(entry) == LOADER_ADD_CHECKSUM)
        .collect();
    assert_eq!(checksums.len(), 3);
    assert!(checksums.iter().any(|entry| {
        loader_u32(entry, 60) == 9
            && loader_u32(entry, 64) == 0
            && loader_u32(entry, 68) == xsdt_len as u32
    }));
    assert!(!checksums
        .iter()
        .any(|entry| loader_u32(entry, 60) as usize == facs_offset + 9));
}
