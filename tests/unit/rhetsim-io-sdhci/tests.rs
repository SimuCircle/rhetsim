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

#[test]
fn pio_buffer_honors_access_width() {
    let dev = device();
    dev.write(0x04, MemAccessSize::U16, 4).unwrap(); // block size 4
    dev.write(0x06, MemAccessSize::U16, 1).unwrap(); // block count 1
    command(&dev, 0x1820, 0); // CMD24 (WRITE_BLOCK) with data
    dev.write(0x20, MemAccessSize::U16, 0x2211).unwrap();
    dev.write(0x20, MemAccessSize::U8, 0x33).unwrap();
    dev.write(0x20, MemAccessSize::U8, 0x44).unwrap();

    // Read the same sector back through PIO with mixed widths.
    dev.write(0x0C, MemAccessSize::U16, 0x10).unwrap(); // data transfer direction = read
    command(&dev, 0x1120, 0); // CMD17 (READ_SINGLE_BLOCK) with data
    assert_eq!(dev.read(0x20, MemAccessSize::U16).unwrap(), 0x2211);
    assert_eq!(dev.read(0x20, MemAccessSize::U8).unwrap(), 0x33);
    assert_eq!(dev.read(0x20, MemAccessSize::U8).unwrap(), 0x44);
}

struct FailingWriteDisk;

impl rhetsim_disk_image::BlockDevice for FailingWriteDisk {
    fn sector_count(&self) -> u64 {
        8
    }
    fn read_at(&mut self, _offset: u64, buf: &mut [u8]) -> rhetsim_core::error::RhetResult<()> {
        buf.fill(0);
        Ok(())
    }
    fn write_at(&mut self, _offset: u64, _data: &[u8]) -> rhetsim_core::error::RhetResult<()> {
        Err(rhetsim_core::error::RhetError::Internal(
            "simulated write error".into(),
        ))
    }
    fn flush(&mut self) -> rhetsim_core::error::RhetResult<()> {
        Ok(())
    }
}

#[test]
fn disk_write_error_raises_interrupt_error() {
    let dev = Sdhci::new("sdhci0", 0x9158_0000, Some(Box::new(FailingWriteDisk)));
    dev.write(0x04, MemAccessSize::U16, 4).unwrap();
    dev.write(0x06, MemAccessSize::U16, 1).unwrap();
    command(&dev, 0x1820, 0); // CMD24 (WRITE_BLOCK) with data
    dev.write(0x20, MemAccessSize::U32, 0x1122_3344).unwrap();
    let ints = dev.read(SDHCI_INT_STATUS, MemAccessSize::U32).unwrap();
    assert!(
        ints & INT_ERROR as u64 != 0,
        "disk write failure must raise INT_ERROR"
    );
}
