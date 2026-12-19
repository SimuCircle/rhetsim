use rhetsim_core::mem::MemTarget;
use rhetsim_disk_image::MemoryDisk;
use rhetsim_io_sdhci::*;
use rhetsim_kit::mem::MemAccessSize;

fn device() -> Sdhci {
    let disk = MemoryDisk::new(vec![0u8; 4096]);
    Sdhci::new("sdhci0", 0x9158_0000, Some(Box::new(disk)))
}

fn command(dev: &Sdhci, cmd: u16, arg: u32) {
    dev.write(0x08, MemAccessSize::U32, arg as u64).unwrap();
    dev.write(0x0E, MemAccessSize::U16, cmd as u64).unwrap();
}

#[test]
fn reports_card_and_capabilities() {
    let dev = device();
    assert_eq!(
        dev.read(SDHCI_PRESENT_STATE, MemAccessSize::U32).unwrap() & 0x0001_0000,
        0x0001_0000
    );
    assert_eq!(
        dev.read(SDHCI_CAPABILITIES, MemAccessSize::U32).unwrap() & CAP_VDD_330 as u64,
        CAP_VDD_330 as u64
    );
}

#[test]
fn guest_mmio_outside_register_space_does_not_panic() {
    let dev = device();
    // 0x600..0xFFF was previously an indexing panic path into regs.
    for offset in [0x600u64, 0x800, 0xFFC, 0x600 + 0x1000, 0xFFFF] {
        assert!(
            dev.read(offset, MemAccessSize::U32).is_ok(),
            "read {offset:#x}"
        );
        assert!(
            dev.write(offset, MemAccessSize::U32, 0xDEAD_BEEF).is_ok(),
            "write {offset:#x}"
        );
    }
    // Cross-boundary width at the top of the register mirror.
    assert!(dev.read(REG_SPACE as u64 - 2, MemAccessSize::U32).is_ok());
    assert!(dev
        .write(REG_SPACE as u64 - 2, MemAccessSize::U32, 1)
        .is_ok());
}

#[test]
fn oversized_transfer_fails_without_allocating() {
    let dev = device();
    // block_size (12-bit) x block_count (16-bit) far above the 16MiB cap.
    dev.write(0x04, MemAccessSize::U16, 0x0FFF).unwrap();
    dev.write(0x06, MemAccessSize::U16, 0xFFFF).unwrap();
    command(&dev, 0x0001 | 0x0800 | 0x0120, 0); // CMD17 with data
    let ints = dev.read(SDHCI_INT_STATUS, MemAccessSize::U32).unwrap();
    assert!(
        ints & INT_ERROR as u64 != 0,
        "oversized transfer must raise INT_ERROR"
    );
}

#[test]
fn identifies_a_high_capacity_card() {
    let dev = device();
    command(&dev, 0x0000, 0); // CMD0
    command(&dev, 0x080A, 0x1AA); // CMD8 (short response + CRC + index check)
    command(&dev, 0x371A, 0); // CMD55
    command(&dev, 0x291A, 0x40FF_8000); // ACMD41
    assert_eq!(
        dev.read(0x10, MemAccessSize::U32).unwrap() & OCR_HIGH_CAPACITY as u64,
        OCR_HIGH_CAPACITY as u64
    );
}
