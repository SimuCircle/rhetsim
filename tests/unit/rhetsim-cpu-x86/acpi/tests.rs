use rhetsim_acpi::{
    finish_table, table_header, AcpiTableSet, DSDT_SIGNATURE, FADT_SIGNATURE, HEADER_LEN,
};
use rhetsim_cpu_x86::acpi::*;

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

#[test]
fn viot_pci_range_and_iommu_node_layout() {
    let table = viot(0x0100);
    assert_eq!(&table[0..4], b"VIOT");
    assert_eq!(u32_at(&table, 4), 88);
    assert_eq!(checksum(&table), 0);
    assert_eq!(u16_at(&table, 36), 2); // node_count
    assert_eq!(u16_at(&table, 38), 48); // node_offset

    // PCI range node: buses 2-15, endpoint_start 0, output IOMMU node.
    assert_eq!(table[48], 0x01);
    assert_eq!(u16_at(&table, 50), 24);
    assert_eq!(u32_at(&table, 52), 0);
    assert_eq!(u16_at(&table, 56), 0); // segment_start
    assert_eq!(u16_at(&table, 58), 0); // segment_end
    assert_eq!(u16_at(&table, 60), 0x0200);
    assert_eq!(u16_at(&table, 62), 0x0fff);
    assert_eq!(u16_at(&table, 64), 72);

    // Virtio-iommu PCI node at offset 72, BDF 0x0100.
    assert_eq!(table[72], 0x03);
    assert_eq!(u16_at(&table, 74), 16);
    assert_eq!(u16_at(&table, 76), 0);
    assert_eq!(u16_at(&table, 78), 0x0100);
}

#[test]
fn viot_range_starts_after_the_iommu_bus() {
    let table = viot(0x0200);
    assert_eq!(u16_at(&table, 60), 0x0300);
    assert_eq!(u16_at(&table, 62), 0x0fff);
}

#[test]
fn firmware_acpi_adds_viot_when_requested() {
    let acpi = firmware_acpi(1, Some(0x0200)).expect("firmware ACPI");
    assert_eq!(u32_at(&acpi.tables, 4), 36 + 8 * 5);
    let offset = {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&acpi.tables[36 + 8 * 4..36 + 8 * 5]);
        u64::from_le_bytes(bytes) as usize
    };
    assert_eq!(&acpi.tables[offset..offset + 4], b"VIOT");
    assert_eq!(acpi.tables[offset + 9], 0); // loader fills the checksum
                                            // 1 Allocate + 5 XSDT pointers + 2 FADT pointers
                                            // + 1 XSDT checksum + 5 table checksums.
    assert_eq!(acpi.loader.len(), 14 * LOADER_ENTRY_SIZE);
    let commands = acpi.loader.as_chunks::<LOADER_ENTRY_SIZE>().0;
    let command =
        |entry: &[u8; LOADER_ENTRY_SIZE]| u32::from_le_bytes(entry[0..4].try_into().unwrap());
    let pointers = commands
        .iter()
        .filter(|entry| command(entry) == LOADER_ADD_POINTER)
        .count();
    assert_eq!(pointers, 7);
    let checksums = commands
        .iter()
        .filter(|entry| command(entry) == LOADER_ADD_CHECKSUM)
        .collect::<Vec<_>>();
    assert_eq!(checksums.len(), 6);
    assert!(checksums.iter().any(|entry| {
        u32::from_le_bytes(entry[60..64].try_into().unwrap()) == 9
            && u32::from_le_bytes(entry[68..72].try_into().unwrap()) == 36 + 8 * 5
    }));
    let facs = acpi
        .tables
        .windows(4)
        .position(|window| window == b"FACS")
        .expect("FACS bytes in firmware ACPI blob");
    assert!(facs > 36 + 8 * 5);
}

fn find_table<'a>(tables: &'a rhetsim_acpi::AcpiTableSet, signature: &[u8; 4]) -> &'a [u8] {
    tables
        .tables()
        .iter()
        .find(|table| &table.signature == signature)
        .map(|table| table.data.as_slice())
        .expect("ACPI table present")
}

#[test]
fn mcfg_and_dsdt_follow_pci_host_windows() {
    let windows = rhetsim_pci::PciHostWindows {
        ecam_base: 0x3000_0000,
        ecam_size: 0x0020_0000, // two buses
        mmio_base: 0x4000_0000,
        mmio_size: 0x0800_0000,
        mmio64_base: Some(0x1_0000_0000),
        mmio64_size: Some(0x1000_0000),
    };
    let tables = table_set_with_windows(1, None, Some(windows)).expect("tables");
    let mcfg = find_table(&tables, b"MCFG");
    assert_eq!(
        u64::from_le_bytes(mcfg[44..52].try_into().unwrap()),
        windows.ecam_base
    );
    assert_eq!(mcfg[54], 0);
    assert_eq!(mcfg[55], 1, "2 MiB ECAM covers buses 0..=1");

    let dsdt = find_table(&tables, b"DSDT");
    // WordBusNumber: max bus 1, length 2.
    assert!(dsdt.windows(16).any(|window| {
        window
            == [
                0x88, 0x0d, 0x00, 0x02, 0x0c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
                0x02, 0x00,
            ]
    }));
    // Memory32Fixed: 0x4000_0000 + 0x0800_0000.
    assert!(dsdt.windows(12).any(|window| {
        window[..4] == [0x86, 0x09, 0x00, 0x01]
            && u32::from_le_bytes(window[4..8].try_into().unwrap()) == 0x4000_0000
            && u32::from_le_bytes(window[8..12].try_into().unwrap()) == 0x0800_0000
    }));
    // QWordMemory descriptor for the 64-bit window.
    let mut expected = vec![0x8a, 0x2b, 0x00, 0x00, 0x0c, 0x01];
    expected.extend_from_slice(&0u64.to_le_bytes());
    expected.extend_from_slice(&0x1_0000_0000u64.to_le_bytes());
    expected.extend_from_slice(&(0x1_0000_0000u64 + 0x1000_0000 - 1).to_le_bytes());
    expected.extend_from_slice(&0u64.to_le_bytes());
    expected.extend_from_slice(&0x1000_0000u64.to_le_bytes());
    assert!(
        dsdt.windows(expected.len())
            .any(|window| window == expected),
        "DSDT must contain the configured QWordMemory window"
    );
}

