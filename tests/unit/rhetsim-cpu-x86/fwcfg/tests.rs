use rhetsim_cpu_x86::fwcfg::*;

#[test]
fn signature_revision_and_file_directory() {
    let mut fw = FwCfg::new();
    fw.add_file("etc/acpi/tables", vec![1, 2, 3, 4]);
    fw.add_file("etc/table-loader", vec![9, 8, 7]);

    let mut signature = [0u8; 4];
    assert!(fw.write(SELECTOR_PORT, &0u16.to_le_bytes()));
    assert!(fw.read(DATA_PORT, &mut signature));
    assert_eq!(&signature, b"QEMU");

    let mut revision = [0u8; 4];
    assert!(fw.write(SELECTOR_PORT, &1u16.to_le_bytes()));
    assert!(fw.read(DATA_PORT, &mut revision));
    assert_eq!(u32::from_be_bytes(revision), 1);

    assert!(fw.write(SELECTOR_PORT, &FILE_DIR_SELECT.to_le_bytes()));
    let mut directory = [0u8; 4 + 2 * 64];
    assert!(fw.read(DATA_PORT, &mut directory));
    assert_eq!(u32::from_be_bytes(directory[..4].try_into().unwrap()), 2);
    assert_eq!(&directory[4 + 8..4 + 8 + 15], b"etc/acpi/tables");
    assert_eq!(&directory[4 + 64 + 8..4 + 64 + 8 + 16], b"etc/table-loader");
}
