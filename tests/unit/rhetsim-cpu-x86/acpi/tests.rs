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