#[test]
fn default_windows_match_pci_host_defaults() {
    let tables = table_set(1, None).expect("tables");
    let mcfg = find_table(&tables, b"MCFG");
    assert_eq!(
        u64::from_le_bytes(mcfg[44..52].try_into().unwrap()),
        0xE000_0000
    );
    assert_eq!(mcfg[55], 15);
    let fw = firmware_acpi(1, None).expect("firmware");
    assert!(fw.tables.windows(4).any(|w| w == b"MCFG"));

    let dsdt = find_table(&tables, b"DSDT");
    assert_eq!(u32_at(dsdt, 4), 352);
    // Default PciHostConfig/PciHostWindows 1 GiB MMIO at 0x4000_0000.
    assert!(dsdt.windows(12).any(|window| {
        window[..4] == [0x86, 0x09, 0x00, 0x01]
            && u32::from_le_bytes(window[4..8].try_into().unwrap()) == 0x4000_0000
            && u32::from_le_bytes(window[8..12].try_into().unwrap()) == 0x4000_0000
    }));
    assert!(
        !dsdt
            .windows(6)
            .any(|window| window == [0x8a, 0x2b, 0x00, 0x00, 0x0c, 0x01]),
        "no 64-bit window when mmio64 is not configured"
    );
}

#[test]
fn describer_derives_windows_from_pci_unit_config() {
    use rhetsim_kit::system_desc::{
        SystemDescBoard, SystemDescCtx, SystemDescUnit, SystemDescriber,
    };
    let unit = SystemDescUnit {
        id: "pci0".to_string(),
        roles: Vec::new(),
        config: serde_json::json!({
            "ecam_base": 0x3000_0000u64,
            "ecam_size": 0x0030_0000u64,
            "mmio_base": 0x5000_0000u64,
            "mmio_size": 0x0100_0000u64,
        }),
        window: None,
        irq: None,
        irq_parent: None,
        irqs: Vec::new(),
        interrupt_spec: None,
        hart_index: None,
    };
    let mut tables = rhetsim_acpi::AcpiTableSet::new();
    let ctx = SystemDescCtx {
        units: std::slice::from_ref(&unit),
        board: SystemDescBoard::default(),
    };
    let mut describer = AcpiDescriber::new(1, None);
    describer.describe(&ctx, &mut tables).expect("describe");
    let mcfg = find_table(&tables, b"MCFG");
    assert_eq!(
        u64::from_le_bytes(mcfg[44..52].try_into().unwrap()),
        0x3000_0000
    );
    assert_eq!(mcfg[55], 2, "3 MiB ECAM covers buses 0..=2");
    let dsdt = find_table(&tables, b"DSDT");
    assert!(dsdt.windows(12).any(|window| {
        window[..4] == [0x86, 0x09, 0x00, 0x01]
            && u32::from_le_bytes(window[4..8].try_into().unwrap()) == 0x5000_0000
            && u32::from_le_bytes(window[8..12].try_into().unwrap()) == 0x0100_0000
    }));
}

fn acpi_table(signature: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut table = table_header(signature, 1, HEADER_LEN + payload.len());
    table.truncate(HEADER_LEN);
    table.extend_from_slice(payload);
    finish_table(&mut table);
    table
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
    set.add_table(*b"FACP", fadt).expect("fadt");
    set.add_table(*b"DSDT", acpi_table(&DSDT_SIGNATURE, b"dsdt"))
        .expect("dsdt");
    let firmware = firmware_layout(&set).expect("firmware");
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
        .any(|entry| loader_u32(entry, 116) == 36 + 8 && entry[120] == 8));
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
    let dsdt = acpi_table(&DSDT_SIGNATURE, b"dsdt");
    let mut facs = vec![0u8; 64];
    facs[0..4].copy_from_slice(b"FACS");
    facs[4..8].copy_from_slice(&64u32.to_le_bytes());
    facs[9] = 0x5a; // hardware_signature byte, not a table checksum
    facs[40] = 0xab;
    set.add_table(*b"FACP", fadt).expect("fadt");
    set.add_table(*b"DSDT", dsdt).expect("dsdt");
    set.add_table(*b"FACS", facs).expect("facs");

    let firmware = firmware_layout(&set).expect("firmware");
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
